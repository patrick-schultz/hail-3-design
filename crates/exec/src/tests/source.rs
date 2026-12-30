//! Stored frames held in memory, and running an action over them.

use std::collections::BTreeMap;
use std::sync::Arc;

use arrow::array::RecordBatch;
use datafusion::catalog::MemTable;
use datafusion::common::DataFusionError;
use datafusion::datasource::provider_as_source;
use datafusion::logical_expr::{LogicalPlan, LogicalPlanBuilder};
use datafusion::physical_plan::displayable;
use datafusion::prelude::SessionConfig;
use hail_core::frames::{
    Action, Dimension, FieldType, FrameKind, ReadStrips, Scheduled, ScheduledAction, ScheduledKind,
    StoredFrame,
};
use hail_core::layout::{Layout, Level, Rows, Stored, StoredField, schema};
use hail_core::model::{ModelFrame, OnError, eval, eval_in_blocks};
use hail_core::schedule::{ScheduleError, stored_frame};
use hail_core::testing::Choices;
use hail_core::testing::frames::{Dataset, dataset, read_back_scheduled};
use hail_core::testing::stored::{denote, materialize};
use hail_core::types::Name;

use super::stored::block_on;
use crate::df_ext::column;
use crate::engine::{Engine, EngineError, PlanError};
use crate::lower::{LowerError, Lowered, Source, lower};
use crate::storage::StoredDataset;

/// A dataset, with its rows cut into partitions and those into batches.
#[derive(Clone, Copy, Debug)]
pub struct Memory<'a> {
    pub dataset: &'a Dataset,
    pub partitions: usize,
    pub batch_size: usize,
}

impl Source for Memory<'_> {
    fn length(&self, _: &ReadStrips) -> usize {
        unreachable!("nothing is in strips")
    }

    fn scan(&self, frame: &Scheduled) -> Result<LogicalPlan, DataFusionError> {
        let ScheduledKind::Read { parts, .. } = frame.kind() else {
            panic!("only a read is scanned")
        };
        let mut layout = Layout {
            top: frame
                .top()
                .iter()
                .map(|top| (top.role.clone(), top.coord.clone()))
                .collect(),
            rows: Rows::Every,
            fields: vec![],
        };
        let mut columns = Vec::new();
        for part in parts {
            let FrameKind::Read { source, name, .. } = part.frame.kind() else {
                panic!("only stored frames are read")
            };
            let nested = part
                .nested
                .iter()
                .map(|(role, _)| (role.clone(), Level::Dense));
            let nested: Vec<_> = nested.collect();
            let field = |name: &Name| {
                let Some(FieldType::Value(ty)) = part.frame.field(name) else {
                    panic!("{name} is not stored")
                };
                StoredField {
                    name: name.clone(),
                    value: ty.clone(),
                    nested: nested.clone(),
                    fill: None,
                    stored: Stored::Column,
                }
            };
            let of_part = Layout {
                fields: part.fields.iter().map(field).collect(),
                ..layout.clone()
            };
            // The parts have the same rows, so their columns are put side by side.
            let batch = materialize(&self.dataset.read(source, name), &of_part);
            let known = if columns.is_empty() {
                0
            } else {
                layout.top.len()
            };
            columns.extend(batch.columns()[known..].to_vec());
            layout.fields.extend(of_part.fields);
        }
        let batch = RecordBatch::try_new(schema(&layout).into(), columns)?;

        let table = MemTable::try_new(batch.schema(), self.cut(&batch))?;
        let order: Vec<_> = layout
            .top
            .iter()
            .map(|(role, _)| column(role).sort(true, false))
            .collect();
        let table = Arc::new(table.with_sort_order(vec![order]));
        LogicalPlanBuilder::scan("stored", provider_as_source(table), None)?.build()
    }
}

/// Whether the plans of an action are those of what it prints. A form that is not built has none.
pub async fn prints_its_plans(
    engine: &Engine,
    action: &ScheduledAction,
    source: &dyn Source,
    stored: &[StoredFrame],
) -> Result<(), String> {
    let read = read_back_scheduled(action, stored)?;
    let mut texts = Vec::new();
    for action in [action, &read] {
        let lowered = match lower(action, source) {
            Err(LowerError::NotBuilt { form, .. }) => {
                texts.push(form.to_string());
                continue;
            }
            lowered => lowered.map_err(|error| error.to_string())?,
        };
        let mut text = String::new();
        let steps = lowered.materialized.iter().map(|(step, _)| step);
        for step in steps.chain([&lowered.action]) {
            let plan = step.plan.display_indent_schema();
            text += &format!("{} entries wide\n{plan}\n", step.width);
        }
        // Where a scan is cut is only in these.
        match engine.physical_plans(&lowered).await {
            Ok(plans) => plans.iter().for_each(|plan| {
                text += &displayable(plan.as_ref()).indent(false).to_string();
            }),
            Err(error) => text += &error.to_string(),
        }
        texts.push(text);
    }
    match texts[0] == texts[1] {
        true => Ok(()),
        false => Err(format!(
            "{action}\n{}\nand from the text\n{}",
            texts[0], texts[1]
        )),
    }
}

/// The same for an action on stored datasets.
pub async fn prints_its_stored_plans(engine: &Engine, action: &Action) -> Result<(), String> {
    let (scheduled, datasets) = match engine.schedule(action).await {
        Err(EngineError::Plan(PlanError::Schedule(ScheduleError::NotBuilt { .. }))) => {
            return Ok(());
        }
        scheduled => scheduled.map_err(|error| error.to_string())?,
    };
    let mut stored = BTreeMap::new();
    let reads = scheduled
        .frames()
        .into_iter()
        .flat_map(|frame| match frame.kind() {
            ScheduledKind::Read { parts, .. } => parts.iter().map(|part| &part.frame).collect(),
            ScheduledKind::Strips(read) => vec![&read.frame],
            _ => vec![],
        });
    for frame in reads {
        if let FrameKind::Read { source, name, .. } = frame.kind() {
            let dataset = StoredDataset::open(engine, &source.path).await.unwrap();
            let frame = dataset.frame(name).unwrap();
            let known = (source.clone(), name.clone());
            stored.insert(known, stored_frame(&datasets, &frame));
        }
    }
    let stored: Vec<StoredFrame> = stored.into_values().collect();
    prints_its_plans(engine, &scheduled, &datasets, &stored).await
}

pub fn five_by_four() -> Dataset {
    dataset(&mut Choices::new(vec![5, 4]))
}

/// A dataset in three partitions, for a test of what a plan looks like.
pub fn in_threes(dataset: &Dataset) -> Memory<'_> {
    Memory {
        dataset,
        partitions: 3,
        batch_size: 2,
    }
}

impl Memory<'_> {
    /// The physical plans of an action, as they print.
    pub fn physical_plans(&self, lowered: &Lowered) -> String {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let plans = runtime
            .block_on(self.engine().physical_plans(lowered))
            .unwrap();
        let printed = plans
            .iter()
            .map(|plan| displayable(plan.as_ref()).indent(false).to_string());
        printed.collect::<Vec<_>>().join("\n")
    }

    fn cut(&self, batch: &RecordBatch) -> Vec<Vec<RecordBatch>> {
        let rows = batch.num_rows();
        let size = rows.div_ceil(self.partitions).max(1);
        let partition = |i: usize| {
            let (start, end) = ((i * size).min(rows), ((i + 1) * size).min(rows));
            let starts = (start..end).step_by(self.batch_size);
            starts
                .map(|at| batch.slice(at, self.batch_size.min(end - at)))
                .collect()
        };
        (0..self.partitions).map(partition).collect()
    }

    pub fn engine(&self) -> Engine {
        let config = SessionConfig::new()
            .with_target_partitions(self.partitions)
            .with_batch_size(self.batch_size);
        Engine::new(config)
    }

    /// Whether the plans of an action are those of what it prints.
    pub fn prints_its_plans(&self, action: &ScheduledAction) -> Result<(), String> {
        let stored = self.dataset.stored_frames();
        block_on(prints_its_plans(&self.engine(), action, self, &stored))
    }

    /// Lower an action, run it, and read the result back.
    pub fn run(&self, action: &ScheduledAction) -> Result<ModelFrame, String> {
        self.run_lowered(&lower(action, self).map_err(|error| error.to_string())?)
    }

    pub fn run_lowered(&self, lowered: &Lowered) -> Result<ModelFrame, String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime");
        let batches = runtime
            .block_on(self.engine().run(lowered))
            .map_err(|error| format!("{error}\n{}", lowered.action.plan.display_indent()))?;
        denote(&batches, &lowered.layout)
    }

    pub fn expected(&self, action: &ScheduledAction) -> ModelFrame {
        let meaning: Action = action.meaning().expect("a sink has a meaning");
        let read = |source: &_, frame: &Name| self.dataset.read(source, frame);
        eval(&meaning, &read, OnError::Raise).expect("the action does not raise")
    }

    /// The same, if its tiles have this many rows and columns.
    pub fn expected_in_tiles(&self, action: &ScheduledAction, size: [usize; 2]) -> ModelFrame {
        let meaning: Action = action.meaning().expect("a sink has a meaning");
        let read = |source: &_, frame: &Name| self.dataset.read(source, frame);
        let split = |_: &Dimension, blocks: &Dimension, count| {
            let size = size[usize::from(!blocks.is_counted())];
            (size..count).step_by(size).collect()
        };
        let found = eval_in_blocks(&meaning, &read, &split, OnError::Raise);
        found.expect("the action does not raise")
    }
}
