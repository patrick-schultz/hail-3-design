//! Storing a model frame in a layout, and reading one back.

use std::collections::BTreeMap;

use arrow::array::{ArrayRef, RecordBatch, RecordBatchOptions};

use crate::layout::{Coord, Layout, Stored, schema};
use crate::model::{ModelField, ModelFrame};
use crate::types::{HailType, Name, Value, from_arrow, key_order, to_arrow};

/// The place of a cell in a field, from the coordinate of each role.
fn cell(extents: &BTreeMap<Name, usize>, at: &BTreeMap<&Name, usize>) -> usize {
    let each = extents.iter();
    each.fold(0, |cell, (role, extent)| cell * extent + at[role])
}

/// Every combination of coordinates, the last role fastest.
fn places<'a>(roles: &[(&'a Name, usize)]) -> Vec<BTreeMap<&'a Name, usize>> {
    let mut places = vec![BTreeMap::new()];
    for (role, extent) in roles {
        places = places
            .iter()
            .flat_map(|place| {
                (0..*extent).map(|coordinate| {
                    let mut place = place.clone();
                    place.insert(*role, coordinate);
                    place
                })
            })
            .collect();
    }
    places
}

/// The relation that holds these fields in this layout, in the order of its top-level coordinates.
///
/// # Panics
///
/// If the frame does not have the fields of the layout, or one is an index field, or a coordinate is a
/// key.
pub fn materialize(frame: &ModelFrame, layout: &Layout) -> RecordBatch {
    let is_key = |(_, coord): &(Name, Coord)| matches!(coord, Coord::Key(_));
    assert!(!layout.top.iter().any(is_key), "no stored frame has a key");
    let top: Vec<(&Name, usize)> = layout
        .top
        .iter()
        .map(|(role, _)| (role, frame.extents[role]))
        .collect();
    let rows = places(&top);
    let mut columns: Vec<ArrayRef> = top
        .iter()
        .map(|(role, _)| {
            let number = |row: &BTreeMap<_, _>| i64::try_from(row[role]).expect("small");
            let numbers: Vec<Value> = rows.iter().map(|row| Value::Int64(number(row))).collect();
            to_arrow(&HailType::Int64, &numbers)
        })
        .collect();
    for field in layout
        .fields
        .iter()
        .filter(|field| field.stored == Stored::Column)
    {
        let ModelField::Values(values) = &frame.fields[&field.name] else {
            panic!("{} is an index field", field.name)
        };
        let nested: Vec<(&Name, usize)> = field
            .nested
            .iter()
            .map(|(role, _)| (role, frame.extents[role]))
            .collect();
        let column: Vec<Value> = rows
            .iter()
            .map(|row| {
                let at = |place: BTreeMap<&Name, usize>| {
                    let at = row
                        .iter()
                        .map(|(role, i)| (*role, *i))
                        .chain(place)
                        .collect();
                    values[cell(&frame.extents, &at)].clone()
                };
                let elements = places(&nested).into_iter().map(at).collect();
                nest(elements, &nested)
            })
            .collect();
        let nested = field.nested.iter();
        let ty = nested.fold(field.value.clone(), |ty, _| HailType::array(ty));
        columns.push(to_arrow(&ty, &column));
    }
    let options = RecordBatchOptions::new().with_row_count(Some(rows.len()));
    RecordBatch::try_new_with_options(schema(layout).into(), columns, &options)
        .expect("the columns have the types of the layout")
}

/// Cut a list of elements into the lists of each nested role.
fn nest(mut elements: Vec<Value>, nested: &[(&Name, usize)]) -> Value {
    let Some(((_, extent), rest)) = nested.split_first() else {
        return elements.remove(0);
    };
    let size: usize = rest.iter().map(|(_, extent)| extent).product();
    Value::Array(
        (0..*extent)
            .map(|i| nest(elements[i * size..(i + 1) * size].to_vec(), rest))
            .collect(),
    )
}

/// The fields that some batches hold in this layout. An extent is the number of coordinates seen, so
/// it is 0 for a nested role if there is no row.
///
/// # Errors
///
/// If the rows are not in the order of their coordinates, or one is missing or there twice, or two
/// lists over one role have different lengths.
pub fn denote(batches: &[RecordBatch], layout: &Layout) -> Result<ModelFrame, String> {
    let column = |ty: &HailType, i: usize| -> Vec<Value> {
        let batches = batches.iter();
        batches
            .flat_map(|batch| from_arrow(ty, batch.column(i).as_ref()))
            .collect()
    };
    let count: usize = batches.iter().map(RecordBatch::num_rows).sum();
    let mut extents: BTreeMap<Name, usize> = BTreeMap::new();
    let mut rows = vec![BTreeMap::new(); count];
    let mut read = 0;
    for (role, coord) in &layout.top {
        let mut coordinates: Vec<Vec<Value>> = vec![vec![]; count];
        for (_, ty) in coord.columns(role) {
            for (coordinate, value) in coordinates.iter_mut().zip(column(&ty, read)) {
                coordinate.push(value);
            }
            read += 1;
        }
        let mut distinct = coordinates.clone();
        distinct.sort_by(|a, b| key_order(a, b));
        distinct.dedup();
        extents.insert(role.clone(), distinct.len());
        for (row, coordinate) in rows.iter_mut().zip(coordinates) {
            let place = distinct.binary_search_by(|other| key_order(other, &coordinate));
            row.insert(role, place.expect("it is one of them"));
        }
    }
    let top: Vec<(&Name, usize)> = layout.top.iter().map(|(r, _)| (r, extents[r])).collect();
    if rows != places(&top) {
        return Err(format!(
            "the rows are {rows:?}, for the extents {extents:?}"
        ));
    }

    let mut fields = BTreeMap::new();
    let stored = layout
        .fields
        .iter()
        .filter(|field| field.stored == Stored::Column);
    for (i, field) in stored.enumerate() {
        let ty = field
            .nested
            .iter()
            .fold(field.value.clone(), |ty, _| HailType::array(ty));
        let mut elements = Vec::new();
        for (value, row) in column(&ty, read + i).into_iter().zip(&rows) {
            let roles: Vec<&Name> = field.nested.iter().map(|(role, _)| role).collect();
            unnest(value, &roles, row.clone(), &mut extents, &mut elements)
                .map_err(|problem| format!("{}: {problem}", field.name))?;
        }
        fields.insert(field.name.clone(), elements);
    }
    let nested = layout.fields.iter().flat_map(|field| &field.nested);
    for (role, _) in nested {
        extents.entry(role.clone()).or_insert(0);
    }
    let cells = extents.values().product();
    let fields = fields
        .into_iter()
        .map(|(name, elements)| {
            let mut values = vec![Value::NA; cells];
            if elements.len() != cells {
                return Err(format!(
                    "{name} has {} values, and not {cells}",
                    elements.len()
                ));
            }
            for (at, value) in elements {
                values[cell(&extents, &at)] = value;
            }
            Ok((name, ModelField::Values(values)))
        })
        .collect::<Result<_, _>>()?;
    Ok(ModelFrame { extents, fields })
}

fn unnest<'a>(
    value: Value,
    nested: &[&'a Name],
    at: BTreeMap<&'a Name, usize>,
    extents: &mut BTreeMap<Name, usize>,
    elements: &mut Vec<(BTreeMap<&'a Name, usize>, Value)>,
) -> Result<(), String> {
    let Some((role, rest)) = nested.split_first() else {
        elements.push((at, value));
        return Ok(());
    };
    let Value::Array(values) = value else {
        return Err(format!("there is no list over {role}"));
    };
    let extent = *extents.entry((*role).clone()).or_insert(values.len());
    if values.len() != extent {
        return Err(format!(
            "lists of {extent} and {} over {role}",
            values.len()
        ));
    }
    for (i, value) in values.into_iter().enumerate() {
        let mut at = at.clone();
        at.insert(role, i);
        unnest(value, rest, at, extents, elements)?;
    }
    Ok(())
}
