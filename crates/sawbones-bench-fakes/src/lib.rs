//! # sawbones-bench-fakes: TEST ONLY
//!
//! Device fakes for the bench MVP at the operating-system level, with fault
//! injection (issue #335).
//!
//! **The fakes are built from the same unverified vendor documents as the
//! readers, so they are test doubles, not evidence of how the real devices
//! behave.**
//!
//! `saw-bench --sim` runs the real readers against in-process stand-ins.
//! This crate goes one level lower: [`FakeBench`] creates, under one
//! directory, real pseudo-terminals for the serial instruments, the fake
//! `/sys`, `/proc` and IIO trees the host's own simulator builds, and a
//! `bench.toml` that `saw-bench --config` runs against. The real
//! `sawbones-serial` open path (symbolic links resolved, character-device
//! check, `flock`, `TIOCEXCL`, `/proc` holder scan, raw termios) and the real
//! readers run unchanged. [`Fault`] then makes a device misbehave.
//!
//! See `README.md` for what is faked at which level and what each fault does.
//! This crate is not a dependency of any shipping crate and sends nothing on
//! any serial port: the fake meter only answers, and the radar is only
//! listened to.

#![cfg(target_os = "linux")]
#![forbid(unsafe_code)]

mod fault;
mod pty;
mod tree;

pub use fault::{parse_function, Device};
pub use fault::{Fault, FaultError};
pub use tree::{
    config_text, is_allowed_instrument_only_line, FakeBench, Options, ALLOWED_METER_QUERIES,
    ALLOWED_METER_SET_LINES,
};
