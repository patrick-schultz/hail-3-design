//! What a scheduled statement reads, in the order in which its lines do.
//!
//! A statement holds its inputs in this order, and can have no others, so its printout has all of it.

use std::collections::HashSet;

use super::scheduled::added_to;
use super::{
    FrameError, ScheduledBody, ScheduledInput, ScheduledOutput, ScheduledStatement,
    ScheduledSubscript, Subscript, Target, Term,
};
use crate::expr::{FieldRef, TypedExpr, TypedKind};
use crate::types::Name;

fn of_term<'a>(term: &'a Term, fields: &mut Vec<&'a FieldRef>) {
    fn of_expr<'a>(expr: &'a TypedExpr, fields: &mut Vec<&'a FieldRef>) {
        if let TypedKind::Field(field) = expr.kind() {
            fields.push(field);
        }
        for child in expr.kind().children() {
            of_expr(child, fields);
        }
    }
    let exprs = term.args.iter().chain(&term.weight);
    exprs.for_each(|expr| of_expr(expr, fields));
}

/// The fields that a statement reads, in the order in which the text has them, and the lists that a Lookup
/// searches.
pub(super) fn fields_read(statement: &ScheduledStatement) -> Vec<&FieldRef> {
    let mut fields = Vec::new();
    for (_, target) in &statement.top {
        match target {
            Target::Var(_) | Target::Flat { .. } => {}
            Target::Through(field) => fields.push(field),
            Target::Group(key) => fields.extend(key.iter().map(|(_, field)| field)),
        }
    }
    let branches = statement
        .outputs
        .iter()
        .map(|output| output.body.branches());
    for branch in 0..branches.max().unwrap_or(0) {
        for output in &statement.outputs {
            match &output.body {
                ScheduledBody::Index(Subscript::Var(_)) => {}
                ScheduledBody::Index(Subscript::Through(field)) => fields.push(field),
                ScheduledBody::Point(field, _) => fields.push(field),
                ScheduledBody::Lookup(lookup) | ScheduledBody::Interval(lookup) => {
                    fields.extend(lookup.at.iter().chain(&lookup.key));
                }
                body => {
                    if let Some(term) = body.terms().get(branch) {
                        of_term(term, &mut fields);
                    }
                }
            }
        }
    }
    fields
}

/// Places that a statement reads, in order.
#[derive(Default)]
pub(super) struct Reads<'a> {
    pub inputs: Vec<&'a ScheduledInput>,
    /// The roles of each input that are written: its columns, and those inside the fields that are read.
    roles: HashSet<(&'a Name, &'a Name)>,
    fields: HashSet<(&'a Name, Option<&'a Name>)>,
}

impl<'a> Reads<'a> {
    /// Those of every line, and not those that only list variables.
    pub fn new(statement: &'a ScheduledStatement) -> Reads<'a> {
        let mut reads = Reads::default();
        if let Some(base) = &statement.extends {
            reads.add(statement, base, None);
            // The lines that add to its lists are written at the places of those.
            let base = statement.input(base).expect("the type checker found it");
            for (role, _) in added_to(statement) {
                let (role, _) = base.at.get_key_value(&role).expect("it is read there");
                reads.roles.insert((&base.name, role));
            }
        }
        for field in fields_read(statement) {
            reads.add(statement, &field.input, Some(&field.field));
        }
        reads
    }

    /// An input is before those that its subscripts go through.
    fn add(&mut self, statement: &'a ScheduledStatement, input: &'a Name, field: Option<&'a Name>) {
        if !self.fields.insert((input, field)) {
            return;
        }
        let input = statement.input(input).expect("the type checker found it");
        if self.inputs.iter().all(|other| other.name != input.name) {
            self.inputs.push(input);
        }
        let field = field.map(|field| input.frame.field(field).expect("the type checker found it"));
        let nested = field.map_or(&[][..], |field| &field.nested);
        let top = input.frame.top().iter().map(|top| &top.role);
        for role in top.chain(nested.iter().map(|(role, _)| role)) {
            self.roles.insert((&input.name, role));
            match input.at.get(role) {
                Some(ScheduledSubscript::Through(field)) => {
                    self.add(statement, &field.input, Some(&field.field));
                }
                Some(ScheduledSubscript::Lookup(lookup)) => {
                    let asked = lookup.at.iter();
                    asked.for_each(|field| self.add(statement, &field.input, Some(&field.field)));
                }
                Some(ScheduledSubscript::Var(_)) | None => {}
            }
        }
    }
}

/// What lists the coordinates of some variables: a frame at its columns, or one of its fields if a variable
/// is nested.
#[derive(Clone, Copy)]
pub(super) struct Listing<'a> {
    pub input: &'a ScheduledInput,
    pub field: Option<&'a Name>,
}

/// Which variables a statement uses, and what lists those that it reads nothing at.
pub(super) struct Vars<'a> {
    /// Those that some value or place is read at.
    pub read: HashSet<&'a Name>,
    /// Those that say where the values go, whatever the output.
    kept: HashSet<&'a Name>,
    /// All the ways to list variables, with those that each one lists. The best are first.
    lists: Vec<(Listing<'a>, HashSet<&'a Name>)>,
    /// Those that the lines of the statement need.
    pub listing: Vec<Listing<'a>>,
}

/// The variables that a field varies along, or the rows of an input without one.
pub(super) fn varies<'a>(
    statement: &'a ScheduledStatement,
    input: &'a ScheduledInput,
    field: Option<&Name>,
) -> Option<HashSet<&'a Name>> {
    let top = input.frame.top().iter().map(|top| &top.role);
    let nested = field.map_or(&[][..], |field| {
        let field = input.frame.field(field).expect("the type checker found it");
        &field.nested
    });
    let mut vars = HashSet::new();
    for role in top.chain(nested.iter().map(|(role, _)| role)) {
        let mut add = |field: &'a FieldRef| {
            let input = statement.input(&field.input).ok()?;
            vars.extend(varies(statement, input, Some(&field.field))?);
            Some(())
        };
        match input.at.get(role)? {
            ScheduledSubscript::Var(var) => {
                vars.insert(var);
            }
            ScheduledSubscript::Through(field) => add(field)?,
            ScheduledSubscript::Lookup(lookup) => {
                lookup.at.iter().try_for_each(add)?;
            }
        }
    }
    Some(vars)
}

impl<'a> Vars<'a> {
    pub fn new(statement: &'a ScheduledStatement, inputs: &[&'a ScheduledInput]) -> Vars<'a> {
        let of = |field: &'a FieldRef| {
            let input = statement
                .input(&field.input)
                .expect("the type checker found it");
            // The lists that a Lookup searches have no subscript.
            varies(statement, input, Some(&field.field)).unwrap_or_default()
        };
        let mut read: HashSet<&Name> = HashSet::new();
        fields_read(statement)
            .into_iter()
            .for_each(|field| read.extend(of(field)));
        if let Some(base) = &statement.extends {
            let base = statement.input(base).expect("the type checker found it");
            read.extend(varies(statement, base, None).unwrap_or_default());
        }
        let mut kept = HashSet::new();
        for (_, target) in &statement.top {
            match target {
                Target::Var(var) => {
                    kept.insert(var);
                }
                Target::Flat { block, place } => kept.extend([block, place]),
                Target::Through(field) => kept.extend(of(field)),
                Target::Group(key) => key.iter().for_each(|(_, field)| kept.extend(of(field))),
            }
        }

        let others = statement.inputs.iter();
        let others = others.filter(|other| inputs.iter().all(|input| input.name != other.name));
        let mut lists = Vec::new();
        for input in inputs.iter().copied().chain(others) {
            let mut fields: Vec<_> = input.frame.fields().iter().collect();
            fields.sort_by_key(|field| field.nested.len());
            let fields = fields.into_iter().filter(|field| !field.nested.is_empty());
            let fields = fields.map(|field| Some(&field.name));
            // One that is found by a Lookup has rows that depend on what it is asked for.
            if input.lookup().is_none() {
                lists.extend([None].into_iter().chain(fields).filter_map(|field| {
                    let vars = varies(statement, input, field)?;
                    Some((Listing { input, field }, vars))
                }));
            }
        }
        let mut vars = Vars {
            read,
            kept,
            lists,
            listing: vec![],
        };
        for output in &statement.outputs {
            for branch in 0..output.body.branches() {
                for unread in vars.unread(statement, output, branch) {
                    let found = vars.listing(unread);
                    vars.listing.extend(found);
                }
            }
        }
        if statement.outputs.is_empty() {
            let unread = statement.vars.iter().map(|(var, _)| var);
            let unread = unread.filter(|var| !vars.read.contains(var)).collect();
            vars.listing = vars.listing(unread);
        }
        vars
    }

    /// The variables that an output reduces, in order.
    pub fn reduced(
        &self,
        statement: &'a ScheduledStatement,
        output: &ScheduledOutput,
    ) -> Vec<&'a Name> {
        let vars = statement.vars.iter().map(|(var, _)| var);
        match output.aggregator {
            Some(_) => vars.filter(|var| !self.is_kept(output, var)).collect(),
            None => vec![],
        }
    }

    fn is_kept(&self, output: &ScheduledOutput, var: &Name) -> bool {
        self.kept.contains(var) || output.nested.iter().any(|(_, other)| other == var)
    }

    /// The variables that an output reduces and this branch of it does not read, and those that it keeps and
    /// nothing of the statement reads.
    pub fn unread(
        &self,
        statement: &'a ScheduledStatement,
        output: &'a ScheduledOutput,
        branch: usize,
    ) -> [Vec<&'a Name>; 2] {
        let mut fields = Vec::new();
        if let Some(term) = output.body.terms().get(branch) {
            of_term(term, &mut fields);
        }
        let mut read = HashSet::new();
        for field in fields {
            let input = statement.input(&field.input);
            let input = input.expect("the type checker found it");
            read.extend(varies(statement, input, Some(&field.field)).unwrap_or_default());
        }
        let mut over = self.reduced(statement, output);
        over.retain(|var| !read.contains(var));
        let vars = statement.vars.iter().map(|(var, _)| var);
        let kept = vars.filter(|var| self.is_kept(output, var) && !self.read.contains(var));
        [over, kept.collect()]
    }

    /// What lists some variables, as few as there have to be.
    pub fn listing(&self, mut unread: Vec<&'a Name>) -> Vec<Listing<'a>> {
        let mut found = Vec::new();
        for (listing, vars) in &self.lists {
            let before = unread.len();
            unread.retain(|var| !vars.contains(var));
            if unread.len() < before {
                found.push(*listing);
            }
        }
        found
    }
}

/// The statement with its inputs in the order in which the lines have them. One that no line needs is an
/// error, and so is a subscript, since it would be computed and is not in the text.
pub(super) fn in_order(
    mut statement: ScheduledStatement,
) -> Result<ScheduledStatement, FrameError> {
    let mut reads = Reads::new(&statement);
    let vars = Vars::new(&statement, &reads.inputs);
    for Listing { input, field } in vars.listing {
        reads.add(&statement, &input.name, field);
    }
    for input in &statement.inputs {
        if reads.inputs.iter().all(|other| other.name != input.name) {
            return Err(FrameError::InputNotRead(input.name.clone()));
        }
        let mut roles = input.at.keys();
        if let Some(role) = roles.find(|role| !reads.roles.contains(&(&input.name, role))) {
            return Err(FrameError::SubscriptNotRead {
                input: input.name.clone(),
                role: role.clone(),
            });
        }
    }
    statement.inputs = reads.inputs.into_iter().cloned().collect();
    Ok(statement)
}
