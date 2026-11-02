#![forbid(unsafe_code)]

//! Core repository logic for metro.
//!
//! v0.1 implementation order: repository init, ref, index, commit pipeline,
//! then read operations.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod recovery;
