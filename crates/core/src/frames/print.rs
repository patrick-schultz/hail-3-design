//! Printing frames in the notation of the design pages.
//!
//! An action prints one frame after another. A frame has a letter if it is read and a number if it is
//! computed, and an expression names the frames it reads and not the inputs of its branch.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use super::scheduled::boxes;
use super::{
    Action, Body, Branch, Cuts, Frame, FrameKind, Lookup, Match, Places, ReadPart, Scheduled,
    ScheduledAction, ScheduledBody, ScheduledInput, ScheduledKind, ScheduledOutput,
    ScheduledStatement, ScheduledSubscript, Subscript, Target, Term,
};
use crate::expr::{FieldRef, TypedExpr, TypedKind};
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
        FrameKind::Points => writeln!(f, "{this} = points {frame}"),
        FrameKind::Compact { of, keep, index } => {
            write!(f, "{this} = compact({}, ", names[of])?;
            keep.write(f, &|f, read| write!(f, "{}", read.field))?;
            writeln!(f, ")    # with {index}")
        }
        FrameKind::Sort { of, by, index } => {
            writeln!(
                f,
                "{this} = sort({}, {})    # with {index}",
                names[of],
                join(by)
            )
        }
        FrameKind::Group { of, by } => writeln!(f, "{this} = group({}, {})", names[of], join(by)),
        FrameKind::Lookup {
            of,
            at,
            into,
            index,
            matches,
        } => {
            let never = match matches {
                Match::Equal => "",
                Match::Group => ", never NA",
            };
            writeln!(
                f,
                "{this} = lookup({}, {}, {})    # with {index}{never}",
                names[of],
                join(at),
                names[into]
            )
        }
        FrameKind::Blocks { of } => writeln!(f, "{this} = blocks({})", names[of]),
        FrameKind::BlockOf { of, into, index } => {
            let (of, into) = (&names[of], &names[into]);
            writeln!(f, "{this} = block_of({of}, {into})    # with {index}")
        }
        FrameKind::Index(statement) => {
            for branch in &statement.branches {
                for ((output, aggregator), body) in statement.outputs.iter().zip(&branch.values) {
                    write!(f, "{this}.{output}")?;
                    write_subscripts(f, branch, &branch.to, frame, names)?;
                    let term = match body {
                        Body::Term(term) => term,
                        Body::Index(subscript) => {
                            f.write_str(" = ")?;
                            write_subscript(f, branch, subscript, names)?;
                            writeln!(f)?;
                            continue;
                        }
                    };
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
        write_subscript(f, branch, subscript, names)?;
    }
    f.write_str("]")
}

fn write_subscript(
    f: &mut fmt::Formatter<'_>,
    branch: &Branch,
    subscript: &Subscript,
    names: &Names,
) -> fmt::Result {
    match subscript {
        Subscript::Var(name) => write!(f, "{name}"),
        Subscript::Through(field) => write_read(f, branch, field, names),
    }
}

/// A scheduled action prints one relation after another, with both brackets.
impl fmt::Display for ScheduledAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names = ScheduledNames::new();
        for frame in self.frames() {
            names.insert(frame, format!("F{}", names.len()));
            write_scheduled(f, frame, &names)?;
        }
        let ScheduledAction::Collect(frame) = self;
        writeln!(f, "collect {}", names[frame])
    }
}

/// A relation alone prints as its fields, `s[][col], up[][col]`.
impl fmt::Display for Scheduled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_fields(f, self, &Name::clone)
    }
}

/// The same, with what each ragged role depends on: `DP[st, cb][row in st, col in cb]`.
impl fmt::Debug for Scheduled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_fields(f, self, &|role| match self.depends_on(role) {
            [] => role.clone(),
            others => format!("{role} in {}", join(others)).into(),
        })
    }
}

fn write_fields(
    f: &mut fmt::Formatter<'_>,
    frame: &Scheduled,
    write: &dyn Fn(&Name) -> Name,
) -> fmt::Result {
    let top: Vec<Name> = frame.top().iter().map(|top| write(&top.role)).collect();
    for (i, field) in frame.fields().iter().enumerate() {
        f.write_str(if i == 0 { "" } else { ", " })?;
        f.write_str(&field.name)?;
        let nested: Vec<Name> = field.nested.iter().map(|(role, _)| write(role)).collect();
        write_brackets(f, &top, &nested)?;
    }
    Ok(())
}

type ScheduledNames<'a> = HashMap<&'a Scheduled, String>;

fn join<'a>(names: impl IntoIterator<Item = &'a Name>) -> String {
    let names: Vec<&str> = names.into_iter().map(AsRef::as_ref).collect();
    names.join(", ")
}

/// An empty second bracket is left out.
fn write_brackets(f: &mut fmt::Formatter<'_>, top: &[Name], nested: &[Name]) -> fmt::Result {
    write!(f, "[{}]", join(top))?;
    let nested = join(nested);
    if nested.is_empty() {
        Ok(())
    } else {
        write!(f, "[{nested}]")
    }
}

fn write_scheduled(
    f: &mut fmt::Formatter<'_>,
    frame: &Scheduled,
    names: &ScheduledNames,
) -> fmt::Result {
    let this = &names[frame];
    let mut mark = String::new();
    if let Some(tasks) = frame.tasks() {
        let s = if tasks == 1 { "" } else { "s" };
        mark = format!("    # in {tasks} task{s}");
    }
    if let Some(sizes) = frame.boxes() {
        mark = format!("    boxes ({})", boxes(sizes));
    }
    if frame.is_materialized() {
        mark.push_str("    # materialize");
    }
    match frame.kind() {
        ScheduledKind::Read { parts, cuts } => {
            let top = join(frame.top().iter().map(|top| &top.role));
            write!(f, "{this}[{top}] = read ")?;
            for (i, part) in parts.iter().enumerate() {
                f.write_str(if i == 0 { "" } else { ", " })?;
                write_part(f, &top, part, names)?;
            }
            if let Some(Cuts { by, at }) = cuts {
                write!(f, "    # cut into {} by {}", at.len() + 1, join(by))?;
            }
            writeln!(f, "{mark}")
        }
        ScheduledKind::Strips(read) => {
            let FrameKind::Read { name, .. } = read.frame.kind() else {
                unreachable!("only stored frames are read")
            };
            let top = join(frame.top().iter().map(|top| &top.role));
            let (fields, cuts) = (join(&read.fields), read.cuts.len() + 1);
            write!(f, "{this}[{top}] = read {name}.{{{fields}}}[{top}]")?;
            write!(f, "    # cut into {cuts} by {}", frame.top()[0].role)?;
            if let Some(index) = &read.index {
                write!(f, ", with {index}")?;
            }
            writeln!(f, "{mark}")
        }
        ScheduledKind::Compact { of, keep, index } => {
            write!(f, "{this} = compact({}, ", names[of])?;
            keep.write(f, &|f, read| write!(f, "{}", read.field))?;
            writeln!(f, "){}    # with {index}", mark)
        }
        ScheduledKind::Sort { of, by, index } => {
            writeln!(
                f,
                "{this} = sort({}, {}){mark}    # with {index}",
                names[of],
                join(by)
            )
        }
        ScheduledKind::Tiles(tiles) => {
            let (of, stored) = (&tiles.of, join(frame.top().iter().map(|top| &top.role)));
            let row = &of.top()[0].role;
            for (i, field) in frame.fields().iter().enumerate() {
                let (name, col) = (&field.name, &field.nested[1].0);
                write!(f, "{this}.{name}[{stored}][{row}, {col}] = ")?;
                write!(f, "{}.{name}[{row}][{col}]", names[of])?;
                if i == 0 {
                    write!(f, "{mark} as tiles of {} by {}", tiles.rows, tiles.cols)?;
                }
                writeln!(f)?;
            }
            Ok(())
        }
        ScheduledKind::Blocks(grid) => {
            let (role, field) = (&frame.top()[0].role, &frame.fields()[0].name);
            let flat = grid.flat().label();
            writeln!(
                f,
                "{this}[{role}] = blocks of {flat}{mark}    # with {field}"
            )
        }
        ScheduledKind::Statement(statement) => {
            write_outputs(f, this, &mark, frame, statement, names)
        }
    }
}

fn write_part(
    f: &mut fmt::Formatter<'_>,
    top: &str,
    part: &ReadPart,
    names: &ScheduledNames,
) -> fmt::Result {
    let FrameKind::Read { name, .. } = part.frame.kind() else {
        unreachable!("only stored frames are read")
    };
    write!(f, "{name}.{{{}}}[{top}]", join(&part.fields))?;
    if part.nested.is_empty() {
        return Ok(());
    }
    f.write_str("[")?;
    for (i, (role, places)) in part.nested.iter().enumerate() {
        f.write_str(if i == 0 { "" } else { ", " })?;
        match places {
            Places::Every(_) => f.write_str(role)?,
            Places::At { frame, field, .. } => write!(f, "{}.{field}[][{role}]", names[frame])?,
        }
    }
    f.write_str("]")
}

/// One bracket of a read.
fn write_places<'a>(
    f: &mut fmt::Formatter<'_>,
    statement: &ScheduledStatement,
    input: &ScheduledInput,
    roles: impl Iterator<Item = &'a Name>,
    names: &ScheduledNames,
) -> fmt::Result {
    f.write_str("[")?;
    for (i, role) in roles.enumerate() {
        f.write_str(if i == 0 { "" } else { ", " })?;
        match &input.at[role] {
            ScheduledSubscript::Var(var) => f.write_str(var)?,
            ScheduledSubscript::Through(index) => {
                write_scheduled_read(f, statement, index, names)?;
            }
            ScheduledSubscript::Lookup(Lookup { at, .. }) => {
                for (i, read) in at.iter().enumerate() {
                    f.write_str(if i == 0 { "" } else { ", " })?;
                    write_scheduled_read(f, statement, read, names)?;
                }
            }
        }
    }
    f.write_str("]")
}

fn write_scheduled_read(
    f: &mut fmt::Formatter<'_>,
    statement: &ScheduledStatement,
    read: &FieldRef,
    names: &ScheduledNames,
) -> fmt::Result {
    let checked = "the type checker found it";
    let input = statement.input(&read.input).expect(checked);
    let nested = &statement.field(read).expect(checked).nested;
    write!(f, "{}.{}", names[&input.frame], read.field)?;
    let top = input.frame.top().iter().map(|top| &top.role);
    write_places(f, statement, input, top, names)?;
    if !nested.is_empty() {
        let nested = nested.iter().map(|(role, _)| role);
        write_places(f, statement, input, nested, names)?;
    }
    if input.lookup().is_some() {
        f.write_str(" else NA")?;
    }
    Ok(())
}

fn write_tuple(
    f: &mut fmt::Formatter<'_>,
    fields: &[FieldRef],
    field: &dyn Fn(&mut fmt::Formatter<'_>, &FieldRef) -> fmt::Result,
) -> fmt::Result {
    if let [only] = fields {
        return field(f, only);
    }
    for (i, read) in fields.iter().enumerate() {
        f.write_str(if i == 0 { "(" } else { ", " })?;
        field(f, read)?;
    }
    f.write_str(")")
}

fn write_outputs(
    f: &mut fmt::Formatter<'_>,
    this: &str,
    mark: &str,
    frame: &Scheduled,
    statement: &ScheduledStatement,
    names: &ScheduledNames,
) -> fmt::Result {
    let input = |name: &Name| -> &ScheduledInput {
        statement
            .input(name)
            .expect("the type checker found the input")
    };
    let field = |f: &mut fmt::Formatter<'_>, read: &FieldRef| {
        write_scheduled_read(f, statement, read, names)
    };
    // A read that may find nothing says so, which takes brackets inside an expression.
    let part = |f: &mut fmt::Formatter<'_>, read: &FieldRef| {
        if input(&read.input).lookup().is_none() {
            return field(f, read);
        }
        f.write_str("(")?;
        field(f, read)?;
        f.write_str(")")
    };
    let write_value = |f: &mut fmt::Formatter<'_>, value: &TypedExpr| match value.kind() {
        TypedKind::Field(read) => field(f, read),
        _ => value.write(f, &part),
    };
    let write_top = |f: &mut fmt::Formatter<'_>| {
        f.write_str("[")?;
        for (i, (_, target)) in statement.top.iter().enumerate() {
            f.write_str(if i == 0 { "" } else { ", " })?;
            match target {
                Target::Var(var) => f.write_str(var)?,
                Target::Through(index) => field(f, index)?,
                Target::Group(key) => {
                    for (i, (_, read)) in key.iter().enumerate() {
                        f.write_str(if i == 0 { "" } else { ", " })?;
                        field(f, read)?;
                    }
                }
            }
        }
        f.write_str("]")
    };
    let keys = statement.top.iter().flat_map(|(_, target)| match target {
        Target::Var(_) | Target::Through(_) => &[][..],
        Target::Group(key) => key,
    });
    let keys: Vec<&(Name, FieldRef)> = keys.collect();
    for (i, (name, read)) in keys.iter().enumerate() {
        write!(f, "{this}.{name}")?;
        write_top(f)?;
        f.write_str(" = ")?;
        field(f, read)?;
        writeln!(f, "{}", if i == 0 { mark } else { "" })?;
    }
    let write_term = |f: &mut fmt::Formatter<'_>, output: &ScheduledOutput, term: &Term| {
        if let Some(aggregator) = &output.aggregator {
            write!(f, "{aggregator}(")?;
        }
        for (i, arg) in term.args.iter().enumerate() {
            f.write_str(if i == 0 { "" } else { ", " })?;
            write_value(f, arg)?;
        }
        f.write_str(if output.aggregator.is_some() { ")" } else { "" })?;
        // Those that are not on the left.
        let kept = |var: &Name| {
            let mut top = statement.top.iter();
            top.any(|(_, target)| match target {
                Target::Var(other) => other == var,
                // Nothing is combined there.
                Target::Through(_) => true,
                Target::Group(key) => key.iter().any(|(_, read)| {
                    let input = input(&read.input);
                    let mut rows = input.frame.top().iter();
                    rows.any(|top| input.var(&top.role) == Some(var))
                }),
            }) || output.nested.iter().any(|(_, other)| other == var)
        };
        let vars = statement.vars.iter().map(|(var, _)| var);
        let reduced = join(vars.filter(|var| !kept(var)));
        if !reduced.is_empty() {
            write!(f, " over {reduced}")?;
        }
        if let Some(weight) = &term.weight {
            f.write_str("  weight ")?;
            write_value(f, weight)?;
        }
        if let Some(fill) = frame.fill(&output.name) {
            write!(f, "  else {fill}")?;
        }
        Ok(())
    };
    let outputs = statement.outputs.iter();
    let lines = outputs.flat_map(|output| (0..output.body.branches()).map(move |i| (output, i)));
    for (i, (output, branch)) in lines.enumerate() {
        match (&statement.extends, i) {
            (None, _) => write!(f, "{this}.")?,
            (Some(base), 0) => write!(f, "{this} = {} + ", names[&input(base).frame])?,
            (Some(_), _) => write!(f, "{:1$}+ ", "", this.len() + 6)?,
        }
        f.write_str(&output.name)?;
        write_top(f)?;
        if !output.nested.is_empty() {
            write!(f, "[{}]", join(output.nested.iter().map(|(_, var)| var)))?;
        }
        f.write_str(if output.aggregator.is_some() {
            " += "
        } else {
            " = "
        })?;
        match &output.body {
            ScheduledBody::Index(Subscript::Var(var)) => f.write_str(var)?,
            ScheduledBody::Index(Subscript::Through(read)) => field(f, read)?,
            ScheduledBody::Lookup(Lookup { at, key }) => {
                f.write_str("lookup(")?;
                write_tuple(f, at, &field)?;
                f.write_str(", ")?;
                write_tuple(f, key, &|f, read| {
                    write!(f, "{}.{}", names[&input(&read.input).frame], read.field)
                })?;
                f.write_str(")")?;
            }
            ScheduledBody::Point(locus, genome) => {
                f.write_str("point(")?;
                field(f, locus)?;
                write!(f, ", {})", genome.label())?;
            }
            ScheduledBody::Term(term) => write_term(f, output, term)?,
            ScheduledBody::Branches(terms) => write_term(f, output, &terms[branch])?,
        }
        writeln!(f, "{}", if i == 0 && keys.is_empty() { mark } else { "" })?;
    }
    Ok(())
}
