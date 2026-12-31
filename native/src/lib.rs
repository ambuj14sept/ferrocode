//! The portable native core of the helper: what works the same on macOS,
//! Linux and Windows — a real shell in a pseudo-terminal, and the channel
//! between the helper and programs started in its terminals.
//!
//! The repository backend (the on-demand folder) is macOS-only for now and
//! lives in the helper crate; pieces move here as they become portable.
//! Nothing in here may grow a dependency on one platform: it must compile
//! and pass its tests on all three.

pub mod ipc;
pub mod random;
pub mod shell;
pub mod terminal;
