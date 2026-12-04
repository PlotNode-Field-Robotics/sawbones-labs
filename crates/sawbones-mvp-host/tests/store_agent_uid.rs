//! An agent principal's user id cannot open the reading store.
//!
//! The store is the daemon's, 0700 and 0600. This test makes a store as root
//! (standing in for the service user), then runs `cat` and `ls` as an
//! unprivileged user id (the agent's) and requires "Permission denied" from
//! each, which tells a refused open apart from a missing file. A positive
//! control opens the permissions up and requires the same probe to succeed,
//! so a probe that could not read anything would fail the test; the store's own
//! open refuses the opened-up state.
//!
//! **This test needs root, and only runs its checks with
//! `SAW_STORE_ROOT_TESTS=1`.** Without the variable it prints that it did
//! nothing and passes, so a plain `cargo test` as a normal user stays green;
//! with the variable set it fails unless it is root. The CI job `store, agent
//! user id` builds this test binary as the runner user and runs it under
//! `sudo` with the variable set, and requires the marker line below in the
//! output. Where that job does not run, nothing here has been checked.

#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use sawbones_instrument::provenance;
use sawbones_mvp_host::peer::current_uid;
use sawbones_mvp_host::store::{
    Entry, Freshness, ReadingStore, StoreConfig, StoreError, STORE_DIR,
};
use sawbones_reading::{
    DecimalValue, Ident, Observation, Reading, TimestampQuality, Transport, Trust, Unit, UnitBasis,
    UtcNanos,
};

/// The agent's user id: `nobody`'s, a user with no files here.
const AGENT_UID: &str = "65534";

fn reading() -> Reading {
    Reading::from_observation_host_only(
        Observation {
            source_id: Ident::new("dmm1/main").unwrap(),
            quantity: Ident::new("volt_dc").unwrap(),
            value: DecimalValue::parse("5.001").unwrap(),
            unit: Some(Unit::new("V").unwrap()),
            unit_basis: UnitBasis::DeclaredBySource,
            received_at: UtcNanos::from_unix_nanos(1_000_000_000),
            source_timestamp: None,
            timestamp_quality: TimestampQuality::HostReceive {
                uncertainty_ns: 1_000,
            },
            provenance: provenance(Transport::Serial, "fake", "MEAS?", b"5"),
        },
        Trust::Measured,
    )
}

/// Runs `argv` as the agent's user id, with no supplementary groups. Returns
/// whether it succeeded, and its stdout and stderr.
fn as_agent(argv: &[&str]) -> (bool, String, String) {
    let out = Command::new("setpriv")
        .args([
            &format!("--reuid={AGENT_UID}"),
            &format!("--regid={AGENT_UID}"),
            "--clear-groups",
        ])
        .args(argv)
        .env("LC_ALL", "C")
        .output()
        .expect("run setpriv (util-linux)");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn denied(argv: &[&str]) {
    let (ok, out, err) = as_agent(argv);
    assert!(!ok, "{argv:?} succeeded as the agent: {out}");
    assert!(
        err.contains("Permission denied"),
        "{argv:?} failed, but not with a refused open: {err}"
    );
}

fn mode(p: &Path, m: u32) {
    fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
}

#[test]
fn an_agent_user_id_cannot_open_the_store() {
    let want = std::env::var_os("SAW_STORE_ROOT_TESTS").is_some();
    let root = current_uid() == 0;
    if !want {
        eprintln!(
            "store_agent_uid: NOT RUN: set SAW_STORE_ROOT_TESTS=1 and run as root (uid {})",
            current_uid()
        );
        return;
    }
    assert!(root, "SAW_STORE_ROOT_TESTS is set but this is not root");

    let state: PathBuf = std::env::temp_dir().join(format!("saw-store-uid-{}", std::process::id()));
    let _ = fs::remove_dir_all(&state);
    fs::create_dir_all(&state).unwrap();
    mode(&state, 0o700);
    let now = UtcNanos::from_unix_nanos(1_000_000_000);
    let cfg = StoreConfig::default();
    {
        let mut s = ReadingStore::open(&state, 0, cfg, now).unwrap();
        let inst = Ident::new("dmm1").unwrap();
        let r = reading();
        s.record(&Entry {
            instrument: &inst,
            identity: 1,
            freshness: Freshness::Fresh,
            now,
            reading: &r,
        })
        .unwrap();
    }
    let dir = state.join(STORE_DIR);
    let seg = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
    let (state_s, dir_s, seg_s) = (
        state.to_str().unwrap(),
        dir.to_str().unwrap(),
        seg.to_str().unwrap(),
    );

    // The files are as the daemon makes them, and root can read the segment.
    assert_eq!(
        fs::metadata(&state).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&seg).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // The agent: refused at every step.
    denied(&["ls", state_s]);
    denied(&["ls", dir_s]);
    denied(&["cat", seg_s]);
    denied(&["sh", "-c", &format!("echo x >> '{seg_s}'")]);
    denied(&["sh", "-c", &format!("echo x > '{dir_s}/new-file'")]);
    assert!(!dir.join("new-file").exists());

    // Positive control: with the permissions opened up, the same probes
    // succeed, so they can tell open from closed ...
    mode(&state, 0o755);
    mode(&dir, 0o755);
    mode(&seg, 0o644);
    let (ok, out, err) = as_agent(&["cat", seg_s]);
    assert!(
        ok && !out.is_empty(),
        "the control probe could not read: {err}"
    );
    let (ok, out, err) = as_agent(&["ls", dir_s]);
    assert!(
        ok && out.contains("rs-"),
        "the control probe could not list: {err}"
    );
    // ... and the store itself refuses to open in that state.
    assert_eq!(
        ReadingStore::open(&state, 0, cfg, now).unwrap_err(),
        StoreError::StateDir
    );
    mode(&state, 0o700);
    assert_eq!(
        ReadingStore::open(&state, 0, cfg, now).unwrap_err(),
        StoreError::StoreDir
    );
    mode(&dir, 0o700);
    assert!(matches!(
        ReadingStore::open(&state, 0, cfg, now).unwrap_err(),
        StoreError::Tree(_)
    ));
    mode(&seg, 0o600);
    // Closed again: the agent is refused again, and the store opens.
    denied(&["cat", seg_s]);
    drop(ReadingStore::open(&state, 0, cfg, now).unwrap());
    fs::remove_dir_all(&state).unwrap();
    eprintln!("store_agent_uid: RAN as uid 0 against agent uid {AGENT_UID}");
}
