//! Issue #371: a sysfs fault must never show the host a file that is
//! missing or half written.
//!
//! The `sysfs value` fault changed a file by moving the original away and
//! then writing a new file in its place. For a moment the file was not
//! there, and the host (correctly, for what it saw) reported the instrument's
//! link as lost, not as a different instrument, so the test that waits for
//! "a different instrument" failed now and then on a busy runner. A real
//! driver name changes in place and never goes missing, so the fake must
//! too: the file is replaced in one step (by `value` and by `eio`), and
//! `restore` puts the original back in one step.

#![cfg(target_os = "linux")]

use std::io::{ErrorKind, Read};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use sawbones_bench_fakes::{FakeBench, Fault, Options};

/// What is at `path` right now: file type, inode, link target and the type
/// of its parent, for a failure message (#390).
fn describe(path: &std::path::Path) -> String {
    use std::os::unix::fs::MetadataExt;
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => format!(
            "{:?} ino {} nlink {} mode {:o}",
            m.file_type(),
            m.ino(),
            m.nlink(),
            m.mode()
        ),
        Err(e) => format!("symlink_metadata failed: {e}"),
    };
    let followed = match std::fs::metadata(path) {
        Ok(m) => format!("{:?} ino {}", m.file_type(), m.ino()),
        Err(e) => format!("metadata failed: {e}"),
    };
    let link = match std::fs::read_link(path) {
        Ok(t) => format!("{t:?}"),
        Err(e) => format!("read_link failed: {e}"),
    };
    format!("symlink_metadata [{meta}]; metadata [{followed}]; read_link {link}")
}

const NAME: &str = "sys/class/hwmon/hwmon3/name";

#[test]
fn regression_371_sysfs_value_and_restore_never_leave_the_file_missing() {
    let dir: PathBuf = std::env::temp_dir().join(format!("sbf371-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let bench = FakeBench::create(&dir, &Options::default()).expect("create the fake bench");
    let path = dir.join(NAME);
    let original = std::fs::read_to_string(&path).expect("the original name");
    assert_eq!(original.trim(), "powerz");

    let stop = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(AtomicU64::new(0));
    let bad = Arc::new(AtomicU64::new(0));
    // What the first bad read saw, so a failure says why.
    let first_bad: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let watcher = {
        let (stop, reads, bad, path, first_bad) = (
            stop.clone(),
            reads.clone(),
            bad.clone(),
            path.clone(),
            first_bad.clone(),
        );
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                // Open and read apart, so a failure names the call that
                // returned the error (#390).
                let mut stage = "open";
                let got = std::fs::File::open(&path).and_then(|mut f| {
                    stage = "read";
                    let mut text = String::new();
                    f.read_to_string(&mut text).map(|_| text)
                });
                let seen = match got {
                    Ok(text) if matches!(text.trim(), "powerz" | "cpu_thermal") => None,
                    // Empty or half written.
                    Ok(text) => Some(format!("read {:?}", text)),
                    Err(e) if e.kind() == ErrorKind::NotFound => Some(format!("missing: {e}")),
                    // While `sysfs eio` holds, the open fails with ENXIO
                    // (errno 6, a socket file): the file is there but unreadable, which is
                    // what that fault means. Any other error (EISDIR, #390)
                    // is bad.
                    Err(e) if e.raw_os_error() == Some(6) => None,
                    Err(e) => Some(format!(
                        "error {:?} from {stage}: {e}; now: {}",
                        e.raw_os_error(),
                        describe(&path)
                    )),
                };
                if let Some(what) = seen {
                    bad.fetch_add(1, Ordering::Relaxed);
                    first_bad.lock().unwrap().get_or_insert(what);
                }
                reads.fetch_add(1, Ordering::Relaxed);
            }
        })
    };
    let value = Fault::parse(&format!("sysfs value {NAME} cpu_thermal")).unwrap();
    let eio = Fault::parse(&format!("sysfs eio {NAME}")).unwrap();
    let restore = Fault::parse(&format!("sysfs restore {NAME}")).unwrap();
    for _ in 0..1000 {
        bench.inject(&value).expect("value");
        bench
            .inject(&value)
            .expect("value again replaces the old fault");
        bench.inject(&eio).expect("eio replaces the value fault");
        bench.inject(&value).expect("value replaces the eio fault");
        bench.inject(&restore).expect("restore");
    }
    stop.store(true, Ordering::Relaxed);
    watcher.join().unwrap();
    assert!(reads.load(Ordering::Relaxed) > 1000, "the watcher ran");
    assert_eq!(
        bad.load(Ordering::Relaxed),
        0,
        "the file was seen missing or half written; first: {:?}",
        first_bad.lock().unwrap()
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "powerz");
    let _ = std::fs::remove_dir_all(&dir);
}
