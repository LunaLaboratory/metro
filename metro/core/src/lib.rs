//! Core library for metro.
//!
//! v0.1 scaffold. The implementation order is:
//! object storage, line management, index, then transaction / recovery.

#![forbid(unsafe_code)]

pub mod application;
pub mod domain;
pub mod infrastructure;
pub mod ports;

/// Crate version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
