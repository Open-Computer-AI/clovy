#![allow(dead_code)]
//! The iMessage connector in the Rust core: Apple Messages for Instinct, Fo and Boardy,
//! contract batches A and B: decoding, the links file, the SQLite reads, and the service and
//! routes that answer the window's `/api/messages`, `/api/target` and Full Disk Access
//! routes and the three agents' statuses. Served only with `CLOVY_IMESSAGE_CORE=1`; Agent
//! Hub still answers them otherwise.
//!
//! A port of `agent-hub/messages_mac.py`; the contract is
//! `docs/architecture/ports/imessage.md`.

pub mod db;
pub mod decode;
pub mod error;
pub mod links;
pub mod routes;
pub mod service;
