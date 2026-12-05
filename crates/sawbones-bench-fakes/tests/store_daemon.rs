//! The reading store through the real daemon: readings are recorded as the
//! daemon polls the fake bench, the daemon is killed (SIGKILL: a crash with
//! no chance to flush) and a write cut short is left at the end of the
//! newest segment (what a power cut leaves; a killed process alone cannot
//! split one `write`), the daemon is started again, and the store is checked
//! on disk: readable, torn tail repaired and counted, versions continuing,
//! files private.
//!
//! The store is opened by the test only while no daemon is running: opening
//! cuts a torn tail, and two writers must never share it.

#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use sawbones_bench_fakes::{Device, FakeBench, Fault, Options};
use sawbones_mvp_host::peer::current_uid;
use sawbones_mvp_host::store::{
    peek_versions, RangeQuery, ReadingStore, SeriesKey, StoreConfig, MAX_ROWS, STORE_DIR,
};
use sawbones_reading::UtcNanos;

const STATE_BOUND: Duration = Duration::from_secs(45);

/// The path of the real `saw-bench` binary: `SAW_BENCH_BIN`, or the file next
/// to the test's own target directory, built first (cargo does nothing when
/// it is current for this tree).
fn saw_bench() -> PathBuf {
    if let Some(p) = std::env::var_os("SAW_BENCH_BIN") {
        return PathBuf::from(p);
    }
    let exe = std::env::current_exe().expect("current_exe");
    let profile_dir = exe
        .parent()
        .and_then(Path::parent)
        .expect("the target profile directory")
        .to_owned();
    let bin = profile_dir.join("saw-bench");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut args = vec![
        "build",
        "--locked",
        "-p",
        "sawbones-mvp-host",
        "--bin",
        "saw-bench",
    ];
    if profile_dir.file_name().is_some_and(|n| n == "release") {
        args.push("--release");
    }
    let status = Command::new(cargo)
        .args(&args)
        .status()
        .expect("run cargo build for saw-bench");
    assert!(status.success(), "building saw-bench failed");
    assert!(bin.exists(), "saw-bench not found at {}", bin.display());
    bin
}

struct Daemon {
    child: Child,
}

impl Daemon {
    fn kill(mut self) {
        assert!(
            self.child.try_wait().expect("try_wait").is_none(),
            "CRASH: the daemon exited on its own"
        );
        self.child.kill().expect("kill the daemon");
        self.child.wait().expect("wait for the daemon");
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        stop_child(&mut self.child, Duration::ZERO); // never exits on its own (stdin null)
    }
}

/// Gives a child the chance to exit on its own (stdin closed, then up to
/// `grace` of polling) before it is killed: SIGKILL while an instrumented
/// child writes its .profraw at exit truncates the file (#383).
fn stop_child(child: &mut Child, grace: Duration) {
    drop(child.stdin.take());
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

struct Rig {
    bench: FakeBench,
    dir: PathBuf,
    config: PathBuf,
}

impl Rig {
    fn new() -> Self {
        // The daemon refuses a directory that others can write, /tmp
        // included, so the bench lives under the target directory.
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        let root = if base.starts_with("/tmp")
            || base.starts_with("/var/tmp")
            || base.starts_with("/dev/shm")
        {
            let p =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/fake-daemon-tests");
            std::fs::create_dir_all(&p).expect("the test directory");
            std::fs::canonicalize(&p).expect("canonical test directory")
        } else {
            base
        };
        std::fs::create_dir_all(&root).expect("the test root");
        let dir = root.join(format!("store{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bench = FakeBench::create(&dir, &Options { poll_ms: 50 }).expect("the fake bench");
        let uid = std::fs::metadata(&dir).expect("the bench directory").uid();
        let run = dir.join("r");
        std::fs::create_dir_all(&run).expect("the socket directory");
        let mut text = std::fs::read_to_string(bench.config_path()).expect("the configuration");
        text.push_str(&format!(
            "\n[daemon]\nsocket = \"{}\"\n\n[[principal]]\nname = \"fake-1\"\nuid = {uid}\n",
            run.join("s.sock").display()
        ));
        let config = dir.join("daemon.toml");
        std::fs::write(&config, text).expect("write the daemon configuration");
        std::fs::set_permissions(bench.state_dir(), std::fs::Permissions::from_mode(0o700))
            .expect("close the state directory");
        Rig { bench, dir, config }
    }

    fn start(&self) -> Daemon {
        // The socket of a killed daemon is left behind; the daemon removes
        // its own stale socket at start.
        let child = Command::new(saw_bench())
            .arg("daemon")
            .arg("--allow-own-uid")
            .arg("--config")
            .arg(&self.config)
            .arg("--state-dir")
            .arg(self.bench.state_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn saw-bench daemon");
        Daemon { child }
    }

    /// Makes the serial fakes what a killed daemon leaves behind on a real
    /// bench: a freshly opened device. The daemon marks each port exclusive
    /// (`TIOCEXCL`) and a SIGKILL never clears the mark. On a pseudo-terminal
    /// the mark outlives every open while the fake holds the master, so a
    /// second daemon that is not root is refused (`EBUSY`) and the serial
    /// instruments never come back. Unplugging and replugging gives a new
    /// pseudo-terminal, as a replugged adapter is a new tty. The sysfs fakes
    /// are plain files and need nothing. Fails unless both are plugged again.
    fn replug_serial(&self) {
        for device in [Device::Meter, Device::Radar] {
            self.bench.inject(&Fault::Unplug(device)).expect("unplug");
            self.wait_plugged(device, false);
            self.bench.inject(&Fault::Replug(device)).expect("replug");
            self.wait_plugged(device, true);
        }
    }

    fn wait_plugged(&self, device: Device, want: bool) {
        let deadline = Instant::now() + STATE_BOUND;
        while self.bench.plugged(device) != want {
            assert!(
                Instant::now() < deadline,
                "{device:?} did not become plugged={want}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn store_dir(&self) -> PathBuf {
        self.bench.state_dir().join(STORE_DIR)
    }

    fn segments(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(self.store_dir())
            .map(|d| d.map(|e| e.expect("entry").path()).collect())
            .unwrap_or_default();
        v.sort();
        v
    }

    fn store_bytes(&self) -> u64 {
        self.segments()
            .iter()
            .filter_map(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .sum()
    }

    /// Waits until the store holds at least `more` bytes beyond `from`, with
    /// the daemon still alive.
    fn wait_growth(&self, d: &mut Daemon, from: u64, more: u64) {
        let deadline = Instant::now() + STATE_BOUND;
        while self.store_bytes() < from + more {
            assert!(
                d.child.try_wait().expect("try_wait").is_none(),
                "CRASH: the daemon exited while the store was filling"
            );
            assert!(
                Instant::now() < deadline,
                "the store grew by less than {more} bytes in {STATE_BOUND:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Waits until every series in `before` has recorded at least once more
    /// than its version there, reading the files without opening the store
    /// (a read-only peek that cannot cut a tail), with the daemon alive.
    fn wait_advanced(&self, d: &mut Daemon, before: &BTreeMap<SeriesKey, u64>) {
        let start = Instant::now();
        let behind = || -> Vec<String> {
            let now = peek_versions(&self.bench.state_dir(), current_uid()).unwrap_or_default();
            before
                .iter()
                .filter(|(k, v)| now.get(*k).is_none_or(|n| n <= *v))
                .map(|(k, v)| {
                    format!(
                        "{} {} (still at version {v})",
                        k.source.as_str(),
                        k.quantity.as_str()
                    )
                })
                .collect()
        };
        loop {
            let late = behind();
            if late.is_empty() {
                return;
            }
            assert!(
                d.child.try_wait().expect("try_wait").is_none(),
                "CRASH: the daemon exited while waiting for {late:?}"
            );
            assert!(
                start.elapsed() < STATE_BOUND,
                "after {:?} these series had not recorded again: {late:?}",
                start.elapsed()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn open(&self) -> ReadingStore {
        ReadingStore::open(
            &self.bench.state_dir(),
            current_uid(),
            StoreConfig::default(),
            UtcNanos::now(),
        )
        .expect("open the store the daemon left")
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Every series' versions as the store lists them, after checking that the
/// rows on disk are one contiguous run ending at the series' version.
fn versions(s: &ReadingStore) -> BTreeMap<SeriesKey, u64> {
    let mut out = BTreeMap::new();
    for info in s.series() {
        let rows = s
            .range(&RangeQuery {
                series: info.key.clone(),
                from: UtcNanos::from_unix_nanos(i64::MIN),
                to: UtcNanos::from_unix_nanos(i64::MAX),
                as_of_version: None,
                after_version: None,
                limit: MAX_ROWS,
            })
            .expect("range");
        assert_eq!(rows.unreadable_bytes, 0, "{:?}", info.key);
        let v: Vec<u64> = rows.rows.iter().map(|r| r.version).collect();
        assert!(!v.is_empty(), "a series with no readings: {:?}", info.key);
        assert!(
            v.windows(2).all(|w| w[1] == w[0] + 1),
            "versions are not contiguous for {:?}: {v:?}",
            info.key
        );
        assert_eq!(*v.last().unwrap(), info.version, "{:?}", info.key);
        out.insert(info.key, info.version);
    }
    out
}

#[test]
fn the_daemon_records_readings_and_the_store_survives_kills_and_a_torn_tail() {
    let rig = Rig::new();

    // First run: record, then crash.
    let mut d = rig.start();
    rig.wait_growth(&mut d, 0, 6_000);
    d.kill();

    // The file is private, as the daemon's own tree check demands.
    let dm = std::fs::metadata(rig.store_dir()).expect("the store directory");
    assert_eq!(dm.permissions().mode() & 0o777, 0o700);
    for f in rig.segments() {
        let m = std::fs::metadata(&f).expect("segment");
        assert!(m.is_file());
        assert_eq!(m.permissions().mode() & 0o777, 0o600, "{}", f.display());
    }

    // What a power cut leaves: a write cut short at the end of the newest
    // segment. A frame header that claims 200 bytes, then three.
    let newest = rig.segments().pop().expect("a segment");
    std::fs::OpenOptions::new()
        .append(true)
        .open(&newest)
        .expect("open the newest segment")
        .write_all(&[200, 0, 1, 2, 3, 4, 9, 9, 9])
        .expect("append the torn bytes");

    let (before, id) = {
        let s = rig.open();
        let st = s.stats();
        assert_eq!(st.torn_tails, 1, "{st:?}");
        assert_eq!(st.torn_bytes, 9, "{st:?}");
        assert_eq!(st.damaged_bytes, 0, "{st:?}");
        assert!(st.recovered > 50, "{st:?}");
        (versions(&s), s.store_id())
    };
    assert!(before.len() >= 3, "several series are recorded: {before:?}");

    // Second run: the same state directory, the same store.
    rig.replug_serial();
    let mut d = rig.start();
    rig.wait_advanced(&mut d, &before);
    d.kill();

    let s = rig.open();
    let st = s.stats();
    assert_eq!(st.torn_tails, 0, "the first open repaired it: {st:?}");
    assert_eq!(st.damaged_bytes, 0, "{st:?}");
    assert_eq!(s.store_id(), id, "the same store");
    let after = versions(&s);
    for (key, old) in &before {
        assert!(
            after.get(key).is_some_and(|v| v > old),
            "{key:?} did not carry on past version {old}: {after:?}"
        );
    }
}
