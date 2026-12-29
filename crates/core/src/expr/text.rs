//! How an expression is written, and reading it back.
//!
//! Operators bind as in Python, so `&` and `|` bind more tightly than a comparison. A literal says its
//! type unless it is an int32, a float64, a bool, a string or a call, as in `3i64`, `1.5f32` and
//! `NA: str`. A struct is `{a = 1, b = 'x'}`. A call is written as in Hail, `call(0, 1)` or `call(0, 1, phased=True)`.

use std::fmt::{self, Formatter};

use super::{Expr, FieldRef, TypedExpr, TypedKind};
use crate::text::{Cursor, ParseError, Written, in_identifier};
use crate::types::{HailType, Name, Value, call};

/// The operators of two arguments, from those that bind least. One that starts with another is before it.
const OPERATORS: [&[&str]; 5] = [
    &["==", "!=", "<=", ">=", "<", ">"],
    &["|"],
    &["&"],
    &["+", "-"],
    &["//", "/", "*"],
];

/// How tightly things bind that are not operators of two arguments, which are at 1 and up. A conditional
/// is at 0, and a literal with its type after it is where a comparison is.
const COMPARED: usize = 1;
const NEGATED: usize = OPERATORS.len() + 1;
const ALONE: usize = NEGATED + 1;

/// Writes what an expression reads.
type WriteField<'a> = &'a dyn Fn(&mut Formatter<'_>, &FieldRef) -> fmt::Result;

impl TypedExpr {
    /// Print the expression, with `field` printing what it reads.
    pub fn write(&self, f: &mut Formatter<'_>, field: WriteField<'_>) -> fmt::Result {
        self.write_in(f, field, 0)
    }

    /// Print it as a part of something that binds this tightly.
    fn write_in(&self, f: &mut Formatter<'_>, field: WriteField<'_>, around: usize) -> fmt::Result {
        let binds = self.binds();
        if binds < around {
            f.write_str("(")?;
            self.write_in(f, field, 0)?;
            return f.write_str(")");
        }
        match self.kind() {
            TypedKind::Literal(value) => write_literal(f, self.ty(), value),
            TypedKind::Field(read) => field(f, read),
            TypedKind::Apply(function, args) => match (function.name, args.as_slice()) {
                ("[]", [list, place]) => {
                    list.write_in(f, field, ALONE)?;
                    f.write_str("[")?;
                    place.write(f, field)?;
                    f.write_str("]")
                }
                ("~", [arg]) => {
                    f.write_str("~")?;
                    arg.write_in(f, field, NEGATED)
                }
                (name, [a, b]) if binds < NEGATED => {
                    // Comparisons do not chain.
                    a.write_in(f, field, binds + usize::from(binds == COMPARED))?;
                    write!(f, " {name} ")?;
                    b.write_in(f, field, binds + 1)
                }
                (name, args) => {
                    write!(f, "{name}(")?;
                    write_list(f, args, |f, arg| arg.write(f, field))?;
                    f.write_str(")")
                }
            },
            TypedKind::If(condition, then, otherwise) => {
                f.write_str("if ")?;
                condition.write_in(f, field, COMPARED)?;
                f.write_str(" then ")?;
                then.write_in(f, field, COMPARED)?;
                f.write_str(" else ")?;
                otherwise.write(f, field)
            }
            TypedKind::Struct(values) => {
                f.write_str("{")?;
                let fields = members(self.ty()).iter().zip(values);
                write_list(f, fields, |f, ((name, _), value)| {
                    write!(f, "{} = ", Written(name))?;
                    value.write(f, field)
                })?;
                f.write_str("}")
            }
            TypedKind::GetField(base, name) => {
                base.write_in(f, field, ALONE)?;
                write!(f, ".{}", Written(name))
            }
        }
    }

    fn binds(&self) -> usize {
        match self.kind() {
            TypedKind::Literal(value) => match (self.ty(), value) {
                (_, Value::NA) => COMPARED,
                (_, Value::Float32(x)) if !x.is_finite() => COMPARED,
                (_, Value::Array(items)) if items.is_empty() => COMPARED,
                _ => ALONE,
            },
            TypedKind::Apply(function, args) if args.len() == 2 => {
                let mut levels = OPERATORS.iter();
                let level = levels.position(|names| names.contains(&function.name));
                level.map_or(ALONE, |level| level + 1)
            }
            TypedKind::Apply(function, _) if function.name == "~" => NEGATED,
            TypedKind::If(..) => 0,
            _ => ALONE,
        }
    }
}

fn members(ty: &HailType) -> &[(Name, HailType)] {
    match ty {
        HailType::Struct(fields) => fields,
        _ => unreachable!("a struct has a struct type"),
    }
}

fn write_list<T>(
    f: &mut Formatter<'_>,
    items: impl IntoIterator<Item = T>,
    write: impl Fn(&mut Formatter<'_>, T) -> fmt::Result,
) -> fmt::Result {
    for (i, item) in items.into_iter().enumerate() {
        f.write_str(if i == 0 { "" } else { ", " })?;
        write(f, item)?;
    }
    Ok(())
}

pub(crate) fn write_literal(f: &mut Formatter<'_>, ty: &HailType, value: &Value) -> fmt::Result {
    match (value, ty) {
        (Value::NA, _) => write!(f, "NA: {ty}"),
        (Value::Int64(x), _) => write!(f, "{x}i64"),
        (Value::Float32(x), _) if x.is_finite() => write!(f, "{x:?}f32"),
        (Value::Float32(x), _) if x.is_nan() => write!(f, "nan: {ty}"),
        (Value::Float32(x), _) => write!(f, "{x:?}: {ty}"),
        (Value::Float64(x), _) if x.is_nan() => f.write_str("nan"),
        (Value::Str(x), _) => {
            f.write_str("'")?;
            for c in x.chars() {
                match c {
                    '"' => f.write_str("\"")?,
                    c => write!(f, "{}", c.escape_debug())?,
                }
            }
            f.write_str("'")
        }
        (Value::Array(items), _) if items.is_empty() => write!(f, "[]: {ty}"),
        (Value::Array(items), HailType::Array(element)) => {
            f.write_str("[")?;
            write_list(f, items, |f, item| write_literal(f, element, item))?;
            f.write_str("]")
        }
        (Value::Struct(values), _) => {
            f.write_str("{")?;
            let fields = members(ty).iter().zip(values);
            write_list(f, fields, |f, ((name, ty), value)| {
                write!(f, "{} = ", Written(name))?;
                write_literal(f, ty, value)
            })?;
            f.write_str("}")
        }
        _ => write!(f, "{value}"),
    }
}

/// Reads what an expression reads, given its first name.
pub(crate) type ReadField<'a, 'r> =
    &'r mut dyn FnMut(&mut Cursor<'a>, Name) -> Result<Expr, ParseError>;

/// Read an expression, with `field` reading what [`TypedExpr::write`] had written by its own `field`.
pub(crate) fn parse<'a>(
    text: &mut Cursor<'a>,
    field: ReadField<'a, '_>,
) -> Result<Expr, ParseError> {
    if !text.eat_word("if") {
        return binary(text, field, 0);
    }
    let condition = parse(text, field)?;
    if !text.eat_word("then") {
        return text.expected("`then`");
    }
    let then = parse(text, field)?;
    if !text.eat_word("else") {
        return text.expected("`else`");
    }
    Ok(Expr::if_else(condition, then, parse(text, field)?))
}

fn binary<'a>(
    text: &mut Cursor<'a>,
    field: ReadField<'a, '_>,
    level: usize,
) -> Result<Expr, ParseError> {
    let Some(operators) = OPERATORS.get(level) else {
        return negated(text, field);
    };
    let mut left = binary(text, field, level + 1)?;
    let mut are_compared = false;
    loop {
        let start = *text;
        let Some(operator) = operators.iter().find(|operator| text.eat(operator)) else {
            return Ok(left);
        };
        if are_compared {
            return start.error("a comparison of a comparison needs parentheses");
        }
        left = Expr::apply(operator, [left, binary(text, field, level + 1)?]);
        are_compared = level + 1 == COMPARED;
    }
}

fn negated<'a>(text: &mut Cursor<'a>, field: ReadField<'a, '_>) -> Result<Expr, ParseError> {
    if text.eat("~") {
        return Ok(Expr::apply("~", [negated(text, field)?]));
    }
    let mut base = alone(text, field)?;
    loop {
        if text.eat(".") {
            base = Expr::GetField(base.into(), text.name()?);
        } else if text.eat("[") {
            base = Expr::apply("[]", [base, parse(text, field)?]);
            text.expect("]")?;
        } else {
            return Ok(base);
        }
    }
}

/// Read things with commas between them, up to `end`.
fn list<'a, T>(
    text: &mut Cursor<'a>,
    end: &str,
    mut item: impl FnMut(&mut Cursor<'a>) -> Result<T, ParseError>,
) -> Result<Vec<T>, ParseError> {
    let mut items = Vec::new();
    while !text.eat(end) {
        if !items.is_empty() {
            text.expect(",")?;
        }
        items.push(item(text)?);
    }
    Ok(items)
}

fn alone<'a>(text: &mut Cursor<'a>, field: ReadField<'a, '_>) -> Result<Expr, ParseError> {
    let start = *text;
    if text
        .rest()
        .starts_with(|c: char| c.is_ascii_digit() || c == '-')
    {
        return number(text);
    }
    if text.next_is("'") {
        return Ok(Expr::Literal(
            HailType::Str,
            Value::Str(text.quoted('\'')?.into()),
        ));
    }
    if text.eat("(") {
        let inner = parse(text, field)?;
        text.expect(")")?;
        return Ok(inner);
    }
    if text.eat("{") {
        return Ok(Expr::Struct(list(text, "}", |text| {
            let name = text.name()?;
            text.expect("=")?;
            Ok((name, parse(text, field)?))
        })?));
    }
    if text.eat("[") {
        let items = list(text, "]", |text| {
            let start = *text;
            literal(parse(text, field)?)
                .ok_or(start)
                .or_else(|start| start.error("a list has only literals in it"))
        })?;
        let Some((element, _)) = items.first() else {
            return Ok(Expr::Literal(annotation(text)?, Value::Array(vec![])));
        };
        let ty = HailType::array(element.clone());
        return Ok(Expr::Literal(
            ty,
            Value::Array(items.into_iter().map(|(_, x)| x).collect()),
        ));
    }
    match text.word() {
        "NA" => {
            text.eat_word("NA");
            Ok(Expr::Literal(annotation(text)?, Value::NA))
        }
        word @ ("True" | "False") => {
            text.eat_word(word);
            Ok(Expr::Literal(HailType::Bool, Value::Bool(word == "True")))
        }
        "nan" | "inf" => number(text),
        _ => {
            let Ok(name) = text.name() else {
                return start.expected("an expression");
            };
            if !text.eat("(") {
                return field(text, name);
            }
            if *name == *"call" {
                return call_literal(text, start);
            }
            Ok(Expr::Apply(
                name,
                list(text, ")", |text| parse(text, field))?,
            ))
        }
    }
}

/// Read what is in the parentheses of a call that starts at `start`.
fn call_literal(text: &mut Cursor, start: Cursor) -> Result<Expr, ParseError> {
    let mut phased = false;
    let alleles = list(text, ")", |text| {
        if text.eat_word("phased") {
            text.expect("=")?;
            phased = true;
            return match text.eat_word("True") {
                true => Ok(None),
                false => text.expected("`True`"),
            };
        }
        let start = *text;
        match parse_literal(text)?.1 {
            Value::Int32(allele) if allele >= 0 && !phased => Ok(Some(allele.cast_unsigned())),
            _ => start
                .error("a call has only the numbers of its alleles in it, and then `phased=True`"),
        }
    })?;
    let alleles: Vec<u32> = alleles.into_iter().flatten().collect();
    match call::pack(&alleles, phased) {
        Some(packed) => Ok(Expr::Literal(HailType::Call, Value::Call(packed))),
        None => {
            start.error("a call has at most two alleles, with numbers that fit in 29 bits together")
        }
    }
}

fn annotation(text: &mut Cursor) -> Result<HailType, ParseError> {
    text.expect(":")?;
    HailType::read(text)
}

/// Read a literal and its type.
pub(crate) fn parse_literal(text: &mut Cursor) -> Result<(HailType, Value), ParseError> {
    let start = *text;
    let mut field = |at: &mut Cursor, _: Name| at.expected("a literal");
    match literal(parse(text, &mut field)?) {
        Some(literal) => Ok(literal),
        None => start.expected("a literal"),
    }
}

/// The value of an expression that is a literal, or a struct of them.
fn literal(expr: Expr) -> Option<(HailType, Value)> {
    match expr {
        Expr::Literal(ty, value) => Some((ty, value)),
        Expr::Struct(fields) => {
            let literals = fields.into_iter().map(|(name, value)| {
                let (ty, value) = literal(value)?;
                Some(((name, ty), value))
            });
            let (types, values) = literals.collect::<Option<Vec<_>>>()?.into_iter().unzip();
            Some((HailType::Struct(types), Value::Struct(values)))
        }
        _ => None,
    }
}

fn number(text: &mut Cursor) -> Result<Expr, ParseError> {
    let start = *text;
    let sign = if text.eat("-") { "-" } else { "" };
    let word = text.word();
    if word == "nan" || word == "inf" {
        text.eat_word(word);
        let x: f64 = format!("{sign}{word}").parse().expect("Rust reads both");
        #[expect(clippy::cast_possible_truncation, reason = "it is not finite")]
        return match text.next_is(":").then(|| annotation(text)).transpose()? {
            None | Some(HailType::Float64) => {
                Ok(Expr::Literal(HailType::Float64, Value::Float64(x)))
            }
            Some(HailType::Float32) => {
                Ok(Expr::Literal(HailType::Float32, Value::Float32(x as f32)))
            }
            Some(ty) => start.error(format!("{sign}{word} is not a value of type {ty}")),
        };
    }
    let rest = text.rest();
    let digits = |from: usize| {
        let digits = rest[from..].find(|c: char| !c.is_ascii_digit());
        digits.map_or(rest.len(), |length| from + length)
    };
    let mut end = digits(0);
    if end == 0 {
        return text.expected("a number");
    }
    if rest[end..].starts_with('.') && digits(end + 1) > end + 1 {
        end = digits(end + 1);
    }
    if rest[end..].starts_with('e') {
        let signed = rest[end + 1..].starts_with(['-', '+']);
        let from = end + 1 + usize::from(signed);
        if digits(from) > from {
            end = digits(from);
        }
    }
    let suffix = rest[end..].find(|c| !in_identifier(c));
    let suffix = &rest[end..suffix.map_or(rest.len(), |length| end + length)];
    let written = format!("{sign}{}", &rest[..end]);
    text.pass(end + suffix.len());
    let is_whole = !written.contains(['.', 'e']);
    let read = match suffix {
        "" if is_whole => written
            .parse()
            .ok()
            .map(|x| (HailType::Int32, Value::Int32(x))),
        "i64" => written
            .parse()
            .ok()
            .map(|x| (HailType::Int64, Value::Int64(x))),
        "" => written
            .parse()
            .ok()
            .map(|x| (HailType::Float64, Value::Float64(x))),
        "f32" => written
            .parse()
            .ok()
            .map(|x| (HailType::Float32, Value::Float32(x))),
        _ => None,
    };
    match read {
        Some((ty, value)) => Ok(Expr::Literal(ty, value)),
        None => start.error(format!(
            "{written}{suffix} is not a number, or is too large for its type"
        )),
    }
}
