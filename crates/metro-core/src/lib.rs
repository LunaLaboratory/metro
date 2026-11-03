#![forbid(unsafe_code)]

//! Core repository logic for metro.
//!
//! v0.1 implementation order: repository init, ref, index, commit pipeline,
//! then read operations.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod config;
pub mod error;
pub mod fsck;
pub mod index;
pub mod recovery;
pub mod refs;
pub mod repository;
pub mod tree;

pub use error::CoreError;
pub use fsck::{FsckIssue, FsckReport};
pub use index::{Index, IndexEntry};
pub use refs::Ref;
pub use repository::Repository;
