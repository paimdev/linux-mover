//! Domain logic for the Linux install migration tool: disk/btrfs discovery,
//! migration planning, and the dry-run/real step execution engine.
//! No UI concerns live here — both `mover-cli` and `mover-gui` depend on this crate.

pub mod discovery;
pub mod model;
pub mod plan;
