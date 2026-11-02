#![forbid(unsafe_code)]

//! Object storage for metro.
//!
//! v0.1 implementation is the next step after `metro-format`. It will own
//! compression, atomic writes, fsync, and the single-writer repository lock.

pub const STORAGE_LAYOUT_VERSION: u32 = 1;
