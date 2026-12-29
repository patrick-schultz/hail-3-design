//! Entries that were stored as tiles are those of the rows they were computed from.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use arrow::array::{AsArray, BooleanArray, RecordBatch};
use arrow::compute::filter_record_batch;
use arrow::datatypes::Int32Type;
use datafusion::datasource::object_store::ObjectStoreUrl;
use datafusion::object_store::memory::InMemory;
use datafusion::physical_plan::displayable;
use hail_core::expr::Expr;
use hail_core::frames::{
    FieldType, Frame, Places, ReadPart, Scheduled, ScheduledAction, THIS, Target, Tiles,
};
use hail_core::layout::schema;
use hail_core::testing::Choices;
use hail_core::testing::frames::{Dataset, dataset, term};
use hail_core::testing::generated;
use hail_core::testing::scheduled::{output, read_at, statement};
use hail_core::types::{HailType, Name, Value, from_arrow};
use proptest::prelude::*;
use tokio::runtime::Builder;
use tokio::sync::oneshot;
use tokio::time::timeout;

use super::distributed::{FATES, Fate, SCRATCH, Workers, left_in};
use super::source::{Memory, five_by_four, in_threes};
use super::stored::{block_on, engine_on};
use crate::df_ext::Scratch;
use crate::engine::Engine;
use crate::lower::lower;

/// `F[row] = read R.{..}[row], E.{..}[row][col]`, and perhaps a filter of its rows.
pub fn rows(dataset: &Dataset, keep: Option<&Expr>) -> Scheduled {
    let every = |frame: &Frame, nested| ReadPart {
        frame: frame.clone(),
        fields: frame.fields().map(|(name, _)| name.clone()).collect(),
        nested,
    };
    let cols = ("col".into(), Places::Every(dataset.extent("col")));
    let parts = vec![
        every(&dataset.rows, vec![]),
        every(&dataset.entries, vec![cols]),
    ];
    let rows = Scheduled::read(&["row"], parts).unwrap();
    match keep {
        Some(keep) => rows.filter(keep, "up").unwrap(),
        None => rows,
    }
}

fn entry_fields(dataset: &Dataset) -> Vec<Name> {
    let fields = dataset.entries.fields();
    fields.map(|(name, _)| name.clone()).collect()
}

fn tiles(of: &Scheduled, fields: &[Name], [rows, cols]: [usize; 2]) -> Scheduled {
    let tiles = Tiles {
        of: of.clone(),
        fields: fields.to_vec(),
        rows,
        cols,
    };
    Scheduled::tiles(tiles, ["st", "cb"]).unwrap()
}

/// A column of lists, and what they are lists of.
fn column(frame: &Scheduled, name: &Name, batches: &[RecordBatch]) -> Vec<Value> {
    let field = frame.field(name).unwrap();
    let FieldType::Value(ty) = &field.ty else {
        panic!("{name} is an index field")
    };
    let nested = field.nested.iter();
    let ty = nested.fold(ty.clone(), |ty, _| HailType::array(ty));
    let batches = batches.iter();
    batches
        .flat_map(|batch| from_arrow(&ty, batch.column_by_name(name).unwrap()))
        .collect()
}

fn list(value: &Value) -> &[Value] {
    match value {
        Value::Array(elements) => elements,
        other => panic!("{other} is not a list"),
    }
}

/// The rows that the filter of a case keeps.
fn kept(batch: &RecordBatch) -> RecordBatch {
    let ids = batch.column_by_name("rid").unwrap();
    let ids = ids.as_primitive::<Int32Type>().iter();
    let keep: BooleanArray = ids.map(|id| Some(id.is_some_and(|id| id > 1))).collect();
    filter_record_batch(batch, &keep).unwrap()
}

/// The number of rows of each strip, if the tiles hold these rows.
fn strips(
    [of, stored]: [&Scheduled; 2],
    [rows, found]: [&[RecordBatch]; 2],
    [height, width]: [usize; 2],
) -> Result<Vec<usize>, String> {
    let expected_schema = schema(&stored.layout());
    if found.iter().any(|batch| *batch.schema() != expected_schema) {
        return Err(format!("the tiles are not of {expected_schema:?}"));
    }
    let place = |i: usize| -> Vec<Value> {
        let batches = found.iter();
        batches
            .flat_map(|batch| from_arrow(&HailType::Int64, batch.column(i)))
            .collect()
    };
    let places: Vec<_> = place(0).into_iter().zip(place(1)).collect();
    let mut heights = vec![];
    for field in stored.fields() {
        let expected = column(of, &field.name, rows);
        let tiles = column(stored, &field.name, found);
        let mut tiles = places.iter().zip(&tiles);
        let (mut strip, mut left) = (0, &expected[..]);
        heights.clear();
        while let Some(first) = left.first() {
            let mut count = None;
            for (block, places) in list(first).chunks(width).enumerate() {
                let (at, tile) = tiles.next().ok_or("a tile is missing")?;
                let number = |i: usize| Value::Int64(i64::try_from(i).unwrap());
                if *at != (number(strip), number(block)) {
                    return Err(format!("{at:?} is not strip {strip}, block {block}"));
                }
                let tile = list(tile);
                if *count.get_or_insert(tile.len()) != tile.len() {
                    return Err(format!("strip {strip} has {count:?} and {}", tile.len()));
                }
                if tile.is_empty() || tile.len() > height.min(left.len()) {
                    return Err(format!("strip {strip} has {} rows", tile.len()));
                }
                let from = block * width;
                for (row, whole) in tile.iter().zip(left) {
                    if list(row) != &list(whole)[from..from + places.len()] {
                        return Err(format!("{row} is not a part of {whole}"));
                    }
                }
            }
            // With no columns there are no tiles.
            let Some(count) = count else { break };
            heights.push(count);
            left = &left[count..];
            strip += 1;
        }
        if tiles.next().is_some() {
            return Err("there are too many tiles".into());
        }
    }
    Ok(heights)
}

fn case(c: &mut Choices) -> (Dataset, bool, [usize; 2], Vec<Fate>) {
    let dataset = dataset(c);
    let size = [1 + c.below(4), 1 + c.below(4)];
    let fates = (0..c.below(4)).map(|_| *c.pick(&FATES)).collect();
    (dataset, c.one_in(2), size, fates)
}

#[test]
fn tiles_hold_the_rows_they_were_made_from() {
    let (cut, short) = (Cell::new(0), Cell::new(0));
    proptest!(ProptestConfig::with_cases(300), |(
        (dataset, filter, size, fates) in generated(500, case),
        partitions in 1..4_usize,
        batch_size in 1..4_usize,
    )| {
        let memory = Memory { dataset: &dataset, partitions, batch_size };
        let keep = Expr::apply(">", [Expr::field(THIS, "rid"), Expr::Literal(HailType::Int32, Value::Int32(1))]);
        let of = rows(&dataset, filter.then_some(&keep));
        let stored = tiles(&of, &entry_fields(&dataset), size);

        let files = Arc::new(InMemory::new());
        let alone = engine_on(&files, partitions, batch_size).with_scratch(SCRATCH).unwrap();
        let workers = Workers::new(&files, fates);
        let on_workers = engine_on(&files, partitions, batch_size)
            .with_workers(Arc::<Workers>::clone(&workers), SCRATCH)
            .unwrap();
        let run = |engine: &Engine, frame: &Scheduled| {
            let lowered = lower(&ScheduledAction::Collect(frame.clone()), &memory).unwrap();
            block_on(engine.run(&lowered)).unwrap()
        };
        let whole = rows(&dataset, None);
        let mut expected = run(&alone, &whole);
        if filter {
            expected = expected.iter().map(kept).collect();
        }
        for engine in [&alone, &on_workers] {
            let found = run(engine, &stored);
            prop_assert_eq!(left_in(&files, "100% scratch"), 0);
            let heights = strips([&whole, &stored], [&expected, &found], size);
            prop_assert!(heights.is_ok(), "{}\n{}", heights.unwrap_err(), ScheduledAction::Collect(stored.clone()));
            let heights = heights.unwrap();
            // Only the last strip of a partition has fewer rows than fit.
            let fewer = heights.iter().filter(|height| **height < size[0]).count();
            prop_assert!(fewer <= partitions, "{heights:?} in {partitions}");
            cut.set(cut.get() + usize::from(heights.len() > partitions));
            short.set(short.get() + usize::from(fewer > 0));
        }
    });
    let (cut, short) = (cut.get(), short.get());
    assert!(cut > 50 && short > 50, "{cut} cut, {short} short");
}

/// The plan that stores has no exchange and no sort, and the one that reads has none either.
#[test]
fn tiles_are_stored_where_the_rows_are_computed() {
    let dataset = five_by_four();
    let memory = in_threes(&dataset);
    let stored = tiles(&rows(&dataset, None), &["DP".into()], [2, 3]);
    let action = ScheduledAction::Collect(stored);
    let printed = action.to_string();
    let written = "\
  row = (st, r) by blocks(2 per partition)
  col = (cb, c) by blocks(3)
";
    let line = "F1 [st, cb] = { DP[st, cb][r, c] = F.DP[(st, r)][(cb, c)] }\n";
    assert!(
        printed.contains(written) && printed.contains(line),
        "{printed}"
    );

    // The directory for temporary files is the scratch directory of an engine that was given none.
    let engine = memory.engine();
    let lowered = lower(&action, &memory).unwrap();
    let plans = block_on(engine.physical_plans(&lowered)).unwrap();
    let plans = plans
        .iter()
        .map(|plan| displayable(plan.as_ref()).indent(false).to_string());
    let plans: Vec<String> = plans.collect();
    let store = "\
StoreTilesExec: 2 by 3
  DataSourceExec: partitions=3, partition_sizes=[1, 1, 1]
";
    // Partitions of 2, 2 and 1 rows, and two blocks of columns.
    let read = "\
SortPreservingMergeExec: [st@0 ASC NULLS LAST, cb@1 ASC NULLS LAST]
  BufferExec: capacity=1073741824
    ReadTilesExec: 6 tiles
";
    assert_eq!(plans, [store, read]);
    let stores = lowered.materialized[0].0.plan.display_indent().to_string();
    let store = "\
StoreTiles: 2 by 3
  Projection: stored.DP
    TableScan: stored";
    assert_eq!(stores, store);
}

/// A task that was given up on can still be writing when the next attempt is.
#[test]
fn each_attempt_writes_files_of_its_own() {
    let dataset = five_by_four();
    let memory = in_threes(&dataset);
    let stored = tiles(&rows(&dataset, None), &["DP".into()], [2, 3]);
    let lowered = lower(&ScheduledAction::Collect(stored), &memory).unwrap();
    let engine = engine_on(&Arc::new(InMemory::new()), 3, 2);
    let engine = engine.with_scratch(SCRATCH).unwrap();
    let paths = || -> BTreeSet<String> {
        let store = ObjectStoreUrl::parse("memory:///").unwrap();
        let scratch = Scratch::new(store, "scratch".into());
        let store = engine.frame(&lowered.materialized[0].0, Some(&scratch));
        let refs = block_on(store.collect()).unwrap();
        let paths = refs.iter().map(|refs| refs.column(2).as_string::<i32>());
        paths.flatten().map(|path| path.unwrap().into()).collect()
    };
    let name = |path: &String| path.rsplit('/').next().unwrap().to_string();
    let [first, second] = [paths(), paths()].map(|paths| paths.iter().map(name).collect());
    let (first, second): (BTreeSet<String>, BTreeSet<String>) = (first, second);
    assert_eq!([first.len(), second.len()], [3, 3]);
    assert!(first.is_disjoint(&second), "{first:?} and {second:?}");
}

#[test]
fn what_cannot_be_stored_as_tiles_is_an_error_that_names_it() {
    let dataset = five_by_four();
    let of = rows(&dataset, None);
    let error = |fields: &[&str], [rows, cols]: [usize; 2]| {
        let tiles = Tiles {
            of: of.clone(),
            fields: fields.iter().map(|name| (*name).into()).collect(),
            rows,
            cols,
        };
        let error = Scheduled::tiles(tiles, ["st", "cb"]);
        error.unwrap_err().to_string()
    };
    assert!(error(&["DP", "rid"], [2, 2]).contains("rid is not values of the entries"));
    assert!(error(&["DP", "depth"], [2, 2]).contains("depth"));
    assert!(error(&["DP"], [0, 2]).contains("0 rows and 2 columns"));
    assert!(error(&["DP"], [1 << 16, 1 << 16]).contains("65536 rows"));
    assert!(error(&[], [2, 2]).contains("no fields"));
}

/// The places of a block are not in the frame, so nothing can be done at each of them yet.
#[test]
fn a_statement_over_tiles_is_not_built() {
    let dataset = five_by_four();
    let memory = in_threes(&dataset);
    let stored = tiles(&rows(&dataset, None), &["DP".into()], [2, 3]);
    let at = [("st", "st"), ("cb", "cb"), ("row", "r"), ("col", "c")];
    let error = |top: &[(&str, &str)]| {
        let mut sum = statement(
            None,
            ["st", "cb", "r", "c"],
            vec![read_at("G", &stored, at)],
            [],
            vec![output("x", [], Some("sum"), term([Expr::field("G", "DP")]))],
        );
        let top = top.iter();
        let top = top.map(|(role, var)| ((*role).into(), Target::Var((*var).into())));
        sum.top = top.collect();
        let sum = Scheduled::statement(sum).unwrap();
        let lowered = lower(&ScheduledAction::Collect(sum), &memory);
        lowered.unwrap_err().to_string()
    };
    assert!(error(&[]).contains("over two nested variables is not built yet"));
    assert!(error(&[("cb", "cb")]).contains("every row of a top-level variable is not built yet"));
}

#[test]
fn a_scratch_directory_is_closed_after_the_writes_that_have_started() {
    let runtime = Builder::new_current_thread().enable_time().build();
    runtime.unwrap().block_on(async {
        let scratch = Scratch::new(ObjectStoreUrl::local_filesystem(), "scratch".into());
        let (end, ended) = oneshot::channel();
        let written = Arc::new(AtomicBool::new(false));
        let write = {
            let written = Arc::clone(&written);
            scratch.write(async move {
                ended.await.unwrap();
                written.store(true, Ordering::Relaxed);
                Ok(())
            })
        };
        // Its partition is cancelled once it has started.
        assert!(timeout(Duration::from_millis(10), write).await.is_err());
        let mut close = pin!(scratch.close());
        let waited = timeout(Duration::from_millis(10), &mut close).await;
        assert!(waited.is_err() && !written.load(Ordering::Relaxed));
        end.send(()).unwrap();
        close.await;
        assert!(written.load(Ordering::Relaxed));
        assert!(scratch.write(async { Ok(()) }).await.is_err());
    });
}
