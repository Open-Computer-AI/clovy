//! The Fo connector in the Rust core: Fo through your Fo account (Wajo), contract batches
//! A and B. A port of Agent Hub's `wajo_fo.py` and its Fo routes, behind
//! `CLOVY_FO_CORE=1`; Agent Hub then runs with `--no-fo`. The iMessage Fo (`fo`) stays in
//! Agent Hub.

pub mod accounts;
#[cfg(test)]
pub mod fake;
pub mod routes;
pub mod service;
pub mod wire;
