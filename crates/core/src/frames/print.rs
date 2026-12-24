//! Printing frames in the notation of the design pages.
//!
//! An action prints one frame after another. A frame has a letter if it is read and a number if it is
//! computed, and an expression names the frames it reads and not the inputs of its branch.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use super::{Action, Branch, Frame, FrameKind, Subscript};
use crate::expr::{FieldRef, TypedExpr};
use crate::types::Name;

type Names<'a> = HashMap<&'a Frame, String>;

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let frames = self.frames();
        let mut names = Names::new();
        for frame in &frames {
            let name = match frame.kind() {
                FrameKind::Read { name, .. } if !names.values().any(|n| **n == **name) => {
                    name.to_string()
                }
                _ => format!("F{}", names.len()),
            };
            names.insert(frame, name);
        }
        for frame in &frames {
            write_frame(f, frame, &names)?;
        }
        let Action::Collect(frame) = self;
        writeln!(f, "collect {}", names[frame])
    }
}

/// A frame alone prints as its roles and fields, `(col: sample).{s, pop}`.
impl fmt::Display for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(")?;
        for (i, (role, dimension)) in self.roles().iter().enumerate() {
            f.write_str(if i == 0 { "" } else { ", " })?;
            if role == dimension.label() {
                write!(f, "{role}")?;
            } else {
                write!(f, "{role}: {}", dimension.label())?;
            }
        }
        f.write_str(").")?;
        let names: Vec<&str> = self.fields().map(|(name, _)| name.as_ref()).collect();
        write!(f, "{{{}}}", names.join(", "))
    }
}

fn write_frame(f: &mut fmt::Formatter<'_>, frame: &Frame, names: &Names) -> fmt::Result {
    let this = &names[frame];
    match frame.kind() {
        FrameKind::Read { source, name } => {
            writeln!(f, "{this} = read {name} of {} {frame}", source.path)
        }
        FrameKind::Compact { of, keep, index } => {
            write!(f, "{this} = compact({}, ", names[of])?;
            keep.write(f, &|f, read| write!(f, "{}", read.field))?;
            writeln!(f, ")    # with {index}")
        }
        FrameKind::Index(statement) => {
            for branch in &statement.branches {
                for ((output, aggregator), term) in statement.outputs.iter().zip(&branch.values) {
                    write!(f, "{this}.{output}")?;
                    write_subscripts(f, branch, &branch.to, frame, names)?;
                    match aggregator {
                        Some(aggregator) => write!(f, " += {aggregator}(")?,
                        None => f.write_str(" = ")?,
                    }
                    for (i, arg) in term.args.iter().enumerate() {
                        f.write_str(if i == 0 { "" } else { ", " })?;
                        write_expr(f, branch, arg, names)?;
                    }
                    f.write_str(if aggregator.is_some() { ")" } else { "" })?;
                    let reduced: Vec<&str> =
                        branch.clauses.iter().map(|(var, _)| var.as_ref()).collect();
                    if !reduced.is_empty() {
                        write!(f, " over {}", reduced.join(", "))?;
                    }
                    if let Some(weight) = &term.weight {
                        f.write_str("  weight ")?;
                        write_expr(f, branch, weight, names)?;
                    }
                    writeln!(f)?;
                }
            }
            Ok(())
        }
    }
}

fn write_expr(
    f: &mut fmt::Formatter<'_>,
    branch: &Branch,
    expr: &TypedExpr,
    names: &Names,
) -> fmt::Result {
    expr.write(f, &|f, field| write_read(f, branch, field, names))
}

fn write_read(
    f: &mut fmt::Formatter<'_>,
    branch: &Branch,
    field: &FieldRef,
    names: &Names,
) -> fmt::Result {
    let input = branch
        .inputs
        .iter()
        .find(|input| input.name == field.input)
        .expect("the type checker found the input");
    write!(f, "{}.{}", names[&input.frame], field.field)?;
    write_subscripts(f, branch, &input.at, &input.frame, names)
}

/// The place, in the branch's list, of the first variable a subscript depends on.
fn first_variable(branch: &Branch, subscript: &Subscript) -> Option<usize> {
    match subscript {
        Subscript::Var(name) => branch.vars.iter().position(|(var, _)| var == name),
        Subscript::Through(field) => branch
            .inputs
            .iter()
            .find(|input| input.name == field.input)?
            .at
            .values()
            .filter_map(|at| first_variable(branch, at))
            .min(),
    }
}

/// Subscripts are in the order of the branch's variables, since a frame's roles have none. Roles are
/// named only where the frame uses a dimension twice.
fn write_subscripts(
    f: &mut fmt::Formatter<'_>,
    branch: &Branch,
    at: &BTreeMap<Name, Subscript>,
    frame: &Frame,
    names: &Names,
) -> fmt::Result {
    let dimensions: Vec<_> = frame.roles().values().collect();
    let repeated = dimensions
        .iter()
        .enumerate()
        .any(|(i, dimension)| dimensions[..i].contains(dimension));
    let mut at: Vec<_> = at.iter().collect();
    at.sort_by_key(|(_, subscript)| first_variable(branch, subscript));
    f.write_str("[")?;
    for (i, (role, subscript)) in at.into_iter().enumerate() {
        f.write_str(if i == 0 { "" } else { ", " })?;
        if repeated {
            write!(f, "{role}: ")?;
        }
        match subscript {
            Subscript::Var(name) => write!(f, "{name}")?,
            Subscript::Through(field) => write_read(f, branch, field, names)?,
        }
    }
    f.write_str("]")
}
