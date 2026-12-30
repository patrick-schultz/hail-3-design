//! Test support: generators for property tests, for the suites of this and later crates.
//!
//! A generator is a function of [`Choices`], a finite list of numbers that it draws from. Values
//! that depend on each other, such as an expression over the fields of a generated frame, are then
//! ordinary code, and shrinking the list shrinks whatever was built from it.

pub mod choices;
pub mod exprs;
pub mod frames;
pub mod hail2;
pub mod ragged;
pub mod scheduled;
pub mod sparse;
pub mod stored;
pub mod values;

pub use choices::{Choices, generated};
