//! Platform-independent logic for ferrocode.
//!
//! Nothing in this crate touches the browser, so it is unit-tested natively
//! with `cargo test -p ferrocode-core`.

pub mod changes;
pub mod git;
pub mod protocol;
pub mod repo_ref;
pub mod route;
pub mod search;
pub mod terminal_view;
pub mod theme;
pub mod tree;
