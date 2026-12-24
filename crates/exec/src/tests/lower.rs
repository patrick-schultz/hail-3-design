//! Running a lowered action gives what the model gives for it, and each form has the stated plan.

use arrow::datatypes::DataType;
use datafusion::functions_nested::expr_fn::make_array;
use datafusion::logical_expr::{LogicalPlanBuilder, lit};
use datafusion::physical_plan::displayable;
use datafusion::prelude::SessionConfig;
use hail_core::expr::Expr;
use hail_core::frames::{Body, Frame, Places, ReadPart, Scheduled, ScheduledAction, Subscript};
use hail_core::functions::lists::{element, zip_map};
use hail_core::layout::{Layout, Rows};
use hail_core::testing::frames::{Dataset, dataset, term};
use hail_core::testing::scheduled::{output, read_at, scheduled_action, statement, tracer};
use hail_core::testing::{Choices, generated};
use hail_core::types::{HailType, Value, from_arrow};
use proptest::prelude::*;

use super::source::{Memory, same};
use crate::engine::Engine;
use crate::lower::{LowerError, Lowered, lower};
use crate::primitives::column;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    #[test]
    fn a_lowered_action_gives_what_the_model_gives(
        (dataset, action) in generated(700, |c| {
            let dataset = dataset(c);
            let action = scheduled_action(c, &dataset);
            (dataset, action)
        }),
        partitions in 1..4_usize,
        batch_size in 1..4_usize,
    ) {
        let memory = Memory { dataset: &dataset, partitions, batch_size };
        let checked = memory.run(&action).and_then(|found| same(&memory.expected(&action), &found));
        prop_assert!(checked.is_ok(), "{}\n{}", checked.unwrap_err(), action);
    }

    #[test]
    fn the_tracer_gives_what_the_model_gives(
        dataset in generated(250, dataset),
        partitions in 1..4_usize,
    ) {
        let memory = Memory { dataset: &dataset, partitions, batch_size: 2 };
        let stored = [&dataset.rows, &dataset.cols, &dataset.entries];
        let (rows, cols) = tracer(stored, 0.5, 0.6);
        for action in [rows, cols] {
            let found = memory.run(&action);
            let checked = found.and_then(|found| same(&memory.expected(&action), &found));
            prop_assert!(checked.is_ok(), "{}\n{}", checked.unwrap_err(), action);
        }
    }
}

/// The physical plan of an action over 5 rows and 4 columns in 3 partitions, as it prints.
fn physical_plan(dataset: &Dataset, action: &ScheduledAction) -> String {
    let memory = Memory {
        dataset,
        partitions: 3,
        batch_size: 2,
    };
    let lowered = lower(action, &memory).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let plan = runtime
        .block_on(memory.engine().physical_plan(&lowered))
        .unwrap();
    displayable(plan.as_ref()).indent(false).to_string()
}

fn five_by_four() -> Dataset {
    dataset(&mut Choices::new(vec![5, 4]))
}

#[test]
fn the_tracer_reads_the_entries_once_and_joins_nothing() {
    let dataset = five_by_four();
    let stored = [&dataset.rows, &dataset.cols, &dataset.entries];
    let (rows, cols) = tracer(stored, 0.01, 0.95);
    let (rows, cols) = (
        physical_plan(&dataset, &rows),
        physical_plan(&dataset, &cols),
    );
    for plan in [&rows, &cols] {
        assert_eq!(plan.matches("partitions=3").count(), 1, "{plan}");
        assert!(
            !plan.contains("Join") && !plan.contains("Repartition"),
            "{plan}"
        );
        // The call rate is computed once, though the filter and the result both use it.
        assert_eq!(plan.matches("over(count)").count(), 1, "{plan}");
        assert_eq!(plan.matches("take_places(GT").count(), 1, "{plan}");
        // The filter on a stored field is directly on the scan.
        let lines: Vec<&str> = plan.lines().map(str::trim).collect();
        let scan = lines
            .iter()
            .position(|line| line.contains("partitions=3"))
            .unwrap();
        assert!(lines[scan - 1].starts_with("FilterExec: AF"), "{plan}");
    }
    // `mt.rows()` never reads the depths, and its rows stay in order.
    assert!(!rows.contains("DP"), "{rows}");
    assert!(
        !rows.contains("SortExec") && !rows.contains("Coalesce"),
        "{rows}"
    );
    // `mt.cols()` has one exchange, of the partial means.
    assert_eq!(cols.matches("CoalescePartitionsExec").count(), 1, "{cols}");
}

/// `F[row] = read R.{rid}[row], E.{DP}[row][col]`
fn entries(dataset: &Dataset) -> Scheduled {
    let part = |frame: &Frame, field: &str, nested| ReadPart {
        frame: frame.clone(),
        fields: vec![field.into()],
        nested,
    };
    let every = ("col".into(), Places::Every(dataset.extent("col")));
    let parts = vec![
        part(&dataset.rows, "rid", vec![]),
        part(&dataset.entries, "DP", vec![every]),
    ];
    Scheduled::read(&["row"], parts).unwrap()
}

/// DataFusion merges the two projections, so the lambda moves onto a wider input.
#[test]
fn a_lambda_can_move_onto_a_wider_input() {
    let list = make_array(vec![lit(1_i64), lit(2_i64)]);
    let twice = element(0, &DataType::Int64) + element(0, &DataType::Int64);
    let action = LogicalPlanBuilder::values(vec![vec![list, lit(7_i64)]])
        .and_then(|plan| plan.project([column("column1")]))
        .and_then(|plan| plan.alias("q"))
        .and_then(|plan| plan.project([zip_map(vec![column("column1")], twice).alias("x")]))
        .and_then(LogicalPlanBuilder::build)
        .unwrap();
    let ty = HailType::array(HailType::Int64);
    let layout = Layout {
        top: vec![],
        rows: Rows::Every,
        fields: vec![],
    };
    let lowered = Lowered {
        materialized: vec![],
        action,
        layout,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let engine = Engine::new(SessionConfig::new());
    let plan = runtime.block_on(engine.physical_plan(&lowered)).unwrap();
    let plan = displayable(plan.as_ref()).indent(false).to_string();
    assert_eq!(plan.matches("ProjectionExec").count(), 1, "{plan}");
    let batches = runtime.block_on(engine.run(&lowered)).unwrap();
    let expected = vec![Value::Array(vec![Value::Int64(2), Value::Int64(4)])];
    assert_eq!(from_arrow(&ty, batches[0].column(0).as_ref()), expected);
}

#[test]
fn an_aggregate_that_nothing_reads_is_not_computed() {
    let dataset = five_by_four();
    let at = |frame| vec![read_at("F", frame, [("row", "r"), ("col", "c")])];
    let row = [("row", "r")];
    let total = output("total", [], Some("sum"), term([Expr::field("F", "DP")]));
    let grown = statement(
        Some("F"),
        ["r", "c"],
        at(&entries(&dataset)),
        row,
        vec![total],
    );
    let grown = Scheduled::statement(grown).unwrap();
    let returned = |field: &str| {
        let outputs = vec![output(field, [], None, term([Expr::field("F", field)]))];
        let inputs = vec![read_at("F", &grown, row)];
        let returned = Scheduled::statement(statement(None, ["r"], inputs, row, outputs));
        physical_plan(&dataset, &ScheduledAction::Collect(returned.unwrap()))
    };
    assert!(returned("total").contains("over(sum)"));
    let plan = returned("rid");
    assert!(
        !plan.contains("over(sum)") && !plan.contains("DP"),
        "{plan}"
    );
}

#[test]
fn a_form_that_is_not_built_is_an_error_that_names_it() {
    let dataset = five_by_four();
    let f = entries(&dataset);
    let form = |statement| {
        let action = ScheduledAction::Collect(Scheduled::statement(statement).unwrap());
        let memory = Memory {
            dataset: &dataset,
            partitions: 1,
            batch_size: 8,
        };
        match lower(&action, &memory) {
            Err(LowerError::NotBuilt { form, frame }) => {
                assert!(frame.starts_with("x["), "{frame}");
                form
            }
            other => panic!("{other:?}"),
        }
    };
    let sum = |field: &str, nested: &[(&str, &str)]| {
        let mut sum = output("x", [], Some("sum"), term([Expr::field("F", field)]));
        let nested = nested.iter().map(|&(role, var)| (role.into(), var.into()));
        sum.nested = nested.collect();
        vec![sum]
    };
    let whole = |name| read_at(name, &f, [("row", "r"), ("col", "c")]);
    let row = [("row", "r")];

    let joined = statement(
        None,
        ["r", "c"],
        vec![whole("F"), whole("G")],
        row,
        sum("DP", &[]),
    );
    assert_eq!(form(joined), "a join");

    let opened = output("DP", [], None, term([Expr::field("F", "DP")]));
    let entry = [("row", "r"), ("col", "c")];
    let opened = statement(None, ["r", "c"], vec![whole("F")], entry, vec![opened]);
    let opened = Scheduled::statement(opened).unwrap();
    let by_row = statement(
        None,
        ["r", "c"],
        vec![read_at("F", &opened, entry)],
        row,
        sum("DP", &[]),
    );
    assert_eq!(form(by_row), "a reduction that keeps a top-level variable");

    let lists = sum("rid", &[("row", "r")]);
    let lists = statement(None, ["r"], vec![read_at("F", &f, row)], [], lists);
    assert_eq!(
        form(lists),
        "a list of aggregates along a top-level variable"
    );

    let places = Body::Index(Subscript::Var("r".into()));
    let places = vec![output("x", [], None, places)];
    let places = statement(None, ["r"], vec![read_at("F", &f, row)], row, places);
    assert_eq!(form(places), "returning an index field");
}
