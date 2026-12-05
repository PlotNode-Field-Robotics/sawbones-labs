//! # sawbones-mvp-host: PROVISIONAL
//!
//! **This crate is provisional, like the bench MVP it serves.**
//!
//! The bench MVP host (`saw-bench`): one process that owns the bench's
//! read-only instruments, polls them, cross-checks them, stamps trust tiers
//! and serves the results over MCP (T.R.I.A.G.E.) on `sawbones-mcp`'s server
//! loop. Low voltage, read only, ahead of P1, not the module standard: it
//! switches nothing on the thing under test and sends nothing on a serial
//! port except the meter's fixed SCPI questions.
//!
//! ## What is here
//!
//! - [`config`]: the operator's TOML file (instruments, poll periods,
//!   corroboration pairs named by source id, limits), validated strictly.
//! - [`host::Host`]: the poll loop. [`host::Host::tick`] reads the injected
//!   clock at the top to find the instruments that are due, services them,
//!   and reads it once more for the pair checks and the release of held
//!   readings (readings are stamped as they arrive, after the first read;
//!   #346), so a test drives it with a `ManualClock`. Each instrument's identity is pinned at its
//!   first identify; after a fault or a lost link the host drops the reader,
//!   opens a fresh one and re-identifies it, and an instrument whose health
//!   is `Faulted` or whose identity changed serves no readings until it
//!   identifies as the pinned instrument again. The host follows each
//!   reader's own health; see [`host`].
//! - Trust tiers: this host is the only place a `Reading` is made
//!   (`Reading::from_observation_host_only`). A lone instrument's value is
//!   `Unverified`. A value is `Measured` only when a pair the operator
//!   configured as the same node agrees through
//!   `sawbones_instrument::corroborate_fresh`, within the pair's tolerance,
//!   skew and age, and none of its pairs disagrees. Paired readings are held
//!   until their pairs are checked. A disagreement is kept and shown as a
//!   result of its own.
//! - Joints: [`host::Joint`], from each Pinecil's telemetry through
//!   `sawbones_pinecil::JointWatch`.
//! - Energy: [`host::Energy`] integrates each power meter's bus voltage and
//!   current with `sawbones_powerz::EnergyIntegrator`. Host-computed, never a
//!   device reading.
//! - [`host::Host::configure`]: changing the meter's own settings, classed
//!   by `ConfigEffect`. Instrument-only changes are made and logged; a change
//!   that applies a stimulus is refused (decision #311) unless the file sets
//!   `allow_stimulus = true`, and then logged with its effect.
//! - [`host::ReadingSink`]: where each reading goes once it is stamped.
//! - [`outbox::OutboxSink`]: the reading sink that writes the export
//!   outbox (`saw-obs/1`) in the state directory, through a change filter.
//! - [`store::ReadingStore`]: the persistent store for readings: every reading the
//!   host releases, appended to segment files in the state directory with a
//!   version per series, bounded, crash-safe, and read back by series, time
//!   range and downsampled buckets. [`host::ReadingRecorder`] is how the host
//!   feeds it; the daemon wires it in `daemon::real_host`.
//! - [`tools::Bench`]: the MCP backend. Eleven tools:
//!   `orient`, `inventory`, `describe`, `read`, `crosscheck`,
//!   `energy`, `joints`, `session_query`, `explain` ([`explain`]: why, and
//!   where from; the chain behind a handle, a source or a refusal code),
//!   `render`, `wait_for` and `plan` ([`plan_tool`]: the answer across a
//!   whole list of changes before anything moves; it changes nothing). All
//!   are read class by name; `describe` alone is annotated
//!   `readOnlyHint: false`.
//! - [`changes`]: the bench-wide change log behind `orient`'s cursor (and the
//!   wait tools): fed only by the host's own observation, never by a read.
//! - [`wait`]: `wait_for`, a numeric condition on an instrument channel with
//!   a timeout, driven so that the bench thread never waits.
//! - [`shape`]: what the v1 result shape needs besides the envelope: how a
//!   number is written, the content hash that stamps a stored set of readings
//!   and the version tokens (with the ledger seam for the persistent store).
//! - [`readers`]: every reader construction and every channel and unit name
//!   the host relies on, in one module. Real mode opens ports only through
//!   `sawbones-serial` (`Port` for the meter, `ListenPort` for the radar).
//! - [`taps`]: the listen-only serial tap as an instrument (#337). It records
//!   to a file in the state directory and serves counters only: what a tap
//!   hears never reaches a reply, a log line or the outbox. The passive
//!   network checks (`sawbones-netcheck`, through [`readers::netcheck`]) are
//!   served too; their acting checks and `sawbones-solar-assistant` are
//!   libraries only.
//! - [`sim::SimWorld`]: the simulated bench behind `saw-bench --sim`.
//!
//! ## What is not here
//!
//! - **An MCP tool for meter changes.** Changing the meter's function is not
//!   a pure read, so the naming rule puts it in an invoke class
//!   (`invoke_safe` for an instrument-only change, a higher class for a
//!   stimulus), and the bench MVP keeps the build-time guard that registers
//!   the read class only. The logic and its tests are behind
//!   [`host::Host::configure`]; the tool waits for #272.
//! - Transport authentication (#211): anything that can start the process or
//!   reach its stdio can read the bench.
//! - Serial sending, and the acting network checks (later tools; they need
//!   typed consent and stay out of the tool list and out of the file).
//!
//! ## Unverified
//!
//! Nothing here has run against real hardware (it arrives 8 to 12 December
//! 2026). The readers' own "to verify" lists apply. On the host side: that
//! re-opening a meter port after a hang-up finds the same device, that the
//! default poll periods suit each real instrument, and that the sim's pair
//! tolerances are sensible for the real meter and power meter.

#![forbid(unsafe_code)]

pub mod budget;
pub mod canonical;
pub mod changes;
pub mod chart;
pub mod config;
pub mod config_sig;
pub mod daemon;
pub mod daemon_config;
pub mod epoch;
pub mod explain;
pub mod frame;
pub mod front;
pub mod handles;
pub mod host;
pub mod invoke;
pub mod jobs;
pub mod journal;
pub mod latch;
pub mod operator;
pub mod outbox;
pub mod peer;
pub mod plan;
pub mod plan_tool;
pub mod readers;
pub mod receipt;
pub mod render;
pub mod shape;
pub mod sim;
pub mod sim_links;
pub mod slots;
pub mod store;
pub mod taps;
pub mod tools;
pub mod wait;

pub use host::{Host, ReadingSink};
pub use tools::{Bench, INSTRUCTIONS, SERVER_NAME, TOOLS};
