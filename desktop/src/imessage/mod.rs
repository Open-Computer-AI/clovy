#![allow(dead_code)]
//! The iMessage connector in the Rust core: Apple Messages for Instinct, Fo and Boardy,
//! contract batches A and B: decoding, the links file, the SQLite reads, and the service and
//! routes that answer the window's `/api/messages`, `/api/target` and Full Disk Access
//! routes and the three agents' statuses. The core is the only iMessage path; Agent Hub no
//! longer reads Apple Messages.
//!
//! A port of the removed `agent-hub/messages_mac.py`; the contract is
//! `docs/architecture/ports/imessage.md`.

pub mod db;
pub mod decode;
pub mod error;
pub mod links;
pub mod routes;
pub mod service;
