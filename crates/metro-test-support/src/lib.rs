#![forbid(unsafe_code)]

//! Crash/failure test support.
//!
//! This crate is a dev-dependency only. The crash hook must never be linked
//! into the production `metro` binary.

/// Returns whether the `METRO_TEST_CRASH_AT` hook is compiled in.
pub const fn crash_hook_available() -> bool {
    cfg!(debug_assertions)
}
