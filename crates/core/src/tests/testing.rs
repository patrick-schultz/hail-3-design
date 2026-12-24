use proptest::prelude::*;

use crate::layout::{Coord, Layout, Level, Rows, Stored, StoredField};
use crate::model::ModelFrame;
use crate::testing::frames::dataset;
use crate::testing::generated;
use crate::testing::stored::{denote, materialize};
use crate::types::HailType;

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
}
