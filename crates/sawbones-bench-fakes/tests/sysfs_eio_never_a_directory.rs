//! Issue #390: `sysfs eio` must fail every read the same way and never
//! make the path a directory or leave it missing.
//!
//! The fault was once a link to `/proc/self/mem`; one coverage run read it
//! as `EISDIR`. It is now a link to its own path: every open fails with
//! `ELOOP`, and the path stays a symbolic link.

#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::thread;

use sawbones_bench_fakes::{FakeBench, Fault, Options};

const NAME: &str = "sys/class/hwmon/hwmon3/name";

#[test]
fn regression_390_sysfs_eio_is_a_stable_open_error_never_a_directory() {
    let dir: PathBuf = std::env::temp_dir().join(format!("sbf390-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let bench = FakeBench::create(&dir, &Options::default()).expect("create the fake bench");
    let path = dir.join(NAME);
    let eio = Fault::parse(&format!("sysfs eio {NAME}")).unwrap();
    let value = Fault::parse(&format!("sysfs value {NAME} cpu_thermal")).unwrap();
    let restore = Fault::parse(&format!("sysfs restore {NAME}")).unwrap();
    let loop_errno = rustix::io::Errno::LOOP.raw_os_error();
    for _ in 0..50 {
        bench.inject(&eio).expect("eio");
        let meta = std::fs::symlink_metadata(&path).expect("the path is there");
        assert!(meta.file_type().is_symlink(), "not a link: {meta:?}");
        let p = path.clone();
        let from_thread = thread::spawn(move || std::fs::read_to_string(p))
            .join()
            .unwrap();
        for got in [std::fs::read_to_string(&path), from_thread] {
            let e = got.expect_err("a read of the eio fault must fail");
            assert_eq!(e.raw_os_error(), Some(loop_errno), "{e}");
        }
        bench.inject(&value).expect("value replaces eio");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap().trim(),
            "cpu_thermal"
        );
        bench.inject(&restore).expect("restore");
        assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "powerz");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
