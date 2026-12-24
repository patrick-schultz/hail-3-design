use proptest::prelude::*;

use crate::testing::{generated, values};
use crate::types::{HailType, Name, Value, from_arrow, to_arrow};

proptest! {
    #[test]
    fn values_survive_a_round_trip_through_arrow(
        (ty, column) in generated(60, |c| {
            let ty = values::hail_type(c, 2);
            let column: Vec<Value> = (0..c.below(6)).map(|_| values::value(c, &ty)).collect();
            (ty, column)
        })
    ) {
        let array = to_arrow(&ty, &column);
        prop_assert_eq!(array.data_type(), &ty.arrow());
        prop_assert_eq!(from_arrow(&ty, array.as_ref()), column);
    }

    #[test]
    fn a_generated_value_has_its_type(
        (ty, value) in generated(40, |c| {
            let ty = values::hail_type(c, 2);
            let value = values::value(c, &ty);
            (ty, value)
        })
    ) {
        prop_assert!(value.has_type(&ty));
    }
}

#[test]
fn a_missing_struct_is_not_a_struct_of_missing_fields() {
    let ty = HailType::Struct(vec![(Name::from("x"), HailType::Int32)]);
    let column = [Value::NA, Value::Struct(vec![Value::NA])];
    assert_eq!(
        from_arrow(&ty, to_arrow(&ty, &column).as_ref()),
        column.to_vec()
    );
}

#[test]
#[should_panic(expected = "is not a value of type int32")]
fn storing_a_value_of_another_type_panics() {
    to_arrow(&HailType::Int32, &[Value::Bool(true)]);
}
