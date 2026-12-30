//! Storing a model frame in a layout, and reading one back.
//!
//! A frame that does not store everything has functions of its own. They write a row for each place, and read
//! rows or lists.

use std::collections::BTreeMap;

use arrow::array::{ArrayRef, RecordBatch, RecordBatchOptions};

use crate::layout::{Coord, Layout, Rows, Stored, schema};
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
/// key, a run or a number that a block was cut from, or rows can be missing.
pub fn materialize(frame: &ModelFrame, layout: &Layout) -> RecordBatch {
    let is_number = |(_, coord): &(Name, Coord)| matches!(coord, Coord::Position | Coord::Kept);
    assert!(layout.top.iter().all(is_number), "each has a number");
    assert_eq!(layout.rows, Rows::Every);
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
    Ok(ModelFrame {
        extents,
        ragged: vec![],
        fields,
    })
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

/// The rows that a layout stores where some are missing: those where a field differs from its fill. If
/// the last coordinate is a run, equal neighbours are one row.
///
/// # Panics
///
/// If the frame does not have the fields of the layout, or one is an index field or is nested or has no
/// fill, or a coordinate is a key.
pub fn materialize_sparse(frame: &ModelFrame, layout: &Layout) -> RecordBatch {
    let top = layout.top.iter();
    let top: Vec<(&Name, usize)> = top.map(|(role, _)| (role, frame.extents[role])).collect();
    let has_runs = matches!(layout.top.last(), Some((_, Coord::Run)));
    let values = |at: &BTreeMap<&Name, usize>| -> Vec<Value> {
        let fields = layout.fields.iter().map(|field| {
            assert!(field.nested.is_empty(), "{} is nested", field.name);
            let ModelField::Values(values) = &frame.fields[&field.name] else {
                panic!("{} is an index field", field.name)
            };
            values[cell(&frame.extents, at)].clone()
        });
        fields.collect()
    };
    let fills: Vec<Value> = layout
        .fields
        .iter()
        .map(|field| field.fill.clone().expect("a fill"))
        .collect();
    // The coordinates, the end of the last one, and the values.
    let mut rows: Vec<(Vec<usize>, usize, Vec<Value>)> = Vec::new();
    for at in places(&top) {
        let values = values(&at);
        if values == fills {
            continue;
        }
        let at: Vec<usize> = top.iter().map(|(role, _)| at[role]).collect();
        let (last, before) = at.split_last().expect("a coordinate");
        if let Some((other, end, same)) = rows.last_mut()
            && has_runs
            && other[..before.len()] == *before
            && *end == *last
            && *same == values
        {
            *end += 1;
            continue;
        }
        let end = last + 1;
        rows.push((at, end, values));
    }
    let mut columns: Vec<ArrayRef> = Vec::new();
    for (i, (_, coord)) in layout.top.iter().enumerate() {
        let number = |place: usize| i64::try_from(place).expect("small");
        // The first locus is 1.
        let locus = |place: usize| Value::Int32(i32::try_from(place + 1).expect("small"));
        match coord {
            Coord::Position | Coord::Kept | Coord::Flat => {
                let numbers = rows.iter().map(|(at, ..)| Value::Int64(number(at[i])));
                columns.push(to_arrow(&HailType::Int64, &numbers.collect::<Vec<_>>()));
            }
            Coord::Run => {
                let from = rows.iter().map(|(at, ..)| locus(at[i]));
                columns.push(to_arrow(&HailType::Int32, &from.collect::<Vec<_>>()));
                let to = rows.iter().map(|(_, end, _)| locus(*end));
                columns.push(to_arrow(&HailType::Int32, &to.collect::<Vec<_>>()));
            }
            Coord::Key(_) => panic!("the model has no {coord:?}"),
        }
    }
    for (i, field) in layout.fields.iter().enumerate() {
        let mut column = rows.iter().map(|(_, _, values)| values[i].clone());
        match &field.stored {
            Stored::Constant(value) => assert!(column.all(|other| other == *value)),
            _ => columns.push(to_arrow(&field.value, &column.collect::<Vec<_>>())),
        }
    }
    let options = RecordBatchOptions::new().with_row_count(Some(rows.len()));
    RecordBatch::try_new_with_options(schema(layout).into(), columns, &options)
        .expect("the columns have the types of the layout")
}

/// The fields that some batches hold in a layout where rows can be missing, or places in a list. They do not
/// say how many coordinates there are. A coordinate that has no extent is a block that the others are in, which the fields
/// do not vary along.
///
/// # Errors
///
/// If the rows are not in the order of their coordinates, or two of them cover one cell, or the lists on a row
/// have different lengths or none. A coordinate that has lists has one row.
///
/// # Panics
///
/// If a field has dense lists or no fill, or a coordinate is a key, or is not among those there are.
pub fn denote_sparse(
    batches: &[RecordBatch],
    layout: &Layout,
    extents: &BTreeMap<Name, usize>,
) -> Result<ModelFrame, String> {
    let rows = sparse_rows(batches, layout)?;
    let layout = &layout.unnested();
    let count = layout.coordinates().len();
    let mut sorted = rows.clone();
    sorted.sort_by(|a, b| key_order(&a[..count], &b[..count]));
    if sorted != rows {
        return Err(format!("the rows are not in order: {rows:?}"));
    }

    let cells: usize = extents.values().product();
    let mut covered = vec![false; cells];
    let mut fields: Vec<Vec<Value>> = layout
        .fields
        .iter()
        .map(|field| vec![field.fill.clone().expect("a fill"); cells])
        .collect();
    let place = |value: &Value| match value {
        Value::Int64(number) => usize::try_from(*number).expect("a coordinate"),
        Value::Int32(locus) => usize::try_from(*locus - 1).expect("a locus"),
        other => panic!("{other} is not a coordinate"),
    };
    for row in &rows {
        let mut values = row.iter();
        let mut at = vec![BTreeMap::new()];
        for (role, coord) in &layout.top {
            let first = place(values.next().expect("a coordinate"));
            if !extents.contains_key(role) {
                continue;
            }
            let places = match coord {
                Coord::Run => first..place(values.next().expect("the end of a run")),
                Coord::Position | Coord::Kept | Coord::Flat => first..first + 1,
                Coord::Key(_) => panic!("{role} is not numbered in the model"),
            };
            let with = |at: &BTreeMap<_, _>| {
                let at = at.clone();
                let places = places.clone();
                places.map(move |place| {
                    assert!(place < extents[role], "{role} has no place {place}");
                    let mut at = at.clone();
                    at.insert(role, place);
                    at
                })
            };
            at = at.iter().flat_map(with).collect();
        }
        let row: Vec<Value> = layout
            .fields
            .iter()
            .map(|field| match &field.stored {
                Stored::Constant(value) => value.clone(),
                _ => values.next().expect("a value").clone(),
            })
            .collect();
        for at in at {
            let cell = cell(extents, &at);
            if std::mem::replace(&mut covered[cell], true) {
                return Err(format!("two rows cover {at:?}"));
            }
            for (field, value) in fields.iter_mut().zip(&row) {
                field[cell] = value.clone();
            }
        }
    }
    let names = layout.fields.iter().map(|field| field.name.clone());
    let fields = fields.into_iter().map(ModelField::Values);
    Ok(ModelFrame {
        ragged: vec![],
        extents: extents.clone(),
        fields: names.zip(fields).collect(),
    })
}

/// The rows of some batches, with one for each place in the lists that they have.
fn sparse_rows(batches: &[RecordBatch], layout: &Layout) -> Result<Vec<Vec<Value>>, String> {
    let coordinates = layout.coordinates().into_iter();
    let has_lists = !layout.sparse().is_empty();
    let count = coordinates.len();
    let places = layout.places().into_iter();
    let stored = layout.fields.iter();
    let stored = stored.filter(|field| field.stored == Stored::Column);
    let stored = stored.map(|field| (field.name.clone(), field.value.clone()));
    let listed = places.chain(stored).map(|(name, ty)| match has_lists {
        true => (name, HailType::array(ty)),
        false => (name, ty),
    });
    let columns: Vec<(Name, HailType)> = coordinates.chain(listed).collect();
    let mut rows: Vec<Vec<Value>> = Vec::new();
    for batch in batches {
        let columns = columns.iter().zip(batch.columns());
        let columns: Vec<_> = columns
            .map(|((_, ty), column)| from_arrow(ty, column.as_ref()))
            .collect();
        let row = |i: usize| columns.iter().map(|column| column[i].clone()).collect();
        rows.extend((0..batch.num_rows()).map(row));
    }
    if !has_lists {
        return Ok(rows);
    }
    if let Some(two) = rows
        .windows(2)
        .find(|two| two[0][..count] == two[1][..count])
    {
        return Err(format!(
            "two rows have the coordinates {:?}",
            &two[0][..count]
        ));
    }
    let mut opened = Vec::new();
    for row in &rows {
        let lists = row[count..].iter().map(|list| match list {
            Value::Array(list) => Ok(list),
            other => Err(format!("{other} is not a list")),
        });
        let lists = lists.collect::<Result<Vec<&Vec<Value>>, String>>()?;
        let length = lists[0].len();
        if length == 0 || lists.iter().any(|list| list.len() != length) {
            return Err(format!("the lists of a row are {lists:?}"));
        }
        opened.extend((0..length).map(|i| {
            let elements = lists.iter().map(|list| list[i].clone());
            row[..count].iter().cloned().chain(elements).collect()
        }));
    }
    Ok(opened)
}
