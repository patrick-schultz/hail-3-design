//! A pipeline of methods means what Hail 2 says it does, and what Hail 2 rejects is an error.

use std::collections::BTreeMap;

use proptest::prelude::*;
use serde_json::Value as Json;

use crate::expr::{self, TypeError};
use crate::frames::{
    Action, Dimension, DimensionKind, Domain, Frame, FrameError, FrameKind, Key, SourceId,
};
use crate::hail2::{Axis, COVERED, Expr, Hail2Error, MatrixTable, PRESENT, Table, VariantDataset};
use crate::model::{ModelField, ModelFrame, OnError, eval};
use crate::restrict::restrict;
use crate::testing::frames::{Dataset, dataset, read_back, same};
use crate::testing::hail2::{
    Method, Named, Reference, annotate, field, keep, matrix_table, pipeline, pipeline_on, run,
    run_on, variant_dataset,
};
use crate::testing::{Choices, generated};
use crate::types::{HailType, Name, Value};

fn evaluate(action: &Action, dataset: &Dataset) -> ModelFrame {
    let read = |source: &_, frame: &_| dataset.read(source, frame);
    eval(action, &read, OnError::Raise).unwrap()
}

/// The rows and the columns that a pipeline returns, before and after `restrict`.
fn check(mt: &MatrixTable, reference: &Reference, dataset: &Dataset) -> Result<(), TestCaseError> {
    for (axis, table) in [(Axis::Rows, mt.rows()), (Axis::Cols, mt.cols().unwrap())] {
        let (action, expected) = (table.collect(), reference.table(axis));
        prop_assert_eq!(&evaluate(&action, dataset), &expected, "{}", action);
        let restricted = restrict(&action).unwrap();
        prop_assert_eq!(&evaluate(&restricted, dataset), &expected, "{}", restricted);
        // And so does what is read back from either.
        for action in [&action, &restricted] {
            let frames = action.frames().into_iter();
            let stored = frames.filter(|frame| matches!(frame.kind(), FrameKind::Read { .. }));
            let stored: Vec<Frame> = stored.cloned().collect();
            let read = read_back(action, &stored).map_err(TestCaseError::fail)?;
            prop_assert_eq!(&evaluate(&read, dataset), &expected, "{}", read);
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    #[test]
    fn a_pipeline_means_what_hail_2_defines(
        (dataset, methods) in generated(500, |c| {
            let dataset = dataset(c);
            let methods = pipeline(c, &dataset);
            (dataset, methods)
        })
    ) {
        let reference = methods.iter().fold(Reference::new(&dataset), |on, method| on.call(method));
        check(&run(&methods, &dataset), &reference, &dataset)?;
    }

    /// Every field of the entries reaches the result, which few of the pipelines below let happen.
    #[test]
    fn dense_calls_have_the_call_or_the_block(
        (dataset, calls, blocks) in generated(400, |c| dataset(c).with_variants(c))
    ) {
        let first = |name: &str| {
            let value = Named::aggregate("first", [field(name)], None);
            (Name::from(format!("first {name}")), value)
        };
        let sum = |name: &str| {
            let value = Named::aggregate("sum", [field(name)], None);
            (Name::from(format!("sum {name}")), value)
        };
        let mut fields = vec![("n".into(), Named::aggregate("count", [], None))];
        fields.extend(["GT", "DP", "y"].map(first));
        fields.extend(["DP", "y"].map(sum));
        let of_cols = |(name, value): &(Name, Named)| (format!("{name} by col").into(), value.clone());
        let of_cols = Method::Annotate(Axis::Cols, fields.iter().map(of_cols).collect());
        let methods = [Method::Annotate(Axis::Rows, fields), of_cols];
        let reference = Reference::dense(&dataset, &calls);
        let reference = methods.iter().fold(reference, |on, method| on.call(method));
        let mt = variant_dataset(&dataset, &calls, &blocks).to_dense_mt().unwrap();
        check(&run_on(&methods, mt), &reference, &dataset)?;
    }

    #[test]
    fn a_pipeline_on_dense_calls_means_what_hail_2_defines(
        ((dataset, calls, blocks), methods) in generated(700, |c| {
            let variants = dataset(c).with_variants(c);
            let methods = pipeline_on(c, Reference::dense(&variants.0, &variants.1));
            (variants, methods)
        })
    ) {
        let reference = Reference::dense(&dataset, &calls);
        let reference = methods.iter().fold(reference, |on, method| on.call(method));
        let mt = variant_dataset(&dataset, &calls, &blocks).to_dense_mt().unwrap();
        check(&run_on(&methods, mt), &reference, &dataset)?;
    }
}

#[test]
fn relatedness_is_what_hail_2_defines() {
    let count = std::cell::Cell::new(0);
    let programs = generated(700, |c| {
        let variants = dataset(c).with_variants(c);
        // Some with entries that are filtered.
        let is_dense = c.one_in(2);
        let reference = match is_dense {
            true => Reference::dense(&variants.0, &variants.1),
            false => Reference::new(&variants.0),
        };
        let methods = pipeline_on(c, reference);
        (variants, methods, is_dense)
    });
    let config = ProptestConfig::with_cases(400);
    proptest!(config, |(((dataset, calls, blocks), methods, is_dense) in programs)| {
        let (reference, mt) = if is_dense {
            let vds = variant_dataset(&dataset, &calls, &blocks);
            (Reference::dense(&dataset, &calls), vds.to_dense_mt().unwrap())
        } else {
            (Reference::new(&dataset), matrix_table(&dataset))
        };
        let reference = methods.iter().fold(reference, |on, method| on.call(method));
        let mt = run_on(&methods, mt);
        if let Some((call, expected)) = reference.relatedness() {
            let matrix = mt.genetic_relatedness_matrix(&mt.field(&call).unwrap()).unwrap();
            let action = matrix.collect();
            for action in [&restrict(&action).unwrap(), &action] {
                let checked = same(&expected, &evaluate(action, &dataset));
                prop_assert!(checked.is_ok(), "{:?}\n{}", checked, action);
            }
            count.set(count.get() + 1);
        }
    });
    assert!(count.get() > 200, "{}", count.get());
}

/// ```python
/// mt = hl.vds.to_dense_mt(vds)
/// mt = mt.annotate_rows(n = hl.agg.count(), dp = hl.agg.filter(mt.DP > 1, hl.agg.mean(mt.DP)))
/// ```
#[test]
fn dense_calls_are_a_statement_with_two_branches() {
    let choices = &mut Choices::new(vec![4, 3]);
    let (dataset, calls, blocks) = dataset(choices).with_variants(choices);
    let mt = variant_dataset(&dataset, &calls, &blocks)
        .to_dense_mt()
        .unwrap();
    let one = expr::Expr::Literal(HailType::Int32, Value::Int32(1));
    let deep = expr::Expr::apply(">", [field("DP"), one]);
    let fields = [
        annotate(Axis::Rows, "n", Named::aggregate("count", [], None)),
        annotate(
            Axis::Rows,
            "dp",
            Named::aggregate("mean", [field("DP")], Some(deep)),
        ),
    ];
    let action = restrict(&run_on(&fields, mt).rows().collect()).unwrap();
    let expected = "\
R1 [row] {+ at_locus: ->? genome (1:1, ord)} = lookup(R.{rid} in Genome)
F [row, col] = {
  DP[r, c] <- first(V.DP[r, c])  where V.present[r, c]
  exists[r, c] <- first(True)  where V.present[r, c]

  DP[r, c] <- first(B.DP[c, R1.at_locus[r]])  where B.covered[c, R1.at_locus[r]]
  exists[r, c] <- first(True)  where B.covered[c, R1.at_locus[r]]
}
";
    assert!(action.to_string().contains(expected), "{action}");
    let weight = "where F.exists[r, c] & (F.DP[r, c] > 1)";
    assert!(action.to_string().contains(weight), "{action}");
}

/// The layer has a field of the entries called `exists`, which makes way for one of the user's.
#[test]
fn a_field_can_be_called_exists() {
    let choices = &mut Choices::new(vec![4, 3]);
    let (dataset, calls, blocks) = dataset(choices).with_variants(choices);
    let mt = variant_dataset(&dataset, &calls, &blocks)
        .to_dense_mt()
        .unwrap();
    let hidden = Hail2Error::UnknownField("exists".into());
    assert_eq!(mt.field("exists").unwrap_err(), hidden);

    let defined = |name: &str| expr::Expr::apply("is_defined", [field(name)]);
    let not = |name: &str| expr::Expr::apply("~", [field(name)]);
    let count =
        |name: &str, filter| annotate(Axis::Rows, name, Named::aggregate("count", [], filter));
    for axis in [Axis::Rows, Axis::Cols, Axis::Entries] {
        let of = match axis {
            Axis::Rows => "rid",
            Axis::Cols => "s",
            Axis::Entries => "DP",
        };
        let methods = [
            annotate(axis, "exists", defined(of)),
            // The name that the field of the layer has now, and another value for the user's.
            annotate(axis, "exists_2", not("exists")),
            annotate(axis, "exists", not("exists_2")),
            count("n", None),
            count("n_true", Some(field("exists"))),
            count("n_false", Some(field("exists_2"))),
        ];
        let reference = Reference::dense(&dataset, &calls);
        let reference = methods.iter().fold(reference, |on, method| on.call(method));
        let mt = run_on(&methods, mt.clone());
        assert_eq!(mt.field("exists").unwrap().ty(), &HailType::Bool);
        check(&mt, &reference, &dataset).unwrap();
    }
}

/// A field of the reference data stands for one of the calls by its name, and `GT` for `LGT`.
#[test]
fn a_block_has_the_genotype_that_it_stores() {
    let choices = &mut Choices::new(vec![4, 3]);
    let (dataset, calls, _) = dataset(choices).with_variants(choices);
    let roles = |frame: &Frame| frame.roles().clone();
    let frame = |of: &str, roles, genotype: &str, flag: &str| {
        let source = SourceId {
            path: "vds".into(),
            version: "1".into(),
        };
        let fields = [(genotype, HailType::Call), (flag, HailType::Bool)];
        let fields = fields.map(|(name, ty)| (name.into(), ty));
        Frame::read(&source, of, roles, fields.into()).unwrap()
    };
    let domain = Domain {
        contig: "chr1".into(),
        length: 6,
    };
    let along = [
        ("genome".into(), Dimension::continuous("genome", domain)),
        ("col".into(), roles(&dataset.cols)["col"].clone()),
    ];
    let dense = |of_calls, of_blocks| {
        let calls = frame("V", roles(&calls), of_calls, PRESENT);
        let blocks = frame("B", along.clone().into(), of_blocks, COVERED);
        let mt = variant_dataset(&dataset, &calls, &blocks)
            .to_dense_mt()
            .unwrap();
        let first = Named::aggregate(
            "count",
            [],
            Some(expr::Expr::apply("is_defined", [field(of_calls)])),
        );
        let action = run_on(&[annotate(Axis::Rows, "x", first)], mt)
            .rows()
            .collect();
        restrict(&action).unwrap().to_string()
    };
    assert!(dense("LGT", "LGT").contains("first(B.LGT["));
    assert!(dense("LGT", "GT").contains("first(B.GT["));
    assert!(dense("GT", "LGT").contains("first(B.LGT["));
}

#[test]
fn a_variant_dataset_says_where_it_has_something() {
    let choices = &mut Choices::new(vec![4, 3]);
    let (dataset, calls, blocks) = dataset(choices).with_variants(choices);
    let vds = |calls: &Frame, blocks: &Frame| {
        let [rows, cols] = [&dataset.rows, &dataset.cols].map(Frame::clone);
        VariantDataset::new(rows, cols, calls.clone(), blocks.clone(), vec![])
    };
    assert!(vds(&calls, &blocks).is_ok());
    let error = vds(&dataset.entries, &blocks).unwrap_err();
    assert_eq!(error, Hail2Error::UnknownField(PRESENT.into()));
    let error = vds(&calls, &dataset.entries).unwrap_err();
    assert_eq!(error, Hail2Error::UnknownField(COVERED.into()));
}

/// The dataset of `fixtures/to_dense_mt.json`, which `fixtures/generate_vds.py` writes.
struct Fixture(Json);

impl Fixture {
    const CALLED: [(&str, HailType); 4] = [
        ("LGT", HailType::Call),
        ("DP", HailType::Int32),
        ("GQ", HailType::Int32),
        ("PID", HailType::Str),
    ];

    fn list(&self, name: &str) -> &[Json] {
        self.0[name].as_array().unwrap()
    }

    fn number(json: &Json) -> usize {
        usize::try_from(json.as_u64().unwrap()).unwrap()
    }

    fn value(ty: &HailType, json: &Json) -> Value {
        let number = || i32::try_from(json.as_i64().unwrap()).unwrap();
        match ty {
            _ if json.is_null() => Value::NA,
            HailType::Call => Value::Call(number()),
            HailType::Int32 => Value::Int32(number()),
            HailType::Int64 => Value::Int64(json.as_i64().unwrap()),
            HailType::Str => Value::Str(json.as_str().unwrap().into()),
            other => unreachable!("no {other} in this fixture"),
        }
    }

    fn column(ty: &HailType, values: impl Iterator<Item = Json>) -> ModelField {
        ModelField::Values(values.map(|value| Fixture::value(ty, &value)).collect())
    }

    /// Fields that are `NA`, and a flag that is false, but at the cells of some items.
    fn sparse<'a>(
        cells: usize,
        fields: &[(&str, HailType)],
        flag: &str,
        items: impl Iterator<Item = (usize, &'a Json)>,
    ) -> BTreeMap<Name, ModelField> {
        let mut values = vec![vec![Value::NA; cells]; fields.len()];
        let mut flags = vec![Value::Bool(false); cells];
        for (cell, item) in items {
            flags[cell] = Value::Bool(true);
            for ((name, ty), column) in fields.iter().zip(&mut values) {
                column[cell] = Fixture::value(ty, &item[name]);
            }
        }
        let names = fields.iter().map(|(name, _)| Name::from(*name));
        let mut fields: BTreeMap<_, _> = names
            .zip(values.into_iter().map(ModelField::Values))
            .collect();
        fields.insert(flag.into(), ModelField::Values(flags));
        fields
    }

    /// What is stored, by the names `R`, `C`, `V` and `B`.
    fn data(&self) -> BTreeMap<Name, ModelFrame> {
        let [length, cols] = ["length", "n_cols"].map(|name| Fixture::number(&self.0[name]));
        let rows = self.list("rows");
        let of_rows =
            |name: &str, ty| Fixture::column(&ty, rows.iter().map(|row| row[name].clone()));
        let samples = (0..cols)
            .map(|c| Value::Str(format!("s{c:02}").into()))
            .collect();
        let place = |item: &Json, name: &str| Fixture::number(&item[name]);
        // The roles of a model frame are in the order of their names.
        let calls = self.list("calls").iter();
        let calls = calls.map(|x| (place(x, "col") * rows.len() + place(x, "row"), x));
        let blocks = self.list("blocks").iter().flat_map(|x| {
            let first = place(x, "col") * length + place(x, "start") - 1;
            (first..first + place(x, "length")).map(move |cell| (cell, x))
        });
        let frame = |extents: &[(&str, usize)], fields| {
            let extents = extents
                .iter()
                .map(|(role, extent)| ((*role).into(), *extent));
            let extents = extents.collect();
            ModelFrame { extents, fields }
        };
        let of_blocks = [
            ("DP", HailType::Int32),
            ("GQ", HailType::Int32),
            ("MIN_DP", HailType::Int32),
        ];
        [
            (
                "R".into(),
                frame(
                    &[("row", rows.len())],
                    [
                        ("locus".into(), of_rows("locus", HailType::Int32)),
                        ("alt".into(), of_rows("alt", HailType::Str)),
                        ("group".into(), of_rows("group", HailType::Str)),
                    ]
                    .into(),
                ),
            ),
            (
                "C".into(),
                frame(
                    &[("col", cols)],
                    [("s".into(), ModelField::Values(samples))].into(),
                ),
            ),
            (
                "V".into(),
                frame(
                    &[("row", rows.len()), ("col", cols)],
                    Fixture::sparse(rows.len() * cols, &Fixture::CALLED, PRESENT, calls),
                ),
            ),
            (
                "B".into(),
                frame(
                    &[("genome", length), ("col", cols)],
                    Fixture::sparse(length * cols, &of_blocks, COVERED, blocks),
                ),
            ),
        ]
        .into()
    }

    fn dense(&self) -> MatrixTable {
        let source = SourceId {
            path: "vds".into(),
            version: "1".into(),
        };
        let discrete = |name, key: &[&str]| {
            let kind = DimensionKind::Discrete {
                key: Key::Fields(key.iter().map(|name| Name::from(*name)).collect()),
                ties: false,
            };
            (Name::from(name), Dimension::read(&source, name, kind))
        };
        let domain = Domain {
            contig: "chr1".into(),
            length: i32::try_from(Fixture::number(&self.0["length"])).unwrap(),
        };
        let [row, col] = [discrete("row", &["locus", "alt"]), discrete("col", &["s"])];
        let genome = ("genome".into(), Dimension::continuous("genome", domain));
        let read = |name: &str, roles: &[&(Name, Dimension)], fields: &[(&str, HailType)]| {
            let roles = roles.iter().map(|role| (*role).clone()).collect();
            let fields = fields.iter().map(|(name, ty)| ((*name).into(), ty.clone()));
            Frame::read(&source, name, roles, fields.collect()).unwrap()
        };
        let (int, text, flag) = (HailType::Int32, HailType::Str, HailType::Bool);
        let mut called = Fixture::CALLED.to_vec();
        called.push((PRESENT, flag.clone()));
        let rows = [
            ("locus", int.clone()),
            ("alt", text.clone()),
            ("group", text.clone()),
        ];
        let blocks = [
            ("DP", int.clone()),
            ("GQ", int.clone()),
            ("MIN_DP", int),
            (COVERED, flag),
        ];
        let vds = VariantDataset::new(
            read("R", &[&row], &rows),
            read("C", &[&col], &[("s", text)]),
            read("V", &[&row, &col], &called),
            read("B", &[&genome, &col], &blocks),
            vec!["s".into()],
        );
        vds.unwrap().to_dense_mt().unwrap()
    }
}

/// Some fields of a table, as rows.
fn rows_of(table: &Table, fields: &[&str], fixture: &Fixture) -> Vec<Vec<Value>> {
    let data = fixture.data();
    let read = |_: &SourceId, frame: &Name| data[frame].clone();
    let action = restrict(&table.collect()).unwrap();
    let frame = eval(&action, &read, OnError::Raise).unwrap();
    let columns = fields.iter().map(|name| match &frame.fields[*name] {
        ModelField::Values(values) => values,
        ModelField::Index(_) => panic!("{name} is an index field"),
    });
    let columns: Vec<_> = columns.collect();
    let count = columns[0].len();
    (0..count)
        .map(|i| columns.iter().map(|column| column[i].clone()).collect())
        .collect()
}

#[test]
fn dense_calls_are_what_hail_2_makes_of_them() {
    let json = include_str!("../../fixtures/to_dense_mt.json");
    let fixture = Fixture(serde_json::from_str(json).unwrap());
    let mt = fixture.dense();
    let field = |mt: &MatrixTable, name| mt.field(name).unwrap();
    let aggregate = |name, args| Expr::aggregate(name, args).unwrap();
    let is_true = |condition| count().filter(&condition).unwrap();
    let int = |x| Expr::literal(HailType::Int32, Value::Int32(x)).unwrap();
    let statistics = [
        ("n", count()),
        (
            "called",
            is_true(Expr::apply("is_defined", vec![field(&mt, "LGT")]).unwrap()),
        ),
        (
            "deep",
            is_true(Expr::apply(">", vec![field(&mt, "DP"), int(20)]).unwrap()),
        ),
        ("dp", aggregate("sum", vec![field(&mt, "DP")])),
    ];
    let names = statistics.clone().map(|(name, _)| name);
    let statistics = statistics.map(|(name, value)| (Name::from(name), value));
    let numbers = |name: &str| -> Vec<Vec<Value>> {
        let rows = fixture.list(name).iter();
        let row = |row: &Json| {
            let values = row.as_array().unwrap().iter();
            values
                .map(|x| Fixture::value(&HailType::Int64, x))
                .collect()
        };
        rows.map(row).collect()
    };
    let by_row = mt.annotate_rows(&statistics).unwrap().rows();
    assert_eq!(rows_of(&by_row, &names, &fixture), numbers("by_row"));
    let by_col = mt.annotate_cols(&statistics).unwrap().cols().unwrap();
    assert_eq!(rows_of(&by_col, &names, &fixture), numbers("by_col"));

    // The entries of a column, as an aggregation over that column alone. A filtered one counts as none.
    let columns = Fixture::number(&fixture.0["n_cols"]);
    for (c, name) in (0..columns).map(|c| (c, format!("s{c:02}"))) {
        let name = Expr::literal(HailType::Str, Value::Str(name.into())).unwrap();
        let is_it = Expr::apply("==", vec![field(&mt, "s"), name]).unwrap();
        let own = |value: Expr| value.filter(&is_it).unwrap();
        let fields = Fixture::CALLED.iter();
        let fields = fields.map(|(name, _)| {
            (
                Name::from(*name),
                own(aggregate("first", vec![field(&mt, name)])),
            )
        });
        let fields: Vec<_> = fields.chain([("n".into(), own(count()))]).collect();
        let names = ["LGT", "DP", "GQ", "PID", "n"].map(|name| Name::from(format!("one {name}")));
        let fields: Vec<_> = names
            .iter()
            .cloned()
            .zip(fields.into_iter().map(|(_, x)| x))
            .collect();
        let names: Vec<&str> = names.iter().map(|name| &**name).collect();
        let found = rows_of(&mt.annotate_rows(&fields).unwrap().rows(), &names, &fixture);
        let types = Fixture::CALLED.iter().map(|(_, ty)| ty.clone());
        let types: Vec<HailType> = types.chain([HailType::Int64]).collect();
        let expected = fixture.list("entries").iter().map(|row| {
            let entry = &row[c];
            let value = |(i, ty): (usize, &HailType)| match (entry.is_null(), i) {
                (true, 4) => Value::Int64(0),
                (true, _) => Value::NA,
                _ => Fixture::value(ty, &entry[i]),
            };
            types.iter().enumerate().map(value).collect()
        });
        assert_eq!(found, expected.collect::<Vec<Vec<Value>>>());
    }

    let by_group = [("group".into(), field(&mt, "group"))];
    let n = [("n".into(), count())];
    let grouped = mt.group_rows_by(&by_group).unwrap().aggregate(&n).unwrap();
    let total = aggregate("sum", vec![field(&grouped, "n")]);
    let grouped = grouped.annotate_rows(&[("cells".into(), count()), ("total".into(), total)]);
    let found = rows_of(
        &grouped.unwrap().rows(),
        &["group", "cells", "total"],
        &fixture,
    );
    let types = [HailType::Str, HailType::Int64, HailType::Int64];
    let expected = fixture.list("by_group").iter().map(|row| {
        let values = types.iter().enumerate();
        values.map(|(i, ty)| Fixture::value(ty, &row[i])).collect()
    });
    assert_eq!(found, expected.collect::<Vec<Vec<Value>>>());
}

#[test]
fn relatedness_is_what_hail_2_computes() {
    let json = include_str!("../../fixtures/to_dense_mt.json");
    let fixture = Fixture(serde_json::from_str(json).unwrap());
    let mt = fixture.dense();
    let calls = mt.field("LGT").unwrap();
    let action = mt.genetic_relatedness_matrix(&calls).unwrap().collect();
    let data = fixture.data();
    let read = |_: &SourceId, frame: &Name| data[frame].clone();
    let found = eval(&restrict(&action).unwrap(), &read, OnError::Raise).unwrap();
    let cells = fixture.list("relatedness").iter();
    let cells = cells.flat_map(|row| row.as_array().unwrap());
    let cells = cells.map(|cell| Value::Float64(cell.as_f64().unwrap()));
    let expected = ModelFrame {
        fields: [("x".into(), ModelField::Values(cells.collect()))].into(),
        extents: found.extents.clone(),
    };
    assert_eq!(same(&expected, &found), Ok(()));
}

fn error(method: &Method) -> Hail2Error {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    method.call(&matrix_table(&dataset)).unwrap_err()
}

#[test]
fn what_hail_2_rejects_is_an_error() {
    let count = || Named::aggregate("count", [], None);
    let entry = annotate(Axis::Rows, "x", field("DP"));
    assert_eq!(
        error(&entry),
        Hail2Error::OutOfScope("DP".into(), Axis::Entries, "annotate_rows")
    );
    assert_eq!(
        error(&keep(Axis::Cols, field("AF"))),
        Hail2Error::OutOfScope("AF".into(), Axis::Rows, "filter_cols")
    );
    assert_eq!(
        error(&annotate(Axis::Rows, "x", field("dp"))),
        Hail2Error::UnknownField("dp".into())
    );
    assert_eq!(
        error(&annotate(Axis::Rows, "rid", field("rid"))),
        Hail2Error::KeyReplaced("rid".into())
    );
    assert_eq!(
        error(&annotate(Axis::Rows, "DP", count())),
        Hail2Error::NameInUse("DP".into(), Axis::Entries)
    );
    assert_eq!(
        error(&annotate(Axis::Entries, "x", count())),
        Hail2Error::CannotAggregate("annotate_entries")
    );
    assert!(matches!(
        error(&keep(Axis::Rows, count())),
        Hail2Error::Frame(FrameError::BadCondition(_))
    ));
}

/// Hail 2 can sort by any type, and a table in another order would be a wrong answer.
#[test]
fn columns_with_a_key_that_cannot_be_sorted_are_not_returned() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let mt = matrix_table(&dataset).key_cols_by(&["w".into()]).unwrap();
    assert!(matches!(mt.cols(), Err(Hail2Error::NotBuilt(_))));
    assert!(mt.key_cols_by(&[]).unwrap().cols().is_ok());
    let unknown = matrix_table(&dataset)
        .key_cols_by(&["t".into()])
        .unwrap_err();
    assert_eq!(unknown, Hail2Error::UnknownField("t".into()));
}

fn small() -> MatrixTable {
    matrix_table(&dataset(&mut Choices::new(vec![4, 3])))
}

#[test]
fn an_aggregation_that_is_written_twice_is_computed_once() {
    let mt = small();
    let mean = || Expr::aggregate("mean", vec![mt.field("DP").unwrap()]).unwrap();
    let twice = Expr::apply("+", vec![mean(), mean()]).unwrap();
    let mt = mt.annotate_rows(&[("x".into(), twice)]).unwrap();
    let action = mt.rows().collect().to_string();
    assert_eq!(action.matches("mean").count(), 1, "{action}");
}

/// Reading the new field would be a wrong answer.
#[test]
fn a_field_is_of_the_matrix_table_it_was_read_from() {
    let mt = small();
    let old = mt.field("AF").unwrap();
    let zero = Expr::literal(HailType::Float64, Value::Float64(0.0)).unwrap();
    let above = Expr::apply(">", vec![old, zero.clone()]).unwrap();
    let new = mt.annotate_rows(&[("AF".into(), zero)]).unwrap();
    assert_eq!(
        new.filter_rows(&above, true).unwrap_err(),
        Hail2Error::OtherDataset("AF".into(), "filter_rows")
    );
    // The rows did not change here, so it is still one of their fields.
    let count = Expr::aggregate("count", vec![]).unwrap();
    let new = mt.annotate_cols(&[("n".into(), count)]).unwrap();
    assert!(new.filter_rows(&above, true).is_ok());
}

#[test]
fn a_type_error_is_found_where_the_expression_is_made() {
    let af = small().field("AF").unwrap();
    let text = Expr::literal(HailType::Str, Value::Str("x".into())).unwrap();
    assert!(matches!(
        Expr::apply("+", vec![af.clone(), text]),
        Err(TypeError::NoSuchFunction { .. })
    ));
    assert!(matches!(
        count().filter(&af),
        Err(Hail2Error::Frame(FrameError::BadCondition(_)))
    ));
}

fn count() -> Expr {
    Expr::aggregate("count", vec![]).unwrap()
}

/// `hl.agg.filter(a, hl.agg.filter(b, x))`, where `x` has two aggregations.
#[test]
fn a_filter_is_of_every_aggregation_in_an_expression() {
    let mt = small();
    let above = |least| {
        let least = Expr::literal(HailType::Int32, Value::Int32(least)).unwrap();
        Expr::apply(">", vec![mt.field("DP").unwrap(), least]).unwrap()
    };
    let sum = Expr::aggregate("sum", vec![mt.field("DP").unwrap()]).unwrap();
    let both = Expr::apply("+", vec![count(), sum]).unwrap();
    let filtered = both.filter(&above(1)).unwrap().filter(&above(0)).unwrap();
    let mt = mt.annotate_rows(&[("x".into(), filtered)]).unwrap();
    let action = mt.rows().collect().to_string();
    assert_eq!(
        action
            .matches("(E.DP[r, c] > 0) & (E.DP[r, c] > 1)")
            .count(),
        2,
        "{action}"
    );
    assert_eq!(
        above(1).filter(&above(0)).unwrap_err(),
        Hail2Error::NothingToFilter
    );
}

#[test]
fn numbers_of_different_types_are_converted_to_one_that_holds_both() {
    let of = |ty: HailType, value| Expr::literal(ty, value).unwrap();
    let small = || of(HailType::Int32, Value::Int32(1));
    let large = || of(HailType::Int64, Value::Int64(1));
    let real = || of(HailType::Float64, Value::Float64(0.5));
    let sum = |a, b| Expr::apply("+", vec![a, b]).unwrap().ty().clone();
    assert_eq!(sum(small(), small()), HailType::Int32);
    assert_eq!(sum(small(), large()), HailType::Int64);
    assert_eq!(sum(large(), real()), HailType::Float64);
    let yes = of(HailType::Bool, Value::Bool(true));
    let either = Expr::if_else(yes.clone(), small(), real()).unwrap();
    assert_eq!(*either.ty(), HailType::Float64);
    assert!(Expr::if_else(yes.clone(), yes, real()).is_err());
}

/// ```python
/// mt.annotate_rows(score = table[mt.gene].score)
/// ```
#[test]
fn a_lookup_is_an_index_field_and_a_read_through_it() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let table = Table::new(dataset.table.clone());
    let score = Named::lookup(table, field("gene"), "score");
    let mt = run(&[annotate(Axis::Rows, "score", score)], &dataset);
    let expected = "\
dims:
  row  : key(rid)
  row1 : key(name)

R [row] = read mt@1.R {rid, AF, gene}
T [row1] = read ht@1.T {name, score}
R1 [row] {+ at: ->? row1} = lookup(R.{gene} in T)
R2 = R + { score[r] = T.score[R1.at[r]] }
collect R2
";
    let restricted = restrict(&mt.rows().collect()).unwrap();
    assert_eq!(restricted.to_string(), expected);
}

/// ```python
/// mt = mt.group_rows_by(mt.gene).aggregate(dp = hl.agg.mean(mt.DP))
/// mt = mt.key_cols_by().select_cols().annotate_cols(x = hl.agg.sum(mt.dp))
/// ```
#[test]
fn entries_are_written_into_groups_through_an_index_field() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let of = |name: &str, value: Named| vec![(name.into(), value)];
    let mean = Named::aggregate("mean", [field("DP")], None);
    let sum = Named::aggregate("sum", [field("dp")], None);
    let methods = [
        Method::GroupRows(of("gene", field("gene").into()), of("dp", mean)),
        annotate(Axis::Cols, "x", sum),
    ];
    let cols = run(&methods, &dataset).cols().unwrap();
    let expected = "\
R [row] = read mt@1.R {gene}
G [row1 : key(gene)] {gene}, R1 [row] {+ to_group: -> row1 (onto)} = group(R, gene)
E [row, col] = read mt@1.E {DP}
F [row1, col] = { a0[R1.to_group[r], c] <- mean(E.DP[r, c]) }
F1 [col] = { a0[c] <- sum(F.a0[r1, c]) }
";
    let restricted = restrict(&cols.collect()).unwrap().to_string();
    assert!(restricted.contains(expected), "{restricted}");
}

/// A Hail 2 user has the key already, since it is what they look up.
#[test]
fn the_row_of_a_table_is_without_its_key() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let table = Table::new(dataset.table.clone());
    let mt = matrix_table(&dataset);
    let row = table.index(&[mt.field("gene").unwrap()]).unwrap();
    let names: Vec<_> = row.fields.iter().map(|(name, _)| &**name).collect();
    assert_eq!(names, ["score", "size"]);
}

/// ```python
/// mt.filter_rows(hl.is_defined(table[mt.gene]))
/// ```
#[test]
fn a_row_is_defined_where_its_key_is_found() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let table = Table::new(dataset.table.clone());
    let mt = matrix_table(&dataset);
    let row = table.index(&[mt.field("gene").unwrap()]).unwrap();
    let mt = mt.filter_rows(&row.is_defined, true).unwrap();
    let restricted = restrict(&mt.rows().collect()).unwrap().to_string();
    let expected = "is_defined(T.name[R1.at[r]])";
    assert!(restricted.contains(expected), "{restricted}");

    let unkeyed = Table::new(dataset.cols.clone());
    let found = unkeyed.index(&[mt.field("gene").unwrap()]);
    assert!(matches!(
        found,
        Err(Hail2Error::Frame(FrameError::NoKey(_)))
    ));
}

#[test]
fn a_lookup_that_is_not_built_is_an_error() {
    let dataset = dataset(&mut Choices::new(vec![4, 3]));
    let table = Table::new(dataset.table.clone());
    let mt = matrix_table(&dataset);
    let [gene, pop, depth] = ["gene", "pop", "DP"].map(|name| mt.field(name).unwrap());
    let either = Expr::apply("coalesce", vec![gene.clone(), pop]).unwrap();
    let score = table.lookup(vec![either], "score").unwrap();
    let annotated = mt.annotate_entries(&[("x".into(), score)]);
    assert!(matches!(annotated, Err(Hail2Error::NotBuilt(_))));

    let nested = table.lookup(vec![gene.clone()], "name").unwrap();
    assert!(matches!(
        table.lookup(vec![nested], "score"),
        Err(Hail2Error::NotBuilt(_))
    ));
    let repeats = Table::new(dataset.rows.sort(&["gene".into()], "up").unwrap());
    let repeated = repeats.lookup(vec![gene.clone()], "AF");
    assert!(matches!(repeated, Err(Hail2Error::NotBuilt(_))));

    assert_eq!(
        table.lookup(vec![depth], "score").unwrap_err().to_string(),
        "(int32) cannot be looked up in a key of (str)"
    );
    let unknown = table.lookup(vec![gene], "scor").unwrap_err();
    assert_eq!(unknown, Hail2Error::UnknownField("scor".into()));
}
