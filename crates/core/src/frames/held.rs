//! Calls whose numbers are coordinates of a dimension.
//!
//! A call is a list of up to two numbers. A frame can know that those of a field are coordinates of a
//! dimension, such as the alleles of the row, and then [`Frame::elements`] gives an index field into it.
//! What a field holds is beside its type, since the values are the same.
//!
//! A statement carries it through the expressions that give one of the calls they are given, and finds the
//! parents as it does for an index field. A literal takes the dimension of the calls that it is used with.
//!
//! Not built yet: any other value that holds coordinates, such as an array of them; one inside a struct.

use std::collections::{BTreeMap, BTreeSet};

use super::header::{moved, only_over};
use super::{Branch, Cell, Dimension, Frame, FrameError, Header, Parents, Place};
use crate::expr::{FieldRef, TypedExpr, TypedKind};
use crate::types::{HailType, Name};

/// The function that gives the numbers of a call another meaning.
const RENUMBERS: &str = "lgt_to_gt";

/// What the numbers in the calls of a field are coordinates of, and where its parents are. A variable in a
/// place is a role of the frame, or a variable of the statement that reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Held {
    pub into: Dimension,
    pub under: Parents,
}

/// What is known of the numbers in the value of an expression.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Numbers {
    /// It is not a call.
    None,
    /// It is a literal, which can be used with any call.
    Any,
    /// It is a call that does not say.
    Unknown,
    Of(Held),
}

impl Numbers {
    pub fn held(self) -> Option<Held> {
        match self {
            Numbers::Of(held) => Some(held),
            Numbers::None | Numbers::Any | Numbers::Unknown => None,
        }
    }

    /// Those of two values that are used as one.
    pub fn with(self, other: Numbers) -> Result<Numbers, FrameError> {
        match (self, other) {
            (Numbers::None | Numbers::Any, numbers) | (numbers, Numbers::None | Numbers::Any) => {
                Ok(numbers)
            }
            (first, other) if first == other => Ok(first),
            (first, other) => Err(FrameError::CallsDiffer(first.words(), other.words())),
        }
    }

    fn words(&self) -> String {
        let Numbers::Of(Held { into, under }) = self else {
            return "no dimension".into();
        };
        let under: Vec<String> = under.values().map(ToString::to_string).collect();
        match &under[..] {
            [] => into.label().to_string(),
            _ => format!("{} of {}", into.label(), under.join(", ")),
        }
    }

    /// Those of an expression, where `field` is what a field holds.
    pub fn of(
        expr: &TypedExpr,
        field: &dyn Fn(&FieldRef) -> Option<Held>,
    ) -> Result<Numbers, FrameError> {
        let is_call = *expr.ty() == HailType::Call;
        let agreed = expr
            .kind()
            .children()
            .try_fold(Numbers::None, |all, child| {
                all.with(Numbers::of(child, field)?)
            })?;
        Ok(match expr.kind() {
            TypedKind::Struct(_) if agreed.clone().held().is_some() => {
                return Err(FrameError::HeldInStruct);
            }
            TypedKind::Apply(function, _) if function.name == RENUMBERS => {
                agreed.with(Numbers::Unknown)?
            }
            _ if !is_call => Numbers::None,
            TypedKind::Literal(_) => Numbers::Any,
            TypedKind::Field(read) => field(read).map_or(Numbers::Unknown, Numbers::Of),
            TypedKind::Apply(..) | TypedKind::If(..) => match agreed {
                Numbers::None => Numbers::Unknown,
                agreed => agreed,
            },
            TypedKind::Struct(_) | TypedKind::GetField(..) => Numbers::Unknown,
        })
    }
}

impl Frame {
    /// What the calls of a field hold, if the frame knows. A variable is a role of this frame.
    pub(crate) fn held(&self, field: &Name) -> Option<Held> {
        if let Some(held) = self.0.held.get(field) {
            return Some(held.clone());
        }
        // It may be one of those that a constructor carries.
        let (of, index) = (self.given()?, self.own_index()?);
        if field == index {
            return None;
        }
        let held = of.held(field)?;
        if self.made_from().is_none() {
            return Some(held);
        }
        let through = |role: &Name| {
            Place::Through(
                Cell::alone(self, Place::Var(role.clone())).into(),
                index.clone(),
            )
        };
        Some(Held {
            under: moved(&held.under, &through),
            ..held
        })
    }

    /// What calls over a header hold if they count what this frame lists: it has one role over a dimension
    /// that the header does not have.
    pub(super) fn counted_from(&self, header: &Header) -> Result<Held, FrameError> {
        let not_one = || FrameError::NotOneToCount(self.to_string());
        let mut at: BTreeMap<&Name, &Name> = BTreeMap::new();
        let mut new = None;
        for (role, over) in self.roles() {
            let same = header.roles.get_key_value(role);
            let same = same.filter(|(_, other)| *other == over);
            match same
                .map(|(own, _)| own)
                .or_else(|| only_over(&header.roles, over))
            {
                Some(own) => _ = at.insert(role, own),
                None if new.is_none() => new = Some((role, over)),
                None => return Err(not_one()),
            }
        }
        let (counted, into) = new.ok_or_else(not_one)?;
        if into.domain().is_some() {
            return Err(FrameError::AtEachPoint(into.label().clone()));
        }
        let distinct: BTreeSet<&&Name> = at.values().collect();
        let needs = |role: &&&Name| self.header().needs(role, counted);
        if distinct.len() != at.len() || at.keys().any(|role| needs(&role)) {
            return Err(not_one());
        }
        let place = |role: &Name| Place::Var(at[role].clone());
        for (role, own) in &at {
            let nothing = Parents::new();
            let [here, there] = [self.header(), header].map(|header| &header.under);
            let expected = moved(here.get(*role).unwrap_or(&nothing), &place);
            if *there.get(*own).unwrap_or(&nothing) != expected {
                return Err(not_one());
            }
        }
        let under = self.header().under.get(counted);
        Ok(Held {
            into: into.clone(),
            under: under.map_or_else(Parents::new, |under| moved(under, &place)),
        })
    }
}

impl<E> Branch<E> {
    /// What a field of an input holds, where a variable is one of this branch.
    pub(crate) fn held(&self, field: &FieldRef) -> Option<Held> {
        let held = self.input(&field.input).ok()?.frame.held(&field.field)?;
        let cell = Cell::of(self, &field.input);
        Some(Held {
            under: moved(&held.under, &|role| cell.at[role].clone()),
            ..held
        })
    }
}
