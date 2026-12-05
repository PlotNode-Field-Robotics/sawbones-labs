//! The version epoch of the daemon: a boot counter kept on disk (#380).
//!
//! Every version token is hashed with an epoch, so that tokens of one run
//! never equal tokens of another even though generations start again at
//! each start. A system clock cannot be trusted for that: a Pi with no
//! battery-backed clock can start at the same instant twice. So the daemon
//! keeps a counter in its private state directory, adds one to it and makes
//! that durable (write a temporary file, `fsync` it, rename it over the old
//! one, `fsync` the directory) before the first token is served. The epoch
//! is that counter.
//!
//! The file has the fence of the reading store: the state directory is
//! ours (0700, no link), the file is a regular file of ours (0600, not a
//! link, one name), opened without following links. If anything is wrong
//! (the file is corrupt, a link, reachable by others, or cannot be written
//! durably) the daemon does not guess: it falls back to a process epoch
//! (the clock and the process id) mixed with 16 random bytes, which cannot
//! collide, and `orient` says the epoch is not persisted. Nothing is
//! ever overwritten after a refusal.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use sawbones_reading::UtcNanos;
use sha2::{Digest, Sha256};

/// The counter's file, in the state directory.
pub const BOOT_FILE: &str = "boot-epoch";
const BOOT_TMP: &str = "boot-epoch.tmp";
/// Longest the file may be (a `u64` in decimal and a newline).
const MAX_LEN: u64 = 32;

/// The epoch of this run, and whether it is kept on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootEpoch {
    /// The value hashed into every version token.
    pub epoch: i64,
    /// True when it is the persisted boot counter; false for the fallback.
    pub persisted: bool,
}

/// The epoch for this run of the daemon: the next boot count, made durable,
/// or the fallback. `me` is the daemon's user id.
#[must_use]
pub fn boot_epoch(state_dir: &Path, me: u32) -> BootEpoch {
    boot_epoch_with(state_dir, me, UtcNanos::now(), random_bytes)
}

/// [`boot_epoch`] with the clock and the random source given (for tests).
#[must_use]
pub fn boot_epoch_with(
    state_dir: &Path,
    me: u32,
    now: UtcNanos,
    random: impl FnOnce() -> [u8; 16],
) -> BootEpoch {
    match next_count(state_dir, me) {
        Ok(count) => BootEpoch {
            // Counts count up from 1; the cast cannot lose a bit that
            // matters before 2^63 restarts (`next_count` refuses beyond).
            epoch: i64::try_from(count).unwrap_or(i64::MAX),
            persisted: true,
        },
        Err(_) => BootEpoch {
            epoch: fallback_epoch(now, random()),
            persisted: false,
        },
    }
}

/// The fallback: the process epoch (clock and process id) hashed with 16
/// random bytes, so that two runs cannot share it even with the same clock.
#[must_use]
pub fn fallback_epoch(now: UtcNanos, random: [u8; 16]) -> i64 {
    let mut h = Sha256::new();
    h.update(b"saw/epoch/fallback/1");
    h.update(now.nanos_since(UtcNanos::from_unix_nanos(0)).to_be_bytes());
    h.update(u64::from(std::process::id()).to_be_bytes());
    h.update(random);
    let out: [u8; 32] = h.finalize().into();
    let mut eight = [0u8; 8];
    eight.copy_from_slice(&out[..8]);
    // Keep it clear of the small numbers the counter uses.
    i64::from_be_bytes(eight) | i64::MIN
}

/// 16 bytes from the operating system. If `/dev/urandom` cannot be read,
/// the standard library's own randomly keyed hasher stands in.
fn random_bytes() -> [u8; 16] {
    let mut b = [0u8; 16];
    if File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .is_ok()
    {
        return b;
    }
    use std::hash::{BuildHasher, Hasher};
    for chunk in b.chunks_mut(8) {
        let v = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish();
        chunk.copy_from_slice(&v.to_be_bytes()[..chunk.len()]);
    }
    b
}

/// A random `u32` from the same source as the fallback epoch, for the
/// planner's start when the boot counter is not kept (see
/// [`crate::plan::first_after`]).
#[must_use]
pub fn random_u32() -> u32 {
    let b = random_bytes();
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn refuse(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, what)
}

/// Reads the counter, adds one and writes it durably. Never replaces a file
/// that is not ours or not private, or whose content is not a counter.
fn next_count(state_dir: &Path, me: u32) -> io::Result<u64> {
    let m = fs::symlink_metadata(state_dir)?;
    if !m.is_dir() || m.uid() != me || m.mode() & 0o077 != 0 {
        return Err(refuse("the state directory is not private"));
    }
    let file = state_dir.join(BOOT_FILE);
    let previous = match fs::symlink_metadata(&file) {
        Ok(m) => {
            if !m.is_file() || m.uid() != me || m.mode() & 0o077 != 0 || m.nlink() != 1 {
                return Err(refuse("the boot counter is not a private regular file"));
            }
            let mut f = OpenOptions::new()
                .read(true)
                .custom_flags(crate::store::nofollow())
                .open(&file)?;
            let mut text = String::new();
            Read::take(&mut f, MAX_LEN + 1).read_to_string(&mut text)?;
            let digits = text.strip_suffix('\n').unwrap_or(&text);
            if digits.is_empty()
                || digits.len() > 19
                || !digits.bytes().all(|b| b.is_ascii_digit())
                || (digits.len() > 1 && digits.starts_with('0'))
            {
                return Err(refuse("the boot counter is not a counter"));
            }
            let n: u64 = digits
                .parse()
                .map_err(|_| refuse("the boot counter is not a counter"))?;
            if i64::try_from(n.saturating_add(1)).is_err() {
                return Err(refuse("the boot counter is at its limit"));
            }
            n
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
        Err(e) => return Err(e),
    };
    let next = previous + 1;
    let tmp = state_dir.join(BOOT_TMP);
    // A temporary file left by a crash (never a link we would follow:
    // removing a link removes the link).
    match fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(crate::store::nofollow())
        .open(&tmp)?;
    let written = f
        .write_all(format!("{next}\n").as_bytes())
        .and_then(|()| f.sync_all());
    drop(f);
    if let Err(e) = written.and_then(|()| fs::rename(&tmp, &file)) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    File::open(state_dir)?.sync_all()?;
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::peer::current_uid;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("saw-epoch-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    fn at(secs: i64) -> UtcNanos {
        UtcNanos::from_unix_nanos(secs * 1_000_000_000)
    }

    #[test]
    fn regression_380_the_boot_counter_rises_across_restarts_with_the_clock_set_back() {
        let dir = scratch("rises");
        let me = current_uid();
        let mut seen = Vec::new();
        // The clock goes forward, back, and stays the same: the counter
        // does not care.
        for now in [at(5000), at(10), at(10), at(0)] {
            let b = boot_epoch_with(&dir, me, now, || [7; 16]);
            assert!(b.persisted);
            seen.push(b.epoch);
        }
        assert_eq!(seen, [1, 2, 3, 4]);
        // The file is private and holds the last count.
        let m = fs::metadata(dir.join(BOOT_FILE)).unwrap();
        assert_eq!(m.permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_to_string(dir.join(BOOT_FILE)).unwrap(), "4\n");
        assert!(!dir.join(BOOT_TMP).exists());
        // A temporary file left by a crash does not stop it.
        fs::write(dir.join(BOOT_TMP), b"junk").unwrap();
        assert_eq!(boot_epoch_with(&dir, me, at(1), || [7; 16]).epoch, 5);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn regression_380_a_corrupt_boot_file_falls_back_and_is_left_alone() {
        let me = current_uid();
        for (tag, body) in [
            ("empty", ""),
            ("text", "seven\n"),
            ("negative", "-3\n"),
            ("zeros", "007\n"),
            ("long", "99999999999999999999999\n"),
            ("limit", "9223372036854775807\n"),
        ] {
            let dir = scratch(&format!("corrupt-{tag}"));
            fs::write(dir.join(BOOT_FILE), body).unwrap();
            fs::set_permissions(dir.join(BOOT_FILE), fs::Permissions::from_mode(0o600)).unwrap();
            let a = boot_epoch_with(&dir, me, at(5), || [1; 16]);
            let b = boot_epoch_with(&dir, me, at(5), || [2; 16]);
            assert!(!a.persisted && !b.persisted, "{tag}");
            // The same clock, different random bytes: no collision.
            assert_ne!(a.epoch, b.epoch, "{tag}");
            // Never overwritten.
            assert_eq!(fs::read_to_string(dir.join(BOOT_FILE)).unwrap(), body);
            fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn regression_380_a_link_or_reachable_file_or_directory_falls_back() {
        let me = current_uid();
        // The counter file is a link: refused, and the target is untouched.
        let dir = scratch("link");
        let target = dir.join("elsewhere");
        fs::write(&target, "41\n").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&target, dir.join(BOOT_FILE)).unwrap();
        let b = boot_epoch_with(&dir, me, at(5), || [3; 16]);
        assert!(!b.persisted);
        assert_eq!(fs::read_to_string(&target).unwrap(), "41\n");
        assert!(fs::symlink_metadata(dir.join(BOOT_FILE))
            .unwrap()
            .file_type()
            .is_symlink());
        fs::remove_dir_all(&dir).unwrap();

        // The file is reachable by the group.
        let dir = scratch("mode");
        fs::write(dir.join(BOOT_FILE), "9\n").unwrap();
        fs::set_permissions(dir.join(BOOT_FILE), fs::Permissions::from_mode(0o640)).unwrap();
        assert!(!boot_epoch_with(&dir, me, at(5), || [3; 16]).persisted);
        fs::remove_dir_all(&dir).unwrap();

        // The state directory is reachable, or not ours, or a link.
        let dir = scratch("dirmode");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o750)).unwrap();
        assert!(!boot_epoch_with(&dir, me, at(5), || [3; 16]).persisted);
        assert!(!dir.join(BOOT_FILE).exists());
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!boot_epoch_with(&dir, me.wrapping_add(1), at(5), || [3; 16]).persisted);
        let link = dir.with_extension("link");
        let _ = fs::remove_file(&link);
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(!boot_epoch_with(&link, me, at(5), || [3; 16]).persisted);
        // A positive control: the same directory works for its owner.
        assert!(boot_epoch_with(&dir, me, at(5), || [3; 16]).persisted);
        fs::remove_file(&link).unwrap();
        fs::remove_dir_all(&dir).unwrap();

        // A directory that is missing.
        let gone = scratch("gone");
        fs::remove_dir_all(&gone).unwrap();
        assert!(!boot_epoch_with(&gone, me, at(5), || [3; 16]).persisted);
    }

    #[test]
    fn the_fallback_epoch_is_never_a_small_counter_value() {
        for r in 0..=255u8 {
            let e = fallback_epoch(at(1), [r; 16]);
            assert!(e < 0, "{e}");
        }
        assert_ne!(
            fallback_epoch(at(1), [1; 16]),
            fallback_epoch(at(1), [2; 16])
        );
        assert_ne!(random_bytes(), random_bytes());
    }
}
