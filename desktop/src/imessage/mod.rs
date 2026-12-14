#![allow(dead_code)]
//! The iMessage connector in the Rust core: Apple Messages for Instinct, Fo and Boardy,
//! contract batch A (decoding, the links file, the SQLite reads). Nothing here is served
//! yet; Agent Hub still answers every iMessage route until batch B claims them.
//!
//! A port of `agent-hub/messages_mac.py`; the contract is
//! `docs/architecture/ports/imessage.md`.

pub mod db;
pub mod decode;
pub mod error;
pub mod links;
