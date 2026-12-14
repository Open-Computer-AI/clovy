//! The Fo connector in the Rust core: Fo through your Fo account (Wajo), contract batches
//! A and B. The core is the only path for Fo's account chats; the iMessage Fo (`fo`) stays
//! in Agent Hub.
//!
//! A port of Agent Hub's Wajo Fo bridge and its Fo routes, which were removed once the
//! port was complete; they are in the history up to commit 3beca196.

pub mod accounts;
#[cfg(test)]
pub mod fake;
pub mod routes;
pub mod service;
pub mod wire;
