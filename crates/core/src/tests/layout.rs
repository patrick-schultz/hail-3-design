use arrow::datatypes::{DataType, Field, Schema};

use crate::layout::{
    Coord, Layout, LayoutError, Level, Rows, Stored, StoredField, schema, validate,
};
use crate::types::{HailType, Value};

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
        Field::new("r", DataType::UInt32, false),
        Field::new("cb", DataType::UInt32, false),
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
