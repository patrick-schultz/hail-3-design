use arrow::datatypes::{DataType, Field, Schema};

use crate::layout::{
    Coord, Layout, LayoutError, Level, Rows, Stored, StoredField, schema, validate,
};
use crate::types::{HailType, Name, Value};

fn field(name: &str, value: HailType, nested: &[&str]) -> StoredField {
    StoredField {
        name: name.into(),
        value,
        nested: nested
            .iter()
            .map(|&name| (name.into(), Level::Dense))
            .collect(),
        fill: None,
        stored: Stored::Column,
    }
}

fn layout(top: &[&str], fields: Vec<StoredField>) -> Layout {
    Layout {
        top: top
            .iter()
            .map(|&name| (name.into(), Coord::Position))
            .collect(),
        rows: Rows::Every,
        fields,
    }
}

/// `E.{GT, DP}[r, cb][c]`
fn dense_entries() -> Layout {
    let fields = vec![
        field("GT", HailType::Call, &["c"]),
        field("DP", HailType::Int32, &["c"]),
    ];
    layout(&["r", "cb"], fields)
}

#[test]
fn a_dense_frame_has_a_column_for_each_coordinate_and_a_list_for_each_field() {
    let list = DataType::new_list(DataType::Int32, true);
    let expected = Schema::new(vec![
        Field::new("r", DataType::Int64, false),
        Field::new("cb", DataType::Int64, false),
        Field::new("GT", list.clone(), true),
        Field::new("DP", list, true),
    ]);
    assert_eq!(validate(&dense_entries()), Ok(()));
    assert_eq!(schema(&dense_entries()), expected);
}

#[test]
fn fields_of_one_frame_can_differ_in_their_second_bracket() {
    let mixed = layout(
        &["r"],
        vec![
            field("cr", HailType::Float64, &[]),
            field("GT", HailType::Call, &["c"]),
            field("ld", HailType::Float64, &["v", "w"]),
        ],
    );
    assert_eq!(validate(&mixed), Ok(()));
    let types: Vec<DataType> = schema(&mixed)
        .fields()
        .iter()
        .map(|f| f.data_type().clone())
        .collect();
    let list = |ty| DataType::new_list(ty, true);
    assert_eq!(
        types[1..],
        [
            DataType::Float64,
            list(DataType::Int32),
            list(list(DataType::Float64))
        ]
    );
}

#[test]
fn a_constant_field_takes_no_column() {
    let mut sparse = layout(&["v", "s"], vec![field("present", HailType::Bool, &[])]);
    sparse.rows = Rows::Some;
    sparse.fields[0].fill = Some(Value::Bool(false));
    sparse.fields[0].stored = Stored::Constant(Value::Bool(true));
    assert_eq!(validate(&sparse), Ok(()));
    assert_eq!(schema(&sparse).fields().len(), 2);
}

/// `V [strip, col] {DP[sparse row : flat] fill NA, present[…] = True fill False}`, and `Ref` with runs.
#[test]
fn a_sparse_frame_has_lists_of_calls_or_runs_and_can_have_a_row_for_each() {
    let sparse = |along: &str, coord: Coord, flag: &str| {
        let mut layout = layout(
            &["strip", "col"],
            vec![
                field("DP", HailType::Int32, &[]),
                field(flag, HailType::Bool, &[]),
            ],
        );
        for field in &mut layout.fields {
            field.nested = vec![(along.into(), Level::Sparse(coord.clone()))];
        }
        layout.rows = Rows::Some;
        layout.fields[0].fill = Some(Value::NA);
        layout.fields[1].fill = Some(Value::Bool(false));
        layout.fields[1].stored = Stored::Constant(Value::Bool(true));
        layout
    };
    let columns = |layout: &Layout| -> Vec<(String, DataType)> {
        assert_eq!(validate(layout), Ok(()));
        let schema = schema(layout);
        let fields = schema.fields().iter();
        fields
            .map(|field| (field.name().clone(), field.data_type().clone()))
            .collect()
    };
    let calls = sparse("row", Coord::Flat, "present");
    let runs = sparse("genome", Coord::Run, "covered");
    let own = [
        (
            &calls,
            vec![("row", DataType::Int64), ("DP", DataType::Int32)],
        ),
        (
            &runs,
            ["genome lo", "genome hi", "DP"]
                .map(|name| (name, DataType::Int32))
                .to_vec(),
        ),
    ];
    for (layout, own) in own {
        let with = |ty: &dyn Fn(&DataType) -> DataType| -> Vec<(String, DataType)> {
            let own = own.iter().map(|(name, element)| (*name, ty(element)));
            let top = ["strip", "col"].map(|name| (name, DataType::Int64));
            let columns = top.into_iter().chain(own);
            columns.map(|(name, ty)| (name.to_string(), ty)).collect()
        };
        let in_lists = with(&|ty| DataType::new_list(ty.clone(), true));
        assert_eq!(columns(layout), in_lists);
        assert_eq!(columns(&layout.unnested()), with(&DataType::clone));
    }

    // `R1 [strip][row : flat] {AF}`: the same columns as calls that are stored, with a value at every place.
    let mut rows = layout(&["strip"], vec![field("AF", HailType::Float64, &[])]);
    rows.fields[0].nested = vec![("row".into(), Level::Numbered(Coord::Flat))];
    let list = |ty: DataType| DataType::new_list(ty, true);
    let own = [
        ("strip", DataType::Int64),
        ("row", list(DataType::Int64)),
        ("AF", list(DataType::Float64)),
    ];
    assert_eq!(columns(&rows), own.map(|(name, ty)| (name.to_string(), ty)));
    assert!(rows.sparse().is_empty());
    rows.fields[0].fill = Some(Value::NA);
    let every = LayoutError::UnusedFill("AF".into());
    assert_eq!(validate(&rows), Err(every));

    let mut turned = runs.unnested();
    turned.top.swap(1, 2);
    assert_eq!(
        validate(&turned),
        Err(LayoutError::RunNotLast("genome".into()))
    );
    let rejected = |change: &dyn Fn(&mut Vec<StoredField>)| {
        let mut layout = calls.clone();
        change(&mut layout.fields);
        validate(&layout).unwrap_err()
    };
    let (row, dp) = (Name::from("row"), Name::from("DP"));
    let two_levels = LayoutError::TwoLevels(row.clone());
    for other in [Level::Dense, Level::Sparse(Coord::Position)] {
        let other = |fields: &mut Vec<StoredField>| fields[1].nested[0].1 = other.clone();
        assert_eq!(rejected(&other), two_levels);
    }
    let two = |fields: &mut Vec<StoredField>| fields[0].nested.push(("a".into(), Level::Dense));
    assert_eq!(
        rejected(&two),
        LayoutError::SparseNotAlone(row.clone(), dp.clone())
    );
    assert_eq!(
        rejected(&|fields| fields[0].name = "row".into()),
        LayoutError::RepeatedName(row)
    );
    // A place can be missing from a list on a row that is there.
    let mut every = calls.clone();
    every.rows = Rows::Every;
    assert_eq!(validate(&every), Ok(()));
    every.fields[0].fill = None;
    assert_eq!(validate(&every), Err(LayoutError::NoFill(dp)));
}

#[test]
fn a_layout_that_does_not_make_sense_is_rejected() {
    let rejected = |change: &dyn Fn(&mut Layout)| {
        let mut layout = dense_entries();
        change(&mut layout);
        validate(&layout).unwrap_err()
    };
    assert_eq!(
        rejected(&|layout| layout.fields[1].name = "GT".into()),
        LayoutError::RepeatedName("GT".into())
    );
    assert_eq!(
        rejected(&|layout| layout.fields[0].nested[0].0 = "r".into()),
        LayoutError::RepeatedName("r".into())
    );
    assert_eq!(
        rejected(&|layout| layout.rows = Rows::Some),
        LayoutError::NoFill("GT".into())
    );
    assert_eq!(
        rejected(&|layout| layout.fields[1].fill = Some(Value::NA)),
        LayoutError::UnusedFill("DP".into())
    );
    assert_eq!(
        rejected(&|layout| layout.fields[1].stored = Stored::Constant(Value::Bool(true))),
        LayoutError::WrongType {
            field: "DP".into(),
            ty: HailType::Int32,
            value: "True".into()
        }
    );
}
