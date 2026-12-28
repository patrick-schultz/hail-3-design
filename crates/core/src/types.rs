//! Hail's types, the Arrow type each is stored as, and an owned scalar [`Value`].
//!
//! The Arrow type alone does not determine the Hail type: a call and an int32 are both Arrow
//! `Int32`. So every caller carries the Hail type.
//!
//! Not built yet: locus, interval, set, dict, tuple, ndarray, and reference genomes.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, AsArray, BooleanArray, Float32Array, Float64Array, Int32Array, Int64Array,
    ListArray, StringArray, StructArray,
};
use arrow::buffer::{NullBuffer, OffsetBuffer};
use arrow::datatypes::{
    DataType, Field, FieldRef, Fields, Float32Type, Float64Type, Int32Type, Int64Type,
};

/// The name of a field, a role, an index variable or a function.
pub type Name = Arc<str>;

/// This name, or if it is taken, this name with the first number after it that makes one that is not. A
/// pass names what it adds this way.
pub(crate) fn unused_name(taken: &[&Name], name: &str) -> Name {
    let is_taken = |name: &str| taken.iter().any(|other| ***other == *name);
    let mut unused = name.to_string();
    let mut i = 1;
    while is_taken(&unused) {
        i += 1;
        unused = format!("{name}_{i}");
    }
    unused.into()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum HailType {
    Bool,
    Int32,
    Int64,
    Float32,
    Float64,
    Str,
    /// Hail 2's packed call: phasing in bit 0, ploidy in bits 1 and 2, the allele pair above.
    Call,
    Array(Box<HailType>),
    Struct(Vec<(Name, HailType)>),
}

impl HailType {
    pub fn array(element: HailType) -> HailType {
        HailType::Array(Box::new(element))
    }

    pub fn is_numeric(&self) -> bool {
        self.is_integer() || self.is_float()
    }

    /// Whether a dimension can be sorted by values of this type.
    pub fn is_sortable(&self) -> bool {
        self.is_integer() || matches!(self, HailType::Bool | HailType::Str)
    }

    pub fn is_integer(&self) -> bool {
        matches!(self, HailType::Int32 | HailType::Int64)
    }

    pub fn is_float(&self) -> bool {
        matches!(self, HailType::Float32 | HailType::Float64)
    }

    /// The Arrow type a value is stored as.
    pub fn arrow(&self) -> DataType {
        match self {
            HailType::Bool => DataType::Boolean,
            HailType::Int32 | HailType::Call => DataType::Int32,
            HailType::Int64 => DataType::Int64,
            HailType::Float32 => DataType::Float32,
            HailType::Float64 => DataType::Float64,
            HailType::Str => DataType::Utf8,
            HailType::Array(element) => DataType::List(list_field(element)),
            HailType::Struct(fields) => DataType::Struct(struct_fields(fields)),
        }
    }
}

/// The Arrow field of a list's elements. Every nested field is nullable, because any value may be
/// `NA`.
pub fn list_field(element: &HailType) -> FieldRef {
    Arc::new(Field::new_list_field(element.arrow(), true))
}

fn struct_fields(fields: &[(Name, HailType)]) -> Fields {
    fields
        .iter()
        .map(|(name, ty)| Field::new(name.as_ref(), ty.arrow(), true))
        .collect()
}

impl fmt::Display for HailType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HailType::Bool => f.write_str("bool"),
            HailType::Int32 => f.write_str("int32"),
            HailType::Int64 => f.write_str("int64"),
            HailType::Float32 => f.write_str("float32"),
            HailType::Float64 => f.write_str("float64"),
            HailType::Str => f.write_str("str"),
            HailType::Call => f.write_str("call"),
            HailType::Array(element) => write!(f, "array<{element}>"),
            HailType::Struct(fields) => {
                f.write_str("struct{")?;
                for (i, (name, ty)) in fields.iter().enumerate() {
                    let comma = if i == 0 { "" } else { ", " };
                    f.write_str(comma)?;
                    write_name(f, name)?;
                    write!(f, ": {ty}")?;
                }
                f.write_str("}")
            }
        }
    }
}

/// A name that is not an identifier is written in backticks.
fn write_name(f: &mut fmt::Formatter<'_>, name: &str) -> fmt::Result {
    let is_identifier = !name.is_empty() && name.chars().all(in_identifier);
    if is_identifier {
        return f.write_str(name);
    }
    write!(f, "`{}`", name.replace('\\', r"\\").replace('`', r"\`"))
}

fn in_identifier(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0} is not a type")]
pub struct NotAType(String);

/// Reads what [`Display`](fmt::Display) writes.
impl FromStr for HailType {
    type Err = NotAType;

    fn from_str(text: &str) -> Result<HailType, NotAType> {
        let mut rest = text;
        match read_type(&mut rest) {
            Some(ty) if rest.trim().is_empty() => Ok(ty),
            _ => Err(NotAType(text.to_string())),
        }
    }
}

fn read_type(rest: &mut &str) -> Option<HailType> {
    let word = read_name(rest)?;
    Some(match word.as_str() {
        "bool" => HailType::Bool,
        "int32" => HailType::Int32,
        "int64" => HailType::Int64,
        "float32" => HailType::Float32,
        "float64" => HailType::Float64,
        "str" => HailType::Str,
        "call" => HailType::Call,
        "array" => {
            read_symbol(rest, '<')?;
            let element = read_type(rest)?;
            read_symbol(rest, '>')?;
            HailType::array(element)
        }
        "struct" => {
            read_symbol(rest, '{')?;
            let mut fields: Vec<(Name, HailType)> = Vec::new();
            while read_symbol(rest, '}').is_none() {
                if !fields.is_empty() {
                    read_symbol(rest, ',')?;
                }
                let name = read_name(rest)?;
                read_symbol(rest, ':')?;
                fields.push((name.into(), read_type(rest)?));
            }
            HailType::Struct(fields)
        }
        _ => return None,
    })
}

fn read_symbol(rest: &mut &str, symbol: char) -> Option<()> {
    *rest = rest.trim_start().strip_prefix(symbol)?;
    Some(())
}

/// An identifier, or anything in backticks.
fn read_name(rest: &mut &str) -> Option<String> {
    if read_symbol(rest, '`').is_none() {
        let text = rest.trim_start();
        let end = text.find(|c| !in_identifier(c)).unwrap_or(text.len());
        let name;
        (name, *rest) = text.split_at(end);
        return (!name.is_empty()).then(|| name.to_string());
    }
    let mut name = String::new();
    let mut chars = rest.chars();
    loop {
        match chars.next()? {
            '`' => break,
            '\\' => name.push(chars.next()?),
            c => name.push(c),
        }
    }
    *rest = chars.as_str();
    Some(name)
}

/// One value of a [`HailType`], which the caller carries.
///
/// Equality is identity and not Hail's `==`: `NA` equals `NA`, a NaN equals itself, and `0.0` does
/// not equal `-0.0`.
#[derive(Clone, Debug)]
pub enum Value {
    NA,
    Bool(bool),
    Int32(i32),
    Int64(i64),
    Float32(f32),
    Float64(f64),
    Str(Arc<str>),
    Call(i32),
    Array(Vec<Value>),
    Struct(Vec<Value>),
}

impl Value {
    pub fn is_na(&self) -> bool {
        matches!(self, Value::NA)
    }

    /// The order of two values of one sortable type. `NA` is last, and strings compare by their
    /// bytes, as in Hail 2.
    ///
    /// # Panics
    ///
    /// If the type [is not sortable](HailType::is_sortable).
    pub fn sort_order(&self, other: &Value) -> Ordering {
        match (self, other) {
            (Value::NA, _) | (_, Value::NA) => self.is_na().cmp(&other.is_na()),
            (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
            (Value::Int32(a), Value::Int32(b)) => a.cmp(b),
            (Value::Int64(a), Value::Int64(b)) => a.cmp(b),
            (Value::Str(a), Value::Str(b)) => a.cmp(b),
            _ => panic!("{self:?} and {other:?} are not of one sortable type"),
        }
    }

    /// Whether this is a value of `ty`. `NA` is a value of every type.
    pub fn has_type(&self, ty: &HailType) -> bool {
        match (self, ty) {
            (Value::NA, _)
            | (Value::Bool(_), HailType::Bool)
            | (Value::Int32(_), HailType::Int32)
            | (Value::Int64(_), HailType::Int64)
            | (Value::Float32(_), HailType::Float32)
            | (Value::Float64(_), HailType::Float64)
            | (Value::Str(_), HailType::Str)
            | (Value::Call(_), HailType::Call) => true,
            (Value::Array(items), HailType::Array(element)) => {
                items.iter().all(|item| item.has_type(element))
            }
            (Value::Struct(values), HailType::Struct(fields)) => {
                values.len() == fields.len()
                    && values.iter().zip(fields).all(|(v, (_, ty))| v.has_type(ty))
            }
            _ => false,
        }
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::NA, Value::NA) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Int32(a), Value::Int32(b)) | (Value::Call(a), Value::Call(b)) => a == b,
            (Value::Int64(a), Value::Int64(b)) => a == b,
            (Value::Float32(a), Value::Float32(b)) => {
                a.total_cmp(b) == Ordering::Equal || (a.is_nan() && b.is_nan())
            }
            (Value::Float64(a), Value::Float64(b)) => {
                a.total_cmp(b) == Ordering::Equal || (a.is_nan() && b.is_nan())
            }
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::Array(a), Value::Array(b)) | (Value::Struct(a), Value::Struct(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for Value {}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let list = |f: &mut fmt::Formatter<'_>, open, items: &[Value], close| {
            f.write_str(open)?;
            for (i, item) in items.iter().enumerate() {
                let comma = if i == 0 { "" } else { ", " };
                write!(f, "{comma}{item}")?;
            }
            f.write_str(close)
        };
        match self {
            Value::NA => f.write_str("NA"),
            Value::Bool(true) => f.write_str("True"),
            Value::Bool(false) => f.write_str("False"),
            Value::Int32(x) => write!(f, "{x}"),
            Value::Int64(x) => write!(f, "{x}"),
            Value::Float32(x) => write!(f, "{x:?}"),
            Value::Float64(x) => write!(f, "{x:?}"),
            Value::Str(x) => write!(f, "{x:?}"),
            Value::Call(x) => write!(f, "call({x})"),
            Value::Array(items) => list(f, "[", items, "]"),
            Value::Struct(items) => list(f, "(", items, ")"),
        }
    }
}

/// The order of two keys, or of the first fields of two, by [`Value::sort_order`].
///
/// # Panics
///
/// If they are not of the same sortable types.
pub fn key_order(a: &[Value], b: &[Value]) -> Ordering {
    let fields = a.iter().zip(b).map(|(a, b)| a.sort_order(b));
    fields.fold(Ordering::Equal, Ordering::then)
}

/// Store values of `ty` in an Arrow array.
///
/// # Panics
///
/// If a value is not of type `ty`.
pub fn to_arrow(ty: &HailType, values: &[Value]) -> ArrayRef {
    macro_rules! primitive {
        ($array:ty, $variant:ident) => {
            Arc::new(
                values
                    .iter()
                    .map(|value| match value {
                        Value::NA => None,
                        Value::$variant(x) => Some(*x),
                        other => mismatch(ty, other),
                    })
                    .collect::<$array>(),
            )
        };
    }
    match ty {
        HailType::Bool => primitive!(BooleanArray, Bool),
        HailType::Int32 => primitive!(Int32Array, Int32),
        HailType::Call => primitive!(Int32Array, Call),
        HailType::Int64 => primitive!(Int64Array, Int64),
        HailType::Float32 => primitive!(Float32Array, Float32),
        HailType::Float64 => primitive!(Float64Array, Float64),
        HailType::Str => Arc::new(
            values
                .iter()
                .map(|value| match value {
                    Value::NA => None,
                    Value::Str(x) => Some(x.as_ref()),
                    other => mismatch(ty, other),
                })
                .collect::<StringArray>(),
        ),
        HailType::Array(element) => {
            let mut items = Vec::new();
            let lengths: Vec<usize> = values
                .iter()
                .map(|value| match value {
                    Value::NA => 0,
                    Value::Array(xs) => {
                        items.extend_from_slice(xs);
                        xs.len()
                    }
                    other => mismatch(ty, other),
                })
                .collect();
            Arc::new(ListArray::new(
                list_field(element),
                OffsetBuffer::from_lengths(lengths),
                to_arrow(element, &items),
                nulls(values),
            ))
        }
        HailType::Struct(fields) => {
            let columns: Vec<ArrayRef> = fields
                .iter()
                .enumerate()
                .map(|(i, (_, field_ty))| {
                    let column: Vec<Value> = values
                        .iter()
                        .map(|value| match value {
                            Value::NA => Value::NA,
                            Value::Struct(xs) if xs.len() == fields.len() => xs[i].clone(),
                            other => mismatch(ty, other),
                        })
                        .collect();
                    to_arrow(field_ty, &column)
                })
                .collect();
            if fields.is_empty() {
                Arc::new(StructArray::new_empty_fields(values.len(), nulls(values)))
            } else {
                Arc::new(StructArray::new(
                    struct_fields(fields),
                    columns,
                    nulls(values),
                ))
            }
        }
    }
}

fn nulls(values: &[Value]) -> Option<NullBuffer> {
    values
        .iter()
        .any(Value::is_na)
        .then(|| values.iter().map(|value| !value.is_na()).collect())
}

fn mismatch(ty: &HailType, value: &Value) -> ! {
    panic!("{value} is not a value of type {ty}")
}

/// Read back values of `ty` from the Arrow array they are stored in.
///
/// # Panics
///
/// If the array's type is not `ty.arrow()`.
pub fn from_arrow(ty: &HailType, array: &dyn Array) -> Vec<Value> {
    macro_rules! primitive {
        ($arrow:ty, $variant:ident) => {
            array
                .as_primitive::<$arrow>()
                .iter()
                .map(|x| x.map_or(Value::NA, Value::$variant))
                .collect()
        };
    }
    match ty {
        HailType::Bool => array
            .as_boolean()
            .iter()
            .map(|x| x.map_or(Value::NA, Value::Bool))
            .collect(),
        HailType::Int32 => primitive!(Int32Type, Int32),
        HailType::Call => primitive!(Int32Type, Call),
        HailType::Int64 => primitive!(Int64Type, Int64),
        HailType::Float32 => primitive!(Float32Type, Float32),
        HailType::Float64 => primitive!(Float64Type, Float64),
        HailType::Str => array
            .as_string::<i32>()
            .iter()
            .map(|x| x.map_or(Value::NA, |x| Value::Str(x.into())))
            .collect(),
        HailType::Array(element) => array
            .as_list::<i32>()
            .iter()
            .map(|xs| {
                xs.map_or(Value::NA, |xs| {
                    Value::Array(from_arrow(element, xs.as_ref()))
                })
            })
            .collect(),
        HailType::Struct(fields) => {
            let columns: Vec<Vec<Value>> = fields
                .iter()
                .zip(array.as_struct().columns())
                .map(|((_, ty), column)| from_arrow(ty, column.as_ref()))
                .collect();
            (0..array.len())
                .map(|row| {
                    if array.is_null(row) {
                        Value::NA
                    } else {
                        Value::Struct(columns.iter().map(|column| column[row].clone()).collect())
                    }
                })
                .collect()
        }
    }
}
