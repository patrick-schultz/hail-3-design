//! Statements over calls that stay in lists of the places where there are some.

use std::cell::Cell;
use std::sync::Arc;

use datafusion::object_store::memory::InMemory;
use datafusion::physical_plan::display::DisplayableExecutionPlan;
use hail_core::frames::{Action, FrameKind, SourceId};
use hail_core::model::{ModelFrame, OnError, eval};
use hail_core::schedule::ScheduleError;
use hail_core::testing::frames::{dataset, same};
use hail_core::testing::stored::denote;
use hail_core::testing::{Choices, generated, sparse};
use hail_core::types::Name;
use proptest::prelude::*;

use super::distributed::{FATES, SCRATCH, Workers, left_in};
use super::source::prints_its_stored_plans;
use super::stored::{block_on, engine_on};
use super::strips::{Case, case};
use crate::engine::{Engine, EngineError, PlanError};
use crate::lower::LowerError;

/// A program over a case that is stored.
async fn parsed(case: &Case, engine: &Engine, program: &str) -> Action {
    let stored = case.store(engine).await.unwrap();
    let frames = ["rows", "cols", "V", "B"].map(|name| stored.frame(name).unwrap());
    let FrameKind::Read { source, .. } = frames[0].kind() else {
        unreachable!("it is stored")
    };
    let path = format!("`{}`@`{}`", source.path, source.version);
    let names = ["rows", "cols", "V", "B"].map(|name| format!("{path}.{name}"));
    let text = sparse::over(&case.dataset, program, names.each_ref().map(String::as_str));
    Action::parse(&text, &frames).unwrap_or_else(|error| panic!("{error}\n{text}"))
}

fn expected(case: &Case, action: &Action) -> ModelFrame {
    let read = |_: &SourceId, frame: &Name| match &**frame {
        "rows" => case.data("R"),
        "cols" => case.data("C"),
        frame => case.data(frame),
    };
    eval(action, &read, OnError::Raise).unwrap()
}

/// In one process or on workers that can be lost.
#[test]
fn a_program_on_sparse_entries_gives_what_the_model_says() {
    let (ran, not_built, on_workers) = (Cell::new(0), Cell::new(0), Cell::new(0));
    let cases = generated(1700, |choices| {
        let case = case(choices).with_alleles(choices);
        let program = match choices.one_in(6) {
            true => sparse::SAMPLE_QC.to_owned(),
            false => sparse::program(choices),
        };
        (case, program)
    });
    let config = ProptestConfig::with_cases(400);
    proptest!(config, |(
        (case, program) in cases,
        partitions in 1..5_usize,
        batch_size in 1..5_usize,
        fates in prop::option::of(prop::collection::vec(prop::sample::select(FATES.to_vec()), 0..4)),
    )| {
        let memory = Arc::new(InMemory::new());
        let engine = engine_on(&memory, partitions, batch_size);
        let workers = Workers::new(&memory, fates.clone().unwrap_or_default());
        let engine = match fates {
            Some(_) => engine.with_workers(Arc::<Workers>::clone(&workers), SCRATCH).unwrap(),
            None => engine,
        };
        let action = block_on(parsed(&case, &engine, &program));
        block_on(prints_its_stored_plans(&engine, &action)).map_err(TestCaseError::fail)?;
        let output = match block_on(engine.collect(&action)) {
            Err(EngineError::Plan(
                PlanError::Schedule(ScheduleError::NotBuilt { .. })
                | PlanError::Lower(LowerError::NotBuilt { .. }),
            )) => {
                not_built.set(not_built.get() + 1);
                return Ok(());
            }
            output => output.map_err(|error| error.to_string()),
        };
        let found = output.and_then(|output| denote(&output.batches, &output.layout));
        let checked = found.and_then(|found| same(&expected(&case, &action), &found));
        prop_assert!(checked.is_ok(), "{}\n{}", checked.unwrap_err(), action);
        prop_assert_eq!(left_in(&memory, "100% scratch"), 0);
        ran.set(ran.get() + 1);
        on_workers.set(on_workers.get() + usize::from(!workers.tasks().is_empty()));
    });
    let (ran, not_built, on_workers) = (ran.get(), not_built.get(), on_workers.get());
    assert!(
        ran > 9 * not_built && on_workers > 30,
        "{ran} ran, {on_workers} on workers, and {not_built} did not"
    );
}

/// The logical plan of `sample_qc`, and the physical one of two partitions.
#[test]
fn sample_qc_lowers_to_these_plans() {
    let choices = &mut Choices::new(vec![4, 3]);
    let (dataset, calls, blocks) = dataset(choices).with_variants(choices);
    let case = Case::in_threes(dataset, calls, blocks).with_alleles(choices);
    let engine = engine_on(&Arc::new(InMemory::new()), 2, 2);
    let (lowered, plans) = block_on(async {
        let action = parsed(&case, &engine, sparse::SAMPLE_QC).await;
        let lowered = engine.lower(&action).await.unwrap();
        let plans = engine.physical_plans(&lowered).await.unwrap();
        (lowered, plans)
    });
    let physical = DisplayableExecutionPlan::new(plans.last().unwrap().as_ref());
    let logical = lowered.action.plan.display_indent();
    let found = format!("{logical}\n\n{}", physical.indent(false));
    assert_eq!(found, include_str!("plans/sample_qc.txt"), "{found}");
}

/// An entry that is not stored can count, if the weight is true for its row.
#[test]
fn what_counts_where_there_is_no_entry_is_an_error() {
    let choices = &mut Choices::new(vec![4, 3]);
    let (dataset, calls, blocks) = dataset(choices).with_variants(choices);
    let case = Case::in_threes(dataset, calls, blocks).with_alleles(choices);
    let programs = [
        (
            "\
R [row] = read {R} {AF}
V [row, col] = read {V} {DP}
F [col] = { n[c] <- count()  where (V.DP[r, c] > 1) | (R.AF[r] > 0.25) }
collect F
",
            "reading what is not stored, where nothing lists it is not built yet",
        ),
        (
            "\
V [row, col] = read {V} {DP}
F [col] = { n[c] <- count()  over r in V[r, c] }
collect F
",
            "counting entries, whether or not one is stored is not built yet",
        ),
        (
            "\
B [genome, col] = read {B} {DP}
F [col] = { n[c] <- count()  over p in B[p, c]  weight bp(p) }
collect F
",
            "counting entries, whether or not one is stored is not built yet",
        ),
    ];
    for (program, form) in programs {
        let engine = engine_on(&Arc::new(InMemory::new()), 2, 2);
        let error = block_on(async {
            let action = parsed(&case, &engine, program).await;
            engine.lower(&action).await.unwrap_err().to_string()
        });
        assert!(error.ends_with(form), "{error}");
    }
}
