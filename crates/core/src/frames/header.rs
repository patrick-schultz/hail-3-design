//! The header of a frame: its roles, and where the parents of each ragged one are.
//!
//! A ragged dimension has a header of its own, which holds its parents. A frame that has one says where in
//! its own header each parent is: at another role, or where an index field at other roles points. So `[row1,
//! allele(R1.up)]` has the alleles of the row that a filtered row came from.
//!
//! Two parents are the same if they have one normal form, with copies of index fields taken out. Two that
//! only the data make equal are not.

use std::collections::BTreeMap;

use super::{
    Body, Branch, Cell, Dimension, FieldType, Frame, FrameError, FrameKind, Place, Subscript,
};
use crate::types::Name;

/// Where the parents of a coordinate are, by the name that its dimension has for each. There are none for a
/// dimension that is not ragged.
pub(crate) type Parents = BTreeMap<Name, Place>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Header {
    pub roles: BTreeMap<Name, Dimension>,
    /// For each ragged role, its parents. A variable in a place is a role of this header.
    pub under: BTreeMap<Name, Parents>,
}

impl Header {
    /// One role, over a dimension that is not ragged.
    pub fn alone(role: &Name, dimension: Dimension) -> Header {
        Header {
            roles: [(role.clone(), dimension)].into(),
            under: BTreeMap::new(),
        }
    }

    /// Some roles, where each parent is at the role of its name, or else at the only one over its
    /// dimension.
    pub fn direct(roles: BTreeMap<Name, Dimension>) -> Result<Header, FrameError> {
        let mut under = BTreeMap::new();
        for (role, dimension) in &roles {
            let mut parents = Parents::new();
            for (name, over) in dimension.parents() {
                let same = roles.get(name).filter(|other| *other == over);
                let at = same.map(|_| name).or_else(|| only_over(&roles, over));
                let Some(at) = at else {
                    return Err(FrameError::NoParent {
                        role: role.clone(),
                        parent: over.label().clone(),
                    });
                };
                parents.insert(name.clone(), Place::Var(at.clone()));
            }
            if !parents.is_empty() {
                under.insert(role.clone(), parents);
            }
        }
        // A parent that is ragged itself has to be under the same ones.
        for (role, parents) in &under {
            for (name, theirs) in &roles[role].header().under {
                let Place::Var(at) = &parents[name] else {
                    unreachable!("they are all roles")
                };
                if under[at] != moved(theirs, &|name| parents[name].clone()) {
                    return Err(FrameError::NoParent {
                        role: role.clone(),
                        parent: at.clone(),
                    });
                }
            }
        }
        Ok(Header { roles, under })
    }

    /// The roles in the order of their names, but each after those that its parents are at.
    pub fn in_order(&self) -> Vec<&Name> {
        // Most have nothing to put in order.
        let (ragged, mut order): (Vec<&Name>, Vec<&Name>) =
            (self.roles.keys()).partition(|role| self.under.contains_key(*role));
        order.extend(after_needed(ragged, |role, other| self.needs(role, other)));
        order
    }

    /// Whether a parent of the first role is found from the second.
    pub fn needs(&self, role: &Name, other: &Name) -> bool {
        let mut parents = self.under.get(role).into_iter().flat_map(Parents::values);
        parents.any(|place| place.vars().contains(&other))
    }
}

/// The only role over a dimension.
pub(super) fn only_over<'a>(
    roles: &'a BTreeMap<Name, Dimension>,
    over: &Dimension,
) -> Option<&'a Name> {
    let mut same = roles.iter().filter(|(_, other)| *other == over);
    match (same.next(), same.next()) {
        (Some((role, _)), None) => Some(role),
        _ => None,
    }
}

/// The same items in their order, but each after those that it needs. Those that need each other stay
/// where they are, for the type checker to find.
pub(super) fn after_needed<T>(mut items: Vec<T>, needs: impl Fn(&T, &T) -> bool) -> Vec<T> {
    let mut sorted = Vec::new();
    while !items.is_empty() {
        let is_free = |item: &T| !items.iter().any(|other| needs(item, other));
        let next = items.iter().position(is_free).unwrap_or(0);
        sorted.push(items.remove(next));
    }
    sorted
}

/// The same parents with a place for each variable, in their normal form.
pub(super) fn moved(parents: &Parents, var: &dyn Fn(&Name) -> Place) -> Parents {
    let parents = parents.iter();
    parents
        .map(|(name, place)| (name.clone(), place.substitute(var).source()))
        .collect()
}

impl Cell {
    /// Where the parents of one of its roles are.
    fn under(&self, role: &Name) -> Parents {
        let parents = self.frame.header().under.get(role);
        parents.map_or_else(Parents::new, |parents| {
            moved(parents, &|role| self.at[role].clone())
        })
    }
}

impl Frame {
    /// Under which parents the coordinates in an index field are. A variable is a role of this frame.
    pub(crate) fn lands_under(&self, field: &Name) -> Parents {
        match self.field(field) {
            Some(FieldType::Index(ty)) if ty.into.is_ragged() => {}
            _ => return Parents::new(),
        }
        let statement = match self.kind() {
            FrameKind::Index(statement) => statement,
            FrameKind::Elements { of, field } => {
                let held = of.held(field);
                return held.expect("only a call has elements that point").under;
            }
            FrameKind::Lookup { of, .. } => return of.lands_under(field),
            // A constructor that makes a dimension is given a frame over one, which cannot have such a field:
            // the coordinates in it come from a variable over the ragged dimension, and that is kept.
            _ => unreachable!("no other frame has an index field into a ragged dimension"),
        };
        let place = statement.outputs.iter().position(|(name, _)| name == field);
        let branch = &statement.branches[0];
        let Some(Body::Index(at)) = place.map(|i| &branch.values[i]) else {
            unreachable!("a statement makes its index fields")
        };
        let parents = branch.kept_parents(field, at);
        parents.expect("the type checker found them")
    }
}

impl<E> Branch<E> {
    /// Where the parents of a subscript's coordinate are. A variable has those of the first place where
    /// it is read.
    pub(crate) fn parents(&self, subscript: &Subscript) -> Parents {
        match subscript {
            Subscript::Var(var) => {
                let mut read = self.inputs.iter().flat_map(|input| {
                    let at = input.at.iter();
                    at.map(move |(role, at)| (input, role, at))
                });
                let first = read.find(|(_, _, at)| **at == Subscript::Var(var.clone()));
                first.map_or_else(Parents::new, |(input, role, _)| {
                    match input.frame.header().under.contains_key(role) {
                        true => Cell::of(self, &input.name).under(role),
                        false => Parents::new(),
                    }
                })
            }
            Subscript::Through(field) => {
                let frame = self.input(&field.input).map(|input| &input.frame);
                let parents =
                    frame.map_or_else(|_| Parents::new(), |f| f.lands_under(&field.field));
                if parents.is_empty() {
                    return parents;
                }
                let cell = Cell::of(self, &field.input);
                moved(&parents, &|role| cell.at[role].clone())
            }
        }
    }

    /// The same in the header that the branch writes to, where it is for the field or role `kept`.
    pub(super) fn kept_parents(
        &self,
        kept: &Name,
        subscript: &Subscript,
    ) -> Result<Parents, FrameError> {
        self.kept(kept, self.dimension(subscript)?, self.parents(subscript))
    }

    /// Parents of a dimension in the header that the branch writes to.
    pub(super) fn kept(
        &self,
        kept: &Name,
        over: &Dimension,
        parents: Parents,
    ) -> Result<Parents, FrameError> {
        if parents.is_empty() {
            return Ok(parents);
        }
        let to = self.to.iter();
        let to: Vec<(&Name, Place)> = to
            .map(|(role, at)| (role, Place::of(self, at).source()))
            .collect();
        let parents = parents.into_iter().map(|(name, place)| {
            let Some(written) = written(&place, &to) else {
                return Err(FrameError::ParentNotKept {
                    kept: kept.clone(),
                    parent: over.parents()[&name].label().clone(),
                });
            };
            Ok((name, written))
        });
        parents.collect()
    }

    /// The header that the branch writes to.
    pub(super) fn header(&self) -> Result<Header, FrameError> {
        let mut header = Header::default();
        for (role, at) in &self.to {
            let parents = self.kept_parents(role, at)?;
            if !parents.is_empty() {
                header.under.insert(role.clone(), parents);
            }
            let over = self.dimension(at)?.clone();
            header.roles.insert(role.clone(), over);
        }
        Ok(header)
    }

    /// Whether every coordinate is under the parents that are read with it, and each variable comes after
    /// those that say what it ranges over.
    pub(super) fn check_parents(&self) -> Result<(), FrameError> {
        for input in &self.inputs {
            for role in input.frame.header().under.keys() {
                let expected = Cell::of(self, &input.name).under(role);
                let found = self.parents(&input.at[role]);
                let mut pairs = expected.iter().zip(found.values());
                if let Some(((_, expected), found)) =
                    pairs.find(|((_, place), found)| place != found)
                {
                    return Err(FrameError::WrongParent {
                        subscript: input.at[role].to_string(),
                        input: input.name.clone(),
                        role: role.clone(),
                        expected: expected.to_string(),
                        found: found.to_string(),
                    });
                }
            }
        }
        for (i, (var, over)) in self.vars.iter().enumerate() {
            if !over.is_ragged() {
                continue;
            }
            for place in self.parents(&Subscript::Var(var.clone())).values() {
                let is_before = |other: &&Name| self.vars[..i].iter().any(|(var, _)| var == *other);
                if let Some(parent) = place.vars().into_iter().find(|var| !is_before(var)) {
                    return Err(FrameError::BeforeItsParent {
                        var: var.clone(),
                        parent: parent.clone(),
                    });
                }
            }
        }
        Ok(())
    }
}

/// A place in terms of the roles that are written at some places, if they decide it.
fn written(place: &Place, to: &[(&Name, Place)]) -> Option<Place> {
    if let Some((role, _)) = to.iter().find(|(_, at)| at == place) {
        return Some(Place::Var((*role).clone()));
    }
    let Place::Through(cell, field) = place else {
        return None;
    };
    let at = cell.at.iter();
    let at = at.map(|(role, at)| Some((role.clone(), written(at, to)?)));
    let cell = Cell {
        frame: cell.frame.clone(),
        at: at.collect::<Option<_>>()?,
    };
    Some(Place::Through(cell.into(), field.clone()))
}
