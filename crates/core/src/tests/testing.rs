use proptest::prelude::*;

use crate::hail2::{COVERED, PRESENT};
use crate::layout::{Coord, Layout, Level, Rows, Stored, StoredField};
use crate::model::ModelFrame;
use crate::testing::frames::dataset;
use crate::testing::generated;
use crate::testing::stored::{denote, denote_sparse, materialize, materialize_sparse};
use crate::types::{HailType, Value};

fn entries(top: &[&str], nested: &[&str]) -> Layout {
    let field = |name: &str, value| StoredField {
        name: name.into(),
        value,
        nested: nested
            .iter()
            .map(|&role| (role.into(), Level::Dense))
            .collect(),
        fill: None,
        stored: Stored::Column,
    };
    Layout {
        top: top
            .iter()
            .map(|&role| (role.into(), Coord::Position))
            .collect(),
        rows: Rows::Every,
        fields: vec![field("GT", HailType::Call), field("y", HailType::Float64)],
    }
}

proptest! {
    #[test]
    fn a_frame_survives_a_round_trip_through_every_layout(dataset in generated(250, dataset)) {
        let source = crate::frames::SourceId { path: "mt".into(), version: "1".into() };
        let frame: ModelFrame = dataset.read(&source, &"E".into());
        let empty = frame.extents.values().any(|&extent| extent == 0);
        for (top, nested) in [
            (&["row", "col"][..], &[][..]),
            (&["col", "row"], &[]),
            (&["row"], &["col"]),
            (&["col"], &["row"]),
            (&[], &["row", "col"]),
            (&[], &["col", "row"]),
        ] {
            let layout = entries(top, nested);
            let batch = materialize(&frame, &layout);
            // In two parts, as a plan gives several batches.
            let half = batch.num_rows() / 2;
            let parts = [batch.slice(0, half), batch.slice(half, batch.num_rows() - half)];
            let read = denote(&parts, &layout).unwrap();
            for field in ["GT", "y"] {
                prop_assert_eq!(&read.fields[field], &frame.fields[field]);
            }
            prop_assert!(empty || read.extents == frame.extents);
        }
    }

    #[test]
    fn a_sparse_frame_survives_a_round_trip(dataset in generated(600, |c| {
        let dataset = dataset(c);
        dataset.with_variants(c).0
    })) {
        let source = crate::frames::SourceId { path: "vds".into(), version: "1".into() };
        for (name, flag, last, coord) in [
            ("V", PRESENT, "row", Coord::Position),
            ("B", COVERED, "genome", Coord::Run),
        ] {
            let frame = dataset.read(&source, &name.into());
            let field = |name: &crate::types::Name| {
                let ty = match (&**name, name.as_ref() == flag) {
                    (_, true) => HailType::Bool,
                    ("GT", _) => HailType::Call,
                    ("y", _) => HailType::Float64,
                    _ => HailType::Int32,
                };
                let (fill, stored) = match ty {
                    HailType::Bool => (Value::Bool(false), Stored::Constant(Value::Bool(true))),
                    _ => (Value::NA, Stored::Column),
                };
                StoredField { name: name.clone(), value: ty, nested: vec![], fill: Some(fill), stored }
            };
            let layout = Layout {
                top: vec![("col".into(), Coord::Position), (last.into(), coord)],
                rows: Rows::Some,
                fields: frame.fields.keys().map(field).collect(),
            };
            let batch = materialize_sparse(&frame, &layout);
            let half = batch.num_rows() / 2;
            let parts = [batch.slice(0, half), batch.slice(half, batch.num_rows() - half)];
            prop_assert_eq!(denote_sparse(&parts, &layout, &frame.extents), Ok(frame));
            if batch.num_rows() > 0 {
                let twice = [batch.slice(0, 1), batch];
                prop_assert!(denote_sparse(&twice, &layout, &dataset.read(&source, &name.into()).extents).is_err());
            }
        }
    }
}
