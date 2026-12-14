//! The Grok connector in the Rust core (contract slices G1 to G7).
//!
//! Ports the Grok Bot client of grokbot-core 0.5.1 (MIT, Copyright (c) 2026 Nuncio) and
//! Agent Hub's Grok bridge. Turned on with `CLOVY_GROK_CORE=1`; otherwise Agent Hub serves
//! every Grok route as before.

pub mod accounts;
pub mod routes;
pub mod service;
pub mod transcript;
pub mod wire;
