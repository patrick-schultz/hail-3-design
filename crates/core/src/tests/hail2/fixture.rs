//! A variant dataset that Hail 2 was given too, with what it returned, as a script in `fixtures` wrote it.

use std::collections::BTreeMap;

use serde_json::Value as Json;

use crate::frames::{Dimension, DimensionKind, Domain, Frame, Key, SourceId};
use crate::hail2::{COVERED, PRESENT};
use crate::model::{ModelField, ModelFrame};
use crate::types::{HailType, Name, Value};

type Fields = Vec<(&'static str, HailType)>;

pub struct Fixture {
    pub json: Json,
    row_key: Vec<Name>,
    rows: Fields,
    calls: Fields,
}

impl Fixture {
    /// The fields are those of the rows and of the calls. Every dataset has the same fields of blocks.
    pub fn new(
        json: &str,
        row_key: &[&str],
        rows: &[(&'static str, HailType)],
        calls: &[(&'static str, HailType)],
    ) -> Fixture {
        Fixture {
            json: serde_json::from_str(json).unwrap(),
            row_key: row_key.iter().map(|name| Name::from(*name)).collect(),
            rows: rows.to_vec(),
            calls: calls.to_vec(),
        }
    }

    pub fn list(&self, name: &str) -> &[Json] {
        self.json[name].as_array().unwrap()
    }

    pub fn number(json: &Json) -> usize {
        usize::try_from(json.as_u64().unwrap()).unwrap()
    }

    pub fn value(ty: &HailType, json: &Json) -> Value {
        let number = || i32::try_from(json.as_i64().unwrap()).unwrap();
        match ty {
            _ if json.is_null() => Value::NA,
            HailType::Call => Value::Call(number()),
            HailType::Int32 => Value::Int32(number()),
            HailType::Int64 => Value::Int64(json.as_i64().unwrap()),
            HailType::Float64 => Value::Float64(json.as_f64().unwrap()),
            HailType::Str => Value::Str(json.as_str().unwrap().into()),
            HailType::Array(element) => {
                let values = json.as_array().unwrap().iter();
                Value::Array(values.map(|value| Fixture::value(element, value)).collect())
            }
            other => unreachable!("no {other} in a fixture"),
        }
    }

    fn of_blocks() -> Fields {
        ["DP", "GQ", "MIN_DP"]
            .map(|name| (name, HailType::Int32))
            .to_vec()
    }

    fn of_intervals() -> Fields {
        ["start", "end"]
            .map(|name| (name, HailType::Int32))
            .to_vec()
    }

    fn columns(fields: &Fields, items: &[Json]) -> BTreeMap<Name, ModelField> {
        let column = |(name, ty): &(&str, HailType)| {
            let values = items.iter().map(|item| Fixture::value(ty, &item[name]));
            (Name::from(*name), ModelField::Values(values.collect()))
        };
        fields.iter().map(column).collect()
    }

    /// Fields that are `NA`, and a flag that is false, but at the cells of some items.
    fn sparse<'a>(
        cells: usize,
        fields: &Fields,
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

    /// What is stored, by the names `R`, `C`, `V` and `B`, and `X` if there are intervals.
    pub fn data(&self) -> BTreeMap<Name, ModelFrame> {
        let [length, cols] = ["length", "n_cols"].map(|name| Fixture::number(&self.json[name]));
        let rows = self.list("rows");
        let samples = (0..cols)
            .map(|c| Value::Str(format!("s{c:02}").into()))
            .collect();
        let place = |item: &Json, name: &str| Fixture::number(&item[name]);
        // The roles of a model frame are in the order of their names.
        let calls = self.list("calls").iter();
        let calls = calls.map(|x| (place(x, "col") * rows.len() + place(x, "row"), x));
        let calls = Fixture::sparse(rows.len() * cols, &self.calls, PRESENT, calls);
        let blocks = self.list("blocks").iter().flat_map(|x| {
            let first = place(x, "col") * length + place(x, "start") - 1;
            (first..first + place(x, "length")).map(move |cell| (cell, x))
        });
        let blocks = Fixture::sparse(length * cols, &Fixture::of_blocks(), COVERED, blocks);
        let frame = |name: &str, extents: &[(&str, usize)], fields| {
            let extents = extents.iter();
            let extents = extents.map(|(role, extent)| (Name::from(*role), *extent));
            let extents = extents.collect();
            (
                Name::from(name),
                ModelFrame {
                    extents,
                    ragged: vec![],
                    fields,
                },
            )
        };
        let columns = [("s".into(), ModelField::Values(samples))].into();
        let mut data = BTreeMap::from([
            frame(
                "R",
                &[("row", rows.len())],
                Fixture::columns(&self.rows, rows),
            ),
            frame("C", &[("col", cols)], columns),
            frame("V", &[("row", rows.len()), ("col", cols)], calls),
            frame("B", &[("genome", length), ("col", cols)], blocks),
        ]);
        if let Some(intervals) = self.json.get("intervals").and_then(Json::as_array) {
            let fields = Fixture::columns(&Fixture::of_intervals(), intervals);
            data.extend([frame("X", &[("exon", intervals.len())], fields)]);
        }
        data
    }

    /// The frames that read it, by the same names.
    pub fn frames(&self) -> BTreeMap<Name, Frame> {
        let source = SourceId {
            path: "vds".into(),
            version: "1".into(),
        };
        let discrete = |name, key: Vec<Name>| {
            let kind = DimensionKind::Discrete {
                key: Key::Fields(key),
                ties: false,
            };
            (Name::from(name), Dimension::read(&source, name, kind))
        };
        let domain = Domain {
            contig: "chr1".into(),
            length: i32::try_from(Fixture::number(&self.json["length"])).unwrap(),
        };
        let row = discrete("row", self.row_key.clone());
        let col = discrete("col", vec!["s".into()]);
        let exon = discrete("exon", vec!["start".into(), "end".into()]);
        let genome = ("genome".into(), Dimension::continuous("genome", domain));
        let read = |name: &str, roles: &[&(Name, Dimension)], fields: Fields| {
            let roles = roles.iter().map(|role| (*role).clone()).collect();
            let fields = fields.into_iter().map(|(name, ty)| (name.into(), ty));
            let frame = Frame::read(&source, name, roles, fields.collect()).unwrap();
            (Name::from(name), frame)
        };
        let with = |mut fields: Fields, flag| {
            fields.push((flag, HailType::Bool));
            fields
        };
        let mut frames = BTreeMap::from([
            read("R", &[&row], self.rows.clone()),
            read("C", &[&col], vec![("s", HailType::Str)]),
            read("V", &[&row, &col], with(self.calls.clone(), PRESENT)),
            read("B", &[&genome, &col], with(Fixture::of_blocks(), COVERED)),
        ]);
        if self.json.get("intervals").is_some() {
            frames.extend([read("X", &[&exon], Fixture::of_intervals())]);
        }
        frames
    }
}
