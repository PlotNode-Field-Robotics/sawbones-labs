//! Limits and spawn settings.

use std::path::PathBuf;
use std::time::Duration;

use sawbones_driver_protocol::MAX_FRAME_BYTES;

/// Every bound on what a driver may cost.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Largest frame accepted from the driver. Never above the protocol's
    /// 64 KiB.
    pub max_frame_bytes: usize,
    /// Frames waiting to be written to the driver. Beyond this, link data is
    /// dropped and counted, and a request fails.
    pub out_queue: usize,
    /// Unsolicited frames kept waiting for the host. Beyond this they are
    /// dropped and counted.
    pub inbox_events: usize,
    /// Frames of any kind kept waiting. Beyond this the driver is faulted.
    pub inbox_hard: usize,
    /// Token bucket: unsolicited frames per second.
    pub rate_per_sec: u32,
    /// Token bucket: burst size.
    pub rate_burst: u32,
    /// Subscribed observations kept for the next poll.
    pub pending_observations: usize,
    /// Lines of the driver's stderr kept.
    pub log_lines: usize,
    /// Bytes kept of each log or stderr line.
    pub log_line_bytes: usize,
    /// Deadline for each start-up step (`hello`, `describe`, `probe`, `open`).
    pub startup_deadline: Duration,
    /// Deadline for `read`, `invoke` and `health`.
    pub request_deadline: Duration,
    /// Deadline for `close`, then the process is killed.
    pub close_deadline: Duration,
    /// First wait before a restart. Doubles on each failure.
    pub restart_floor: Duration,
    /// Longest wait before a restart.
    pub restart_cap: Duration,
    /// Whether to require the second seccomp filter after `hello`.
    pub require_stage2: bool,
}

impl Default for Limits {
    /// The reopen back-off is today's host loop's (1 s doubling to 30 s).
    fn default() -> Self {
        Self {
            max_frame_bytes: MAX_FRAME_BYTES,
            out_queue: 64,
            inbox_events: 128,
            inbox_hard: 512,
            rate_per_sec: 200,
            rate_burst: 64,
            pending_observations: 256,
            log_lines: 64,
            log_line_bytes: 512,
            startup_deadline: Duration::from_secs(5),
            request_deadline: Duration::from_secs(2),
            close_deadline: Duration::from_secs(1),
            restart_floor: Duration::from_millis(1_000),
            restart_cap: Duration::from_millis(30_000),
            require_stage2: true,
        }
    }
}

/// How to start a driver process.
#[derive(Debug, Clone)]
pub struct SpawnSpec {
    /// The `saw-driver-launch` binary.
    pub launcher: PathBuf,
    /// The driver's working directory: an empty directory the daemon made.
    pub work_dir: PathBuf,
    /// Arguments for the driver (not secrets; the environment is empty).
    pub args: Vec<String>,
}
