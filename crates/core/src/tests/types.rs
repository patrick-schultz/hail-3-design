use proptest::prelude::*;

use crate::testing::{generated, values};
use crate::types::{HailType, Name, Value, call, from_arrow, to_arrow};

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
    fn a_type_can_be_read_from_what_it_prints(
        (ty, name) in generated(60, |c| {
            let name = *c.pick(&["x", "9", "", "a b", "`", r"\`", "é: int32}"]);
            (values::hail_type(c, 2), Name::from(name))
        })
    ) {
        let ty = HailType::Struct(vec![(name, ty.clone()), ("y".into(), ty)]);
        prop_assert_eq!(ty.to_string().parse(), Ok(ty));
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
fn a_call_is_packed_as_in_hail_2() {
    // The numbers are those of `Call.scala`.
    let calls: [(&[u32], bool, i32); 9] = [
        (&[], false, 0),
        (&[], true, 1),
        (&[3], false, 26),
        (&[0, 0], false, 4),
        (&[0, 1], false, 12),
        (&[1, 1], false, 20),
        (&[0, 1], true, 13),
        (&[1, 0], true, 21),
        (&[2, 5], false, 140),
    ];
    for (alleles, phased, packed) in calls {
        assert_eq!(call::pack(alleles, phased), Some(packed));
        assert_eq!(call::unpack(packed), Some((alleles.to_vec(), phased)));
    }
    assert_eq!(call::pack(&[1, 0], false), Some(12));
    assert_eq!(call::pack(&[0, 1, 1], false), None);
    assert_eq!(call::pack(&[0, 40_000], false), None);
    assert_eq!(call::pack(&[u32::MAX, u32::MAX], true), None);
    // Three alleles, and an allele where there are none.
    assert_eq!((call::unpack(6), call::unpack(8)), (None, None));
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

#[test]
fn what_is_not_a_type_is_an_error() {
    for text in [
        "",
        "int",
        "array<int32",
        "int32 x",
        "struct{x}",
        "struct{x: int32 y: str}",
    ] {
        assert!(text.parse::<HailType>().is_err(), "{text}");
    }
}
