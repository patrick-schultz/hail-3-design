//! Tiers 2 and 3 of Hail 3: building DataFusion plans from scheduled frames, and running them.
//!
//! The design is under `docs/` in this repository, with one page per module.

pub mod df_ext;
pub mod distributed;
pub mod engine;
pub mod lower;
mod primitives;
pub mod storage;

#[cfg(test)]
mod tests;
