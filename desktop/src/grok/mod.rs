//! The Grok connector in the Rust core (contract slices G1 to G7).
//!
//! Ports the Grok Bot client of grokbot-core 0.5.1 (MIT, Copyright (c) 2026 Nuncio) and
//! Agent Hub's Grok bridge. The core is Grok's only path; Agent Hub has no Grok.
//!
//! The Agent Hub files these modules name as their sources (`grok_nuncio.py`,
//! `bridge_worker.mjs` and the other `grok_*.mjs`) were removed once the port was
//! complete; they are in the history up to commit b3a21972.

pub mod accounts;
pub mod routes;
pub mod service;
pub mod transcript;
pub mod wire;
