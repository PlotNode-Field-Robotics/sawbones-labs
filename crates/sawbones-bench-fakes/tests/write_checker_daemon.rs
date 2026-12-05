//! The write checker again, through the daemon and a front end.
//!
//! This file includes `write_checker.rs` unchanged; the rig in `common`
//! recognises this test binary by its name and starts `saw-bench daemon` on
//! the fake bench, speaking MCP to it through `saw-bench front`. So the
//! checker judges the path the brain will run, not only the single-process
//! development mode.

#![cfg(target_os = "linux")]

#[path = "write_checker.rs"]
mod write_checker;
