//! Tiers 0 and 1 of Hail 3: everything that builds no DataFusion plan and does no IO.
//!
//! The design is under `docs/` in this repository, with one page per module.

pub mod aggregators;
pub mod combine;
pub mod expr;
mod flat;
pub mod frames;
pub mod functions;
pub mod hail2;
pub mod layout;
pub mod model;
pub mod restrict;
pub mod schedule;
#[cfg(feature = "testing")]
pub mod testing;
mod text;
pub mod tiles;
pub mod types;

#[cfg(test)]
mod tests;
