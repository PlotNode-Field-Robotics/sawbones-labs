//! # sawbones-netcheck: PROVISIONAL
//!
//! Network, cable and Wi-Fi checks for the bench MVP
//! (`docs/bench-mvp-capabilities.md`, sections 4 and 8). Each check wraps an
//! existing Linux tool: a fixed, typed command line plus a pure parser over the
//! output the tool printed.
//!
//! **Status.** Written from the tools' own source and manuals. **Nothing here
//! has been run against real hardware or a real tool.** Every fixture is
//! synthetic. Each module lists the facts it takes from a primary source (with
//! the URL) and the facts that are to verify on arrival day.
//!
//! ## The checks
//!
//! | Module | Tool | Does | Touches the network |
//! | --- | --- | --- | --- |
//! | [`cable`] | `ethtool --json --cable-test` | per-pair result and fault distance | **yes**: takes the link down while it runs |
//! | [`link`] | `/sys/class/net/<if>/` | speed, duplex, carrier, operstate | no |
//! | [`counters`] | `ethtool -S` | driver counters and deltas | no |
//! | [`iperf`] | `iperf3 --json -c` | throughput, retransmits, loss, jitter | **yes**: bulk traffic |
//! | [`wifi`] | `iw dev <if> scan dump/passive/(active)` | survey: frequency, channel, signal, SSID | `Active` transmits; the others do not |
//! | [`wifi`] | `iw list` | whether an adapter lists `monitor` | no |
//!
//! [`NetCheck`] ties them to the [`sawbones_instrument::Instrument`] contract.
//! Its `poll` takes only the passive reads (link state and counters). The active
//! checks are explicit methods the host calls on purpose, and each takes a
//! typed [`Disruption`] that names its effect and is checked against the
//! command (see [`consent`]).
//!
//! ## How this fits the toolkit design (`docs/toolkit/README.md`)
//!
//! The plan (issue #250) wraps each tool: a sandboxed launcher runs it, a typed
//! adapter owns the arguments, limits and parsing, and a sandboxed parser child
//! turns the bytes into rows. This crate is the **typed adapter half** and
//! nothing more.
//!
//! Implemented here:
//!
//! - **Typed argument slots, no free text, no shell** (README section 2, step 3;
//!   the `[operation.argv]` slots of the manifest in #255): [`Interface`],
//!   [`Target`], [`Port`], [`TestSeconds`], [`UdpMbit`] and fixed tokens.
//! - **Parsers as pure functions of bounded bytes**, with outside text kept as
//!   [`sawbones_reading::WorldText`] and capped (README section 6, "Outside
//!   text is fenced"), and hostile-input tests. These are the parsers #254 will
//!   run in a child process.
//! - **Differential-oracle shaped fixtures**: each parser's fixtures follow the
//!   tool's source. No recorded real output exists yet.
//! - **A small runner** ([`ProcessRunner`]): absolute-path allow-list, cleared
//!   environment, output cap, deadline. This is a stand-in for the launcher.
//!
//! Left for the other issues:
//!
//! - **The sandboxed launcher** (#253): systemd unit, seccomp, cgroup caps,
//!   unprivileged user, private network namespace, per-architecture binary
//!   hash check at every launch. [`ProcessRunner`] has none of these; the
//!   launcher replaces it behind [`CommandRunner`].
//! - **The parser sandbox** (#254): the parsers here run in the caller's
//!   process. They have no `unsafe` and bounded inputs, but no process wall.
//!   No fuzz target exists yet for them.
//! - **The adapter manifest and admission** (#255): no TOML manifest, no hash
//!   pinning, no class floors. Which hazard class each operation takes is the
//!   host's call; [`Disruption::effect`] and the notes in each module give it
//!   the facts.
//! - **Scope enforcement** (README section 7): whether a [`Target`] is one of
//!   the owner's hosts, and whether an interface is the one leased, is checked
//!   by C.O.R.T.E.X. before a command is built. This crate checks shape only.
//! - **The capture record, the summary card and the taint latch**: the host
//!   side. Observations leave here with no trust tier; outside text leaves as
//!   `WorldText`.
//! - **First-adapter conformance** (#258): these are not among its eight
//!   adapters, and no malformed corpus or differential run against real
//!   `ethtool`, `iperf3` or `iw` exists.
//!
//! ## Rules this crate keeps
//!
//! No `unsafe`, no shell, no float in anything serialised (iperf3's numbers are
//! carried as their own JSON text, see [`iperf`]), time only from the injected
//! [`sawbones_instrument::Clock`], no `Reading` ever built here, and no tool
//! output in any error's `Display`.

#![forbid(unsafe_code)]

pub mod args;
pub mod cable;
pub mod consent;
pub mod counters;
mod decimal;
pub mod error;
pub mod iperf;
pub mod link;
mod netcheck;
mod observe;
pub mod runner;
pub mod wifi;

pub use args::{ArgError, Interface, Port, Target, TestSeconds, UdpMbit};
pub use consent::{ConsentError, Disruption, DisruptionEffect};
pub use error::CheckError;
pub use netcheck::{Checked, NetCheck};
pub use runner::{
    CommandLine, CommandRunner, Exit, PathNotAbsolute, ProcessRunner, Program, RunError, RunLimits,
    RunOutput, ScriptedRunner,
};
