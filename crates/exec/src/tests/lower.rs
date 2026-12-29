//! Running a lowered action gives what the model gives for it, and each form has the stated plan.

use std::cell::Cell;
use std::collections::HashSet;

use arrow::datatypes::DataType;
use datafusion::common::tree_node::TreeNodeRecursion;
use datafusion::functions_nested::expr_fn::make_array;
use datafusion::logical_expr::{LogicalPlan, LogicalPlanBuilder, lit};
use datafusion::physical_plan::displayable;
use datafusion::prelude::SessionConfig;
use hail_core::expr::{Expr, FieldRef};
use hail_core::frames::{
    Body, Frame, Lookup, Places, ReadPart, Scheduled, ScheduledAction, ScheduledBody,
    ScheduledKind, Subscript,
};
use hail_core::functions::lists::{element, zip_map};
use hail_core::layout::{Layout, Rows};
use hail_core::testing::frames::{Dataset, dataset, same, term, weighted};
use hail_core::testing::scheduled::{output, read_at, scheduled_action, statement};
use hail_core::testing::{Choices, generated};
use hail_core::types::{HailType, Value, from_arrow};
use proptest::prelude::*;

use super::source::{Memory, five_by_four, in_threes};
use super::stored::block_on;
use crate::engine::Engine;
use crate::lower::{LowerError, Lowered, Step, lower};
use crate::primitives::column;

#[test]
fn a_lowered_action_gives_what_the_model_gives() {
    let joined = Cell::new(0);
    let actions = generated(700, |c| {
        let dataset = dataset(c);
        let action = scheduled_action(c, &dataset);
        (dataset, action)
    });
    let config = ProptestConfig::with_cases(500);
    proptest!(config, |(
        (dataset, action) in actions,
        partitions in 1..4_usize,
        batch_size in 1..4_usize,
    )| {
        let memory = Memory { dataset: &dataset, partitions, batch_size };
        let checked = memory.run(&action).and_then(|found| same(&memory.expected(&action), &found));
        prop_assert!(checked.is_ok(), "{}\n{}", checked.unwrap_err(), action);

        memory.prints_its_plans(&action).map_err(TestCaseError::fail)?;

        // Every join is a Lookup in a subscript. Two frames that write the same one have one join.
        let (written, planned) = (lookups(&action), joins(&lower(&action, &memory).unwrap()));
        prop_assert!(planned <= written, "{planned} joins\n{action}");
        prop_assert_eq!(planned == 0, written == 0, "{}", action);
        joined.set(joined.get() + usize::from(planned > 0));
    });
    let joined = joined.get();
    assert!(joined > 20, "{joined} joined");
}

/// How many inputs of the statements of an action are read where a Lookup says.
fn lookups(action: &ScheduledAction) -> usize {
    let inputs = |frame: &&Scheduled| match frame.kind() {
        ScheduledKind::Statement(statement) => {
            let inputs = statement.inputs.iter();
            inputs.filter(|input| input.lookup().is_some()).count()
        }
        _ => 0,
    };
    action.frames().iter().map(inputs).sum()
}

/// How many different joins there are in the plans of an action.
fn joins(lowered: &Lowered) -> usize {
    let steps = lowered.materialized.iter().map(|(step, _)| step);
    let mut found = HashSet::new();
    for step in steps.chain([&lowered.action]) {
        let visited = step.plan.apply_with_subqueries(|plan| {
            if matches!(plan, LogicalPlan::Join(_)) {
                found.insert(plan.clone());
            }
            Ok(TreeNodeRecursion::Continue)
        });
        visited.unwrap();
    }
    found.len()
}

fn physical_plans(dataset: &Dataset, action: &ScheduledAction) -> String {
    let memory = in_threes(dataset);
    memory.physical_plans(&lower(action, &memory).unwrap())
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

fn by_itself(plan: LogicalPlan, width: usize) -> Lowered {
    let layout = Layout {
        top: vec![],
        rows: Rows::Every,
        fields: vec![],
    };
    Lowered {
        materialized: vec![],
        action: Step { plan, width },
        layout,
    }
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
    let lowered = by_itself(action, 1);
    let engine = Engine::new(SessionConfig::new());
    let plans = block_on(engine.physical_plans(&lowered)).unwrap();
    let plan = displayable(plans[0].as_ref()).indent(false).to_string();
    assert_eq!(plan.matches("ProjectionExec").count(), 1, "{plan}");
    let batches = block_on(engine.run(&lowered)).unwrap();
    let expected = vec![Value::Array(vec![Value::Int64(2), Value::Int64(4)])];
    assert_eq!(from_arrow(&ty, batches[0].column(0).as_ref()), expected);
}

#[test]
fn a_batch_has_fewer_rows_if_they_are_wide() {
    let sizes = |width, most: usize| {
        let rows = (0..10_i64).rev().map(|i| vec![lit(i)]).collect();
        let plan = LogicalPlanBuilder::values(rows)
            .and_then(|plan| plan.sort([column("column1").sort(true, false)]))
            .and_then(LogicalPlanBuilder::build);
        let engine = Engine::new(SessionConfig::new().with_batch_size(most));
        let batches = block_on(engine.run(&by_itself(plan.unwrap(), width)));
        let batches = batches.unwrap().into_iter();
        batches.map(|batch| batch.num_rows()).collect::<Vec<_>>()
    };
    assert_eq!(sizes(1, 8192), [10]);
    assert_eq!(sizes(32_000, 8192), [4, 4, 2]);
    assert_eq!(sizes(32_000, 3), [3, 3, 3, 1]);
    assert_eq!(sizes(1_000_000_000, 8192), [1; 10]);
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
        physical_plans(&dataset, &ScheduledAction::Collect(returned.unwrap()))
    };
    assert!(returned("total").contains("over(sum)"));
    let plan = returned("rid");
    assert!(
        !plan.contains("over(sum)") && !plan.contains("DP"),
        "{plan}"
    );
}

/// In one partition, `DataFusion` loses track of the order if the filter has the column on the right.
#[test]
fn columns_can_be_sorted_by_a_field_that_a_filter_compared() {
    let dataset = five_by_four();
    let part = ReadPart {
        frame: dataset.cols.clone(),
        fields: vec!["s".into(), "is_case".into(), "pop".into()],
        nested: vec![],
    };
    let c = Scheduled::read(&["col"], vec![part]).unwrap();
    let field = |name| Expr::field("this", name);
    let either = Expr::if_else(field("is_case"), field("s"), field("pop"));
    let same_as = Expr::apply("==", [either, field("s")]);
    let c1 = c.filter(&same_as, "up").unwrap();
    let c2 = c1.sort(&["s".into()], "up_2").unwrap();
    let at = [("col", "c")];
    let fields = ["s", "is_case", "pop"];
    let fields = fields.map(|name| output(name, [], None, term([Expr::field("C", name)])));
    let action = statement(None, ["c"], vec![read_at("C", &c2, at)], at, fields.into());
    let action = ScheduledAction::Collect(Scheduled::statement(action).unwrap());
    let memory = Memory {
        dataset: &dataset,
        partitions: 1,
        batch_size: 8,
    };
    same(&memory.expected(&action), &memory.run(&action).unwrap()).unwrap();
}

/// `at[][c] = lookup(K.pop[], T.name)`, where the key is one value and not one for each column.
#[test]
fn a_lookup_of_one_value_is_the_same_in_every_place() {
    let dataset = dataset(&mut Choices::new(vec![4; 300]));
    let read = |frame: &Frame, role: &str, fields: &[&str]| {
        let part = ReadPart {
            frame: frame.clone(),
            fields: fields.iter().map(|name| (*name).into()).collect(),
            nested: vec![],
        };
        Scheduled::read(&[role], vec![part]).unwrap()
    };
    let small = |statement| Scheduled::statement(statement).unwrap().materialize();
    let copy = |to, nested, field| output(to, nested, None, term([Expr::field("I", field)]));
    let t = read(&dataset.table, "row", &["name", "size"]);
    let inputs = vec![read_at("I", &t, [("row", "t")])];
    let lists = vec![
        copy("name", [("t", "t")], "name"),
        copy("size", [("t", "t")], "size"),
    ];
    let t = small(statement(None, ["t"], inputs, [], lists));
    let c = read(&dataset.cols, "col", &["s", "pop"]);
    let count = output("n", [], Some("count"), term([]));
    let inputs = vec![read_at("I", &c, [("col", "c")])];
    let k = small(statement(
        None,
        ["c"],
        inputs,
        [],
        vec![copy("s", [("col", "c")], "s")],
    ));
    let inputs = vec![read_at("I", &c, [("col", "c")])];
    let n = small(statement(None, ["c"], inputs, [], vec![count]));
    let text = Expr::Literal(HailType::Str, Value::Str("EUR".into()));
    let is_any = Expr::apply(">=", [Expr::field("I", "n"), Expr::field("I", "n")]);
    let one = output(
        "key",
        [],
        None,
        term([Expr::if_else(is_any, text.clone(), text)]),
    );
    let one = small(statement(
        None,
        [],
        vec![read_at("I", &n, [])],
        [],
        vec![one],
    ));

    let lookup = ScheduledBody::Lookup(Lookup {
        at: vec![FieldRef::new("O", "key")],
        key: vec![FieldRef::new("T", "name")],
    });
    let of_cols = [("col", "c")];
    let inputs = vec![
        read_at("K", &k, of_cols),
        read_at("O", &one, []),
        read_at("T", &t, []),
    ];
    let found = small(statement(
        None,
        ["c"],
        inputs,
        [],
        vec![output("at", of_cols, None, lookup)],
    ));
    let mut there = read_at("T", &t, []);
    let through = Subscript::Through(FieldRef::new("L", "at"));
    there.at.insert("t".into(), through.into());
    let size = output("size", [], None, term([Expr::field("T", "size")]));
    let inputs = vec![read_at("L", &found, of_cols), there];
    let sizes = Scheduled::statement(statement(None, ["c"], inputs, of_cols, vec![size]));
    let action = ScheduledAction::Collect(sizes.unwrap());
    let memory = in_threes(&dataset);
    let expected = memory.expected(&action);
    assert!(expected.extents["col"] > 1, "{expected:?}");
    same(&expected, &memory.run(&action).unwrap()).unwrap();
}

/// Each time at other columns: `sum(F.DP[r][up[d]] * F.DP[r][at[d]]) over d`.
#[test]
fn one_relation_can_be_read_twice_with_no_join() {
    let dataset = five_by_four();
    let part = ReadPart {
        frame: dataset.cols.clone(),
        fields: vec!["w".into(), "pop".into()],
        nested: vec![],
    };
    let c = Scheduled::read(&["col"], vec![part]).unwrap();
    let c1 = c.sort(&["pop".into()], "up").unwrap();
    let lists = ["up", "at"].map(|name| {
        let up = Body::Index(Subscript::Through(FieldRef::new("C", "up")));
        output(name, [("col", "d")], None, up)
    });
    let at = [("col", "d")];
    let lists = statement(None, ["d"], vec![read_at("C", &c1, at)], [], lists.into());
    let lists = Scheduled::statement(lists).unwrap().materialize();
    let f = entries(&dataset);
    let through = |name: &str, field| {
        let mut read = read_at(name, &f, [("row", "r")]);
        let at = Subscript::Through(FieldRef::new("K", field));
        read.at.insert("col".into(), at.into());
        read
    };
    let inputs = vec![
        read_at("K", &lists, at),
        through("F", "up"),
        through("G", "at"),
    ];
    let both = [Expr::field("F", "DP"), Expr::field("G", "DP")];
    let sum = output("x", [], Some("sum"), term([Expr::apply("*", both)]));
    let row = [("row", "r")];
    let squares = statement(None, ["r", "d"], inputs, row, vec![sum]);
    let action = ScheduledAction::Collect(Scheduled::statement(squares).unwrap());
    let memory = in_threes(&dataset);
    same(&memory.expected(&action), &memory.run(&action).unwrap()).unwrap();
    let plan = memory.physical_plans(&lower(&action, &memory).unwrap());
    assert!(!plan.contains("Join"), "{plan}");
}

#[test]
fn two_relations_are_joined_by_the_variables_they_share() {
    let dataset = five_by_four();
    let (f, g) = (entries(&dataset), entries(&dataset));
    let read = |name, frame| read_at(name, frame, [("row", "r"), ("col", "c")]);
    let both = Expr::apply("*", [Expr::field("F", "DP"), Expr::field("G", "DP")]);
    let sum = vec![output("x", [], Some("sum"), term([both]))];
    let inputs = vec![read("F", &f), read("G", &g)];
    let row = [("row", "r")];
    let sum = Scheduled::statement(statement(None, ["r", "c"], inputs, row, sum));
    let action = ScheduledAction::Collect(sum.unwrap());
    let memory = in_threes(&dataset);
    same(&memory.expected(&action), &memory.run(&action).unwrap()).unwrap();
    let plan = memory.physical_plans(&lower(&action, &memory).unwrap());
    assert_eq!(plan.matches("Join").count(), 1, "{plan}");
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
                assert!(frame.contains("{x"), "{frame}");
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
    let read = |name, frame| read_at(name, frame, [("row", "r"), ("col", "c")]);
    let whole = |name| read(name, &f);
    let row = [("row", "r")];

    let part = ReadPart {
        frame: dataset.cols.clone(),
        fields: vec!["is_case".into()],
        nested: vec![],
    };
    let cols = Scheduled::read(&["col"], vec![part]).unwrap();
    let inputs = vec![read_at("F", &f, row), read_at("C", &cols, [("col", "c")])];
    let weighed = weighted([Expr::field("F", "rid")], Expr::field("C", "is_case"));
    let weighed = vec![output("x", [], Some("sum"), weighed)];
    let product = statement(None, ["r", "c"], inputs, row, weighed);
    assert_eq!(form(product), "a join");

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
    assert_eq!(
        form(by_row),
        "a reduction to every row of a top-level variable"
    );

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
