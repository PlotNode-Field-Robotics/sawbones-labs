//! A fake `/sys` and `/proc`, laid out like the real ones. Everything in it
//! is synthetic: no value here was read from a real device.
#![allow(dead_code)]

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use sawbones_brain::{BrainHealth, BrainRoots};
use sawbones_instrument::ManualClock;
use sawbones_reading::{Ident, Observation, UtcNanos};

/// A temporary directory holding `sys/` and `proc/`, removed on drop.
pub struct Tree {
    pub root: PathBuf,
}

impl Tree {
    pub fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "sawbones-brain-test-{tag}-{}-{}",
            std::process::id(),
            next_id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("sys")).unwrap();
        fs::create_dir_all(root.join("proc")).unwrap();
        Self { root }
    }

    pub fn sys(&self) -> PathBuf {
        self.root.join("sys")
    }

    pub fn proc(&self) -> PathBuf {
        self.root.join("proc")
    }

    /// Writes `bytes` to `rel` (relative to the tree root), creating parents.
    pub fn write(&self, rel: &str, bytes: impl AsRef<[u8]>) {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    pub fn remove(&self, rel: &str) {
        let path = self.root.join(rel);
        if path.is_dir() {
            fs::remove_dir_all(path).unwrap();
        } else {
            fs::remove_file(path).unwrap();
        }
    }

    pub fn mkdir(&self, rel: &str) {
        fs::create_dir_all(self.root.join(rel)).unwrap();
    }

    /// A symlink at `link` (relative to the root) to the directory `target`
    /// (relative to the root), as the kernel lays out `bus/usb/devices`.
    pub fn link(&self, link: &str, target: &str) {
        let link = self.root.join(link);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(self.root.join(target), link).unwrap();
    }

    /// A healthy CM4 with fan, RTC and the hwmon under-voltage node.
    pub fn healthy() -> Self {
        let t = Self::new("healthy");
        t.write("sys/class/thermal/thermal_zone0/temp", "48312\n");
        t.write("sys/class/hwmon/hwmon0/name", "cpu_thermal\n");
        t.write("sys/class/hwmon/hwmon1/name", "rpi_volt\n");
        t.write("sys/class/hwmon/hwmon1/in0_lcrit_alarm", "0\n");
        t.write("sys/class/hwmon/hwmon2/name", "emc2305\n");
        t.write("sys/class/hwmon/hwmon2/fan1_input", "2410\n");
        t.write("sys/class/hwmon/hwmon2/fan1_fault", "0\n");
        t.write("sys/class/hwmon/hwmon2/pwm1", "128\n");
        t.write("sys/class/rtc/rtc0/name", "rtc-pcf85063 10-0051\n");
        t.write("proc/sys/kernel/osrelease", "6.12.47+rpt-rpi-v8\n");
        t.write(
            "proc/device-tree/model",
            b"Raspberry Pi Compute Module 4 Rev 1.1\0".as_slice(),
        );
        t
    }

    pub fn brain_for_usb(&self) -> BrainHealth {
        self.brain()
    }

    pub fn brain(&self) -> BrainHealth {
        let clock = ManualClock::new(UtcNanos::from_unix_nanos(1_700_000_000_000_000_000));
        BrainHealth::new(
            Ident::new("brain").unwrap(),
            "bench-brain",
            BrainRoots::new(self.sys(), self.proc()),
            Arc::new(clock),
        )
        .unwrap()
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn next_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::SeqCst)
}

/// The observation with this quantity and channel, if any.
pub fn find<'a>(obs: &'a [Observation], channel: &str, quantity: &str) -> Option<&'a Observation> {
    let source = format!("brain/{channel}");
    obs.iter()
        .find(|o| o.source_id.as_str() == source && o.quantity.as_str() == quantity)
}

pub fn value<'a>(obs: &'a [Observation], channel: &str, quantity: &str) -> Option<&'a str> {
    find(obs, channel, quantity).map(|o| o.value.text())
}
