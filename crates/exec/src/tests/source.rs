//! Stored frames held in memory, and running an action over them.

use std::sync::Arc;

use arrow::array::RecordBatch;
use datafusion::catalog::MemTable;
use datafusion::common::DataFusionError;
use datafusion::datasource::provider_as_source;
use datafusion::logical_expr::{LogicalPlan, LogicalPlanBuilder};
use datafusion::prelude::SessionConfig;
use hail_core::frames::{Action, FieldType, FrameKind, Scheduled, ScheduledAction, ScheduledKind};
use hail_core::layout::{Layout, Level, Rows, Stored, StoredField, schema};
use hail_core::model::{ModelField, ModelFrame, OnError, eval};
use hail_core::testing::frames::Dataset;
use hail_core::testing::stored::{denote, materialize};
use hail_core::types::{Name, Value};

use crate::engine::Engine;
use crate::lower::{Source, lower};
use crate::primitives::column;

/// A dataset, with its rows cut into partitions and those into batches.
#[derive(Clone, Copy, Debug)]
pub struct Memory<'a> {
    pub dataset: &'a Dataset,
    pub partitions: usize,
    pub batch_size: usize,
}

impl Source for Memory<'_> {
    fn scan(&self, frame: &Scheduled) -> Result<LogicalPlan, DataFusionError> {
        let ScheduledKind::Read(parts) = frame.kind() else {
            panic!("only a read is scanned")
        };
        let mut layout = Layout {
            top: frame
                .top()
                .iter()
                .map(|top| (top.role.clone(), top.coord))
                .collect(),
            rows: Rows::Every,
            fields: vec![],
        };
        let mut columns = Vec::new();
        for part in parts {
            let FrameKind::Read { source, name } = part.frame.kind() else {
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

impl Memory<'_> {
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

    /// Lower an action, run it, and read the result back.
    pub fn run(&self, action: &ScheduledAction) -> Result<ModelFrame, String> {
        let lowered = lower(action, self).map_err(|error| error.to_string())?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime");
        let batches = runtime
            .block_on(self.engine().run(&lowered))
            .map_err(|error| format!("{error}\n{}", lowered.action.display_indent()))?;
        denote(&batches, &lowered.layout)
    }

    pub fn expected(&self, action: &ScheduledAction) -> ModelFrame {
        let meaning: Action = action.meaning().expect("a sink has a meaning");
        let read = |source: &_, frame: &Name| self.dataset.read(source, frame);
        eval(&meaning, &read, OnError::Raise).expect("the action does not raise")
    }
}

/// Whether two results are the same, up to the rounding of a sum that was taken in another order.
pub fn same(expected: &ModelFrame, found: &ModelFrame) -> Result<(), String> {
    let cells: usize = expected.extents.values().product();
    if cells > 0 && expected.extents != found.extents {
        return Err(format!(
            "extents {:?}, and not {:?}",
            found.extents, expected.extents
        ));
    }
    if !expected.fields.keys().eq(found.fields.keys()) {
        return Err(format!("fields {:?}", found.fields.keys()));
    }
    for (name, expected) in &expected.fields {
        let (ModelField::Values(expected), ModelField::Values(found)) =
            (expected, &found.fields[name])
        else {
            return Err(format!("{name} is an index field"));
        };
        let near = |(a, b): (&Value, &Value)| match (a, b) {
            (Value::Float64(a), Value::Float64(b)) => {
                a == b || (a.is_nan() && b.is_nan()) || (a - b).abs() <= 1e-9 * a.abs().max(1.0)
            }
            _ => a == b,
        };
        if expected.len() != found.len() || !expected.iter().zip(found).all(near) {
            return Err(format!("{name}: {found:?}, and not {expected:?}"));
        }
    }
    Ok(())
}
