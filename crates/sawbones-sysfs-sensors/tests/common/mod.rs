//! Fake sysfs trees. Everything here is synthetic: directory names and
//! values are made up and no real device is involved.
#![allow(dead_code, missing_docs)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use sawbones_instrument::sysfs::SysfsDir;
use sawbones_instrument::{Clock, ManualClock};
use sawbones_reading::{Observation, UtcNanos};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A temporary directory removed on drop, with a unique name.
pub struct Tree(PathBuf);

impl Tree {
    pub fn new(tag: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "sawbones-sysfs-sensors-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    pub fn root(&self) -> &Path {
        &self.0
    }

    /// Creates `sub` (a relative directory) and returns it.
    pub fn dir(&self, sub: &str) -> SysfsDir {
        let p = self.0.join(sub);
        fs::create_dir_all(&p).unwrap();
        SysfsDir::new(p)
    }

    /// Writes `contents` to `sub/file`, creating `sub`.
    pub fn write(&self, sub: &str, file: &str, contents: impl AsRef<[u8]>) {
        let d = self.dir(sub);
        fs::write(d.path().join(file), contents).unwrap();
    }

    /// Makes `sub/file` a directory: reading it fails the way a dead device's
    /// attribute does (a read error, not a missing file).
    pub fn make_unreadable(&self, sub: &str, file: &str) {
        let d = self.dir(sub);
        let p = d.path().join(file);
        let _ = fs::remove_file(&p);
        fs::create_dir_all(p).unwrap();
    }

    pub fn remove(&self, sub: &str, file: &str) {
        let p = self.0.join(sub).join(file);
        if p.is_dir() {
            fs::remove_dir_all(p).unwrap();
        } else {
            fs::remove_file(p).unwrap();
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub const T0_NANOS: i64 = 1_800_000_000_000_000_000;

pub fn clock() -> Arc<ManualClock> {
    Arc::new(ManualClock::new(UtcNanos::from_unix_nanos(T0_NANOS)))
}

pub fn dyn_clock(c: &Arc<ManualClock>) -> Arc<dyn Clock> {
    c.clone()
}

/// The value text of the observation for `quantity`.
pub fn value<'a>(obs: &'a [Observation], quantity: &str) -> &'a str {
    obs.iter()
        .find(|o| o.quantity.as_str() == quantity)
        .unwrap_or_else(|| panic!("no {quantity} in {obs:?}"))
        .value
        .text()
}

pub fn quantities(obs: &[Observation]) -> Vec<&str> {
    obs.iter().map(|o| o.quantity.as_str()).collect()
}

pub fn sources(obs: &[Observation]) -> Vec<&str> {
    obs.iter().map(|o| o.source_id.as_str()).collect()
}
