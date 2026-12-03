//! The outbox: appending, the monotonic hold, rotation, sealing, recovery at
//! every truncation offset, damage detection and the reader.
//! Every fixture is synthetic.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sawbones_export::{
    entry_digest, idempotency_key, read_outbox, segment_digest, CorruptKind, Entry, EntryParts,
    NodeId, Outbox, OutboxConfig, OutboxError, Recovery, TimeQuality, TornCause,
};
use sawbones_instrument::{Clock, ManualClock, TimeSource};
use sawbones_reading::{Transport, Trust, UnitBasis, UtcNanos};

const T0: i64 = 1_795_631_400_000_000_000;
const SEC: i64 = 1_000_000_000;

fn node() -> NodeId {
    NodeId::from_bytes([0x42; 16])
}

struct Env {
    root: PathBuf,
    state: PathBuf,
    dir: PathBuf,
    clock: ManualClock,
}

impl Env {
    fn new(name: &str) -> Self {
        let root = common::unique_dir(name);
        Self {
            state: root.join("state"),
            dir: root.join("outbox"),
            root,
            clock: ManualClock::new(UtcNanos::from_unix_nanos(T0)),
        }
    }

    fn open(&self, cfg: OutboxConfig) -> (Outbox<ManualClock>, Recovery) {
        Outbox::open(&self.state, &self.dir, node(), self.clock.clone(), cfg).unwrap()
    }

    fn try_open(&self, cfg: OutboxConfig) -> Result<(Outbox<ManualClock>, Recovery), OutboxError> {
        Outbox::open(&self.state, &self.dir, node(), self.clock.clone(), cfg)
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn cfg(max_bytes: u64, age_s: u64) -> OutboxConfig {
    OutboxConfig {
        max_segment_bytes: max_bytes,
        max_segment_age: Duration::from_secs(age_s),
    }
}

fn big() -> OutboxConfig {
    cfg(1 << 20, 86_400)
}

fn append(o: &mut Outbox<ManualClock>, t_ns: i64) -> sawbones_export::Appended {
    let r = common::reading("rig/ch1", "voltage_dc", "3.3012", Some("V"), t_ns);
    o.append_reading(&r).unwrap()
}

fn segment_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn seg(first: u64) -> String {
    format!("seg-{first:020}.saw")
}

fn read_all(dir: &Path) -> Vec<Entry> {
    read_outbox(dir).unwrap().map(|e| e.unwrap()).collect()
}

fn copy_dir(from: &Path, to: &Path) {
    let _ = fs::remove_dir_all(to);
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        fs::copy(e.path(), to.join(e.file_name())).unwrap();
    }
}

/// Size of one record in the tests: the sample entry is 79 bytes (24 bytes of
/// text, 4 length bytes, 51 fixed) plus the two-byte length.
const RECORD: u64 = 81;

#[test]
fn a_fresh_outbox_starts_at_zero_and_appends_in_order() {
    let env = Env::new("fresh");
    let (mut o, rec) = env.open(big());
    assert_eq!(
        rec,
        Recovery {
            truncated_bytes: 0,
            cause: None,
            next_seq: 0,
            last_t_rx: None,
            resumed_segment: false
        }
    );
    assert!(read_all(&env.dir).is_empty());
    for i in 0..5u64 {
        let a = append(&mut o, T0 + i as i64);
        assert_eq!(a.seq, i);
        assert_eq!(a.key, idempotency_key(&node(), i));
        assert!(!a.held);
    }
    assert_eq!(o.next_seq(), 5);
    let entries = read_all(&env.dir);
    assert_eq!(entries.len(), 5);
    for (i, e) in entries.iter().enumerate() {
        assert_eq!(e.seq(), i as u64);
        assert_eq!(e.node(), &node());
        assert_eq!(e.val(), "3.3012");
    }
    let file = fs::read(env.dir.join(seg(0))).unwrap();
    assert_eq!(file.len() as u64, 5 * RECORD);
    assert_eq!(&file[..2], &79u16.to_be_bytes());
    assert_eq!(&file[2..81], entries[0].encode().as_slice());
}

#[test]
fn the_appended_digest_is_the_entry_digest_of_the_stored_bytes() {
    let env = Env::new("digest");
    let (mut o, _) = env.open(big());
    let a = append(&mut o, T0);
    let stored = read_all(&env.dir).remove(0);
    assert_eq!(a.digest, entry_digest(&stored.encode()));
    assert_eq!(a.t_rx.as_unix_nanos(), T0);
}

#[test]
fn the_clocks_stated_source_goes_into_every_entry() {
    struct Gnss(ManualClock);
    impl Clock for Gnss {
        fn now(&self) -> UtcNanos {
            self.0.now()
        }
        fn source(&self) -> TimeSource {
            TimeSource::Gnss
        }
    }
    let env = Env::new("tsrc");
    let (mut o, _) =
        Outbox::open(&env.state, &env.dir, node(), Gnss(env.clock.clone()), big()).unwrap();
    o.append_reading(&common::reading("a/b", "q", "1", None, T0))
        .unwrap();
    assert_eq!(read_all(&env.dir)[0].tsrc(), TimeSource::Gnss);
}

#[test]
fn t_rx_is_held_when_the_clock_goes_back_and_the_flag_says_so() {
    let env = Env::new("hold");
    let (mut o, _) = env.open(big());
    assert!(!append(&mut o, 100).held);
    let back = append(&mut o, 50);
    assert!(back.held);
    assert_eq!(back.t_rx.as_unix_nanos(), 100);
    let equal = append(&mut o, 100);
    assert!(!equal.held, "equal is not lower");
    assert!(!append(&mut o, 200).held);
    assert!(append(&mut o, 199).held);
    assert!(!append(&mut o, 201).held);
    let entries = read_all(&env.dir);
    let t: Vec<i64> = entries.iter().map(|e| e.t_rx().as_unix_nanos()).collect();
    assert_eq!(t, [100, 100, 100, 200, 200, 201]);
    let held: Vec<bool> = entries.iter().map(Entry::held).collect();
    assert_eq!(held, [false, true, false, false, true, false]);
    assert_eq!(o.last_t_rx().unwrap().as_unix_nanos(), 201);
}

#[test]
fn the_hold_survives_a_crash_a_clean_close_and_a_pruned_outbox() {
    let env = Env::new("hold-restart");
    let (mut o, _) = env.open(big());
    append(&mut o, 500);
    drop(o); // a crash: the segment stays unsealed
    let (mut o, rec) = env.open(big());
    assert_eq!(rec.last_t_rx.map(UtcNanos::as_unix_nanos), Some(500));
    assert!(append(&mut o, 400).held);
    o.close().unwrap();
    let (mut o, rec) = env.open(big());
    assert_eq!(rec.last_t_rx.map(UtcNanos::as_unix_nanos), Some(500));
    assert!(append(&mut o, 300).held);
    o.close().unwrap();
    // Every segment collected and removed: the checkpoint still holds the floor.
    for name in segment_files(&env.dir) {
        fs::remove_file(env.dir.join(name)).unwrap();
    }
    let (mut o, rec) = env.open(big());
    assert_eq!(rec.next_seq, 3);
    assert!(append(&mut o, 10).held);
    assert_eq!(read_all(&env.dir)[0].t_rx().as_unix_nanos(), 500);
}

#[test]
fn a_segment_is_sealed_before_it_would_exceed_the_size_limit() {
    let env = Env::new("rotate-size");
    // Room for three records (243 bytes) but not four (324).
    let (mut o, _) = env.open(cfg(300, 86_400));
    for i in 0..7 {
        append(&mut o, T0 + i);
    }
    let names = segment_files(&env.dir);
    assert_eq!(
        names,
        [
            seg(0),
            format!("{}.sha256", seg(0)),
            seg(3),
            format!("{}.sha256", seg(3)),
            seg(6),
        ]
    );
    assert_eq!(
        fs::read(env.dir.join(seg(0))).unwrap().len() as u64,
        3 * RECORD
    );
    assert_eq!(fs::read(env.dir.join(seg(6))).unwrap().len() as u64, RECORD);
    let entries = read_all(&env.dir);
    assert_eq!(
        entries.iter().map(Entry::seq).collect::<Vec<_>>(),
        (0..7).collect::<Vec<_>>()
    );
}

#[test]
fn the_size_limit_is_exact() {
    // Exactly full is allowed; one byte over rotates.
    let env = Env::new("rotate-exact");
    let (mut o, _) = env.open(cfg(4 * RECORD, 86_400));
    for i in 0..4 {
        append(&mut o, T0 + i);
    }
    assert_eq!(segment_files(&env.dir), [seg(0)]);
    append(&mut o, T0 + 4);
    assert!(segment_files(&env.dir).contains(&seg(4)));
    let env = Env::new("rotate-exact-minus-one");
    let (mut o, _) = env.open(cfg(4 * RECORD - 1, 86_400));
    for i in 0..4 {
        append(&mut o, T0 + i);
    }
    assert!(segment_files(&env.dir).contains(&seg(3)));
}

#[test]
fn the_digest_file_is_the_segment_digest_in_hex() {
    let env = Env::new("digest-file");
    let (mut o, _) = env.open(cfg(300, 86_400));
    for i in 0..4 {
        append(&mut o, T0 + i);
    }
    let bytes = fs::read(env.dir.join(seg(0))).unwrap();
    let text = fs::read_to_string(env.dir.join(format!("{}.sha256", seg(0)))).unwrap();
    assert_eq!(text, format!("{}\n", segment_digest(&bytes).to_hex()));
    assert_eq!(text.len(), 65);
}

#[test]
fn a_segment_is_sealed_when_it_reaches_the_age_limit() {
    let env = Env::new("rotate-age");
    let (mut o, _) = env.open(cfg(1 << 20, 10));
    append(&mut o, T0);
    env.clock.advance_nanos(10 * SEC - 1);
    append(&mut o, T0 + 1);
    assert_eq!(
        segment_files(&env.dir),
        [seg(0)],
        "one nanosecond short of the limit"
    );
    env.clock.advance_nanos(1);
    append(&mut o, T0 + 2);
    assert_eq!(
        segment_files(&env.dir),
        [seg(0), format!("{}.sha256", seg(0)), seg(2)]
    );
    // The new segment's age starts when it is made.
    env.clock.advance_nanos(10 * SEC - 1);
    append(&mut o, T0 + 3);
    assert_eq!(segment_files(&env.dir).len(), 3);
}

#[test]
fn a_clock_that_goes_back_does_not_rotate_early() {
    let env = Env::new("rotate-clock-back");
    let (mut o, _) = env.open(cfg(1 << 20, 10));
    append(&mut o, T0);
    env.clock.set(UtcNanos::from_unix_nanos(T0 - 1000 * SEC));
    append(&mut o, T0 + 1);
    assert_eq!(segment_files(&env.dir), [seg(0)]);
}

#[test]
fn closing_seals_the_segment_and_the_next_start_makes_a_new_one() {
    let env = Env::new("close");
    let (mut o, _) = env.open(big());
    append(&mut o, T0);
    append(&mut o, T0 + 1);
    o.close().unwrap();
    assert_eq!(
        segment_files(&env.dir),
        [seg(0), format!("{}.sha256", seg(0))]
    );
    let (mut o, rec) = env.open(big());
    assert!(!rec.resumed_segment);
    assert_eq!(rec.next_seq, 2);
    append(&mut o, T0 + 2);
    assert!(segment_files(&env.dir).contains(&seg(2)));
    assert_eq!(read_all(&env.dir).len(), 3);
    // Closing with nothing open is fine too.
    let env2 = Env::new("close-empty");
    let (o, _) = env2.open(big());
    o.close().unwrap();
    assert!(segment_files(&env2.dir).is_empty());
}

#[test]
fn a_crash_leaves_an_unsealed_segment_that_the_next_start_resumes() {
    let env = Env::new("resume");
    let (mut o, _) = env.open(big());
    for i in 0..3 {
        append(&mut o, T0 + i);
    }
    drop(o);
    let (mut o, rec) = env.open(big());
    assert!(rec.resumed_segment);
    assert_eq!((rec.truncated_bytes, rec.cause, rec.next_seq), (0, None, 3));
    append(&mut o, T0 + 3);
    assert_eq!(segment_files(&env.dir), [seg(0)]);
    assert_eq!(read_all(&env.dir).len(), 4);
}

/// Builds one segment of four entries and returns the end offset of each.
fn four_entry_segment(env: &Env) -> Vec<u64> {
    let (mut o, _) = env.open(big());
    for i in 0..4 {
        append(&mut o, T0 + i);
    }
    drop(o);
    (1..=4).map(|n| n * RECORD).collect()
}

#[test]
fn recovery_at_every_truncation_offset_of_the_segment() {
    let env = Env::new("crash-points");
    let ends = four_entry_segment(&env);
    let full = fs::read(env.dir.join(seg(0))).unwrap();
    assert_eq!(full.len() as u64, ends[3]);
    let work = env.root.join("work");
    for offset in 0..=full.len() as u64 {
        copy_dir(&env.dir, &work);
        let file = fs::OpenOptions::new()
            .write(true)
            .open(work.join(seg(0)))
            .unwrap();
        file.set_len(offset).unwrap();
        drop(file);
        let state = env.root.join("state-work");
        let _ = fs::remove_dir_all(&state);
        let (mut o, rec) = Outbox::open(&state, &work, node(), env.clock.clone(), big()).unwrap();

        let whole = ends.iter().filter(|e| **e <= offset).count() as u64;
        let boundary = if whole == 0 {
            0
        } else {
            ends[whole as usize - 1]
        };
        assert_eq!(rec.next_seq, whole, "offset {offset}");
        assert_eq!(rec.truncated_bytes, offset - boundary, "offset {offset}");
        assert_eq!(
            rec.cause,
            (offset > boundary).then_some(TornCause::IncompleteRecord),
            "offset {offset}"
        );
        // What is left on disk is exactly the whole records.
        let on_disk = fs::metadata(work.join(seg(0)))
            .map(|m| m.len())
            .unwrap_or(0);
        assert_eq!(on_disk, boundary, "offset {offset}");

        // The sequence continues without a gap and without reuse.
        let a = append(&mut o, T0 + 100);
        assert_eq!(a.seq, whole, "offset {offset}");
        o.close().unwrap();
        let entries = read_all(&work);
        let seqs: Vec<u64> = entries.iter().map(Entry::seq).collect();
        assert_eq!(seqs, (0..=whole).collect::<Vec<_>>(), "offset {offset}");
    }
}

#[test]
fn a_zero_filled_tail_is_cut_off_at_every_length() {
    let env = Env::new("zero-fill");
    let ends = four_entry_segment(&env);
    let work = env.root.join("work");
    for extra in 1..=300usize {
        copy_dir(&env.dir, &work);
        let path = work.join(seg(0));
        let mut bytes = fs::read(&path).unwrap();
        bytes.truncate(ends[2] as usize);
        bytes.extend(std::iter::repeat_n(0u8, extra));
        fs::write(&path, &bytes).unwrap();
        let state = env.root.join("state-work");
        let _ = fs::remove_dir_all(&state);
        let (_, rec) = Outbox::open(&state, &work, node(), env.clock.clone(), big()).unwrap();
        assert_eq!(rec.next_seq, 3, "extra {extra}");
        assert_eq!(rec.truncated_bytes, extra as u64, "extra {extra}");
        assert!(rec.cause.is_some());
        assert_eq!(fs::metadata(&path).unwrap().len(), ends[2]);
    }
}

#[test]
fn a_complete_but_undecodable_final_record_is_a_torn_tail() {
    let env = Env::new("invalid-final");
    let ends = four_entry_segment(&env);
    let path = env.dir.join(seg(0));
    let mut bytes = fs::read(&path).unwrap();
    // The version byte of the last record becomes unknown.
    bytes[ends[2] as usize + 2] = 9;
    fs::write(&path, &bytes).unwrap();
    let (_, rec) = env.open(big());
    assert_eq!(rec.cause, Some(TornCause::InvalidFinalRecord));
    assert_eq!((rec.next_seq, rec.truncated_bytes), (3, RECORD));
}

#[test]
fn damage_in_the_middle_is_an_error_and_the_file_is_left_alone() {
    let env = Env::new("middle-damage");
    let ends = four_entry_segment(&env);
    let path = env.dir.join(seg(0));
    let mut bytes = fs::read(&path).unwrap();
    bytes[ends[0] as usize + 2] = 9; // second record's version byte
    fs::write(&path, &bytes).unwrap();
    let before = fs::read(&path).unwrap();
    let err = env.try_open(big()).err().unwrap();
    assert!(matches!(
        err,
        OutboxError::Corrupt {
            kind: CorruptKind::BadRecord,
            segment: Some(0)
        }
    ));
    assert_eq!(fs::read(&path).unwrap(), before);
    // Garbage after a bad length that is not zeros is damage too.
    let mut bytes = fs::read(&path).unwrap();
    bytes.truncate(ends[0] as usize);
    bytes.extend_from_slice(&[0, 0, 7, 7, 7]);
    fs::write(&path, &bytes).unwrap();
    let err = env.try_open(big()).err().unwrap();
    assert!(matches!(
        err,
        OutboxError::Corrupt {
            kind: CorruptKind::BadRecord,
            ..
        }
    ));
}

#[test]
fn a_crash_between_sealing_and_the_checkpoint_loses_nothing() {
    let env = Env::new("crash-after-seal");
    let (mut o, _) = env.open(cfg(300, 86_400));
    for i in 0..4 {
        append(&mut o, T0 + i);
    }
    drop(o);
    // Sealed segment 0 and open segment 3. Lose the checkpoint and the open
    // segment: the sealed one alone must carry the sequence.
    fs::remove_file(env.state.join("checkpoint")).unwrap();
    fs::remove_file(env.dir.join(seg(3))).unwrap();
    let (mut o, rec) = env.open(cfg(300, 86_400));
    assert!(!rec.resumed_segment);
    assert_eq!(rec.next_seq, 3);
    assert_eq!(append(&mut o, T0 + 9).seq, 3);
    assert_eq!(read_all(&env.dir).len(), 4);
}

#[test]
fn a_crash_between_syncing_a_full_segment_and_its_digest_resumes_it() {
    let env = Env::new("crash-before-digest");
    let (mut o, _) = env.open(cfg(300, 86_400));
    for i in 0..4 {
        append(&mut o, T0 + i);
    }
    drop(o);
    fs::remove_file(env.dir.join(format!("{}.sha256", seg(0)))).unwrap();
    fs::remove_file(env.dir.join(seg(3))).unwrap();
    let (mut o, rec) = env.open(cfg(300, 86_400));
    assert!(rec.resumed_segment);
    assert_eq!(rec.next_seq, 3);
    // Full already: the next append seals it and starts segment 3 again.
    assert_eq!(append(&mut o, T0 + 9).seq, 3);
    assert!(env.dir.join(format!("{}.sha256", seg(0))).exists());
    assert_eq!(read_all(&env.dir).len(), 4);
}

#[test]
fn the_checkpoint_alone_keeps_the_sequence_after_every_segment_is_removed() {
    let env = Env::new("checkpoint-only");
    let (mut o, _) = env.open(cfg(300, 86_400));
    for i in 0..5 {
        append(&mut o, T0 + i);
    }
    o.close().unwrap();
    for name in segment_files(&env.dir) {
        fs::remove_file(env.dir.join(name)).unwrap();
    }
    let (mut o, rec) = env.open(cfg(300, 86_400));
    assert_eq!(rec.next_seq, 5);
    assert_eq!(append(&mut o, T0 + 9).seq, 5);
    assert!(segment_files(&env.dir).contains(&seg(5)));
}

#[test]
fn a_bad_checkpoint_is_refused_rather_than_guessed() {
    let env = Env::new("bad-checkpoint");
    fs::create_dir_all(&env.state).unwrap();
    fs::write(env.state.join("checkpoint"), [1u8; 15]).unwrap();
    assert!(matches!(
        env.try_open(big()).err().unwrap(),
        OutboxError::Checkpoint(_)
    ));
}

#[test]
fn the_last_sequence_numbers_are_issued_once_and_then_the_outbox_refuses() {
    let env = Env::new("exhausted");
    fs::create_dir_all(&env.state).unwrap();
    sawbones_export::Checkpoint {
        next_seq: u64::MAX - 1,
        floor: None,
    }
    .store(&env.state)
    .unwrap();
    let (mut o, _) = env.open(big());
    assert_eq!(append(&mut o, T0).seq, u64::MAX - 1);
    let r = common::reading("a/b", "q", "1", None, T0);
    assert!(matches!(
        o.append_reading(&r),
        Err(OutboxError::Exhausted(_))
    ));
}

#[test]
fn a_damaged_or_foreign_segment_is_refused_on_open() {
    // Digest mismatch on a sealed newest segment.
    let env = Env::new("digest-mismatch");
    let (mut o, _) = env.open(big());
    append(&mut o, T0);
    o.close().unwrap();
    let path = env.dir.join(seg(0));
    let mut bytes = fs::read(&path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1; // the unit byte stays valid, only the hash notices
    fs::write(&path, &bytes).unwrap();
    assert!(matches!(
        env.try_open(big()).err().unwrap(),
        OutboxError::Corrupt {
            kind: CorruptKind::DigestMismatch,
            segment: Some(0)
        }
    ));

    // A different node's entries.
    let env = Env::new("foreign-node");
    let (mut o, _) = env.open(big());
    append(&mut o, T0);
    drop(o);
    let other = NodeId::from_bytes([0x43; 16]);
    let err = Outbox::open(&env.state, &env.dir, other, env.clock.clone(), big())
        .err()
        .unwrap();
    assert!(matches!(
        err,
        OutboxError::Corrupt {
            kind: CorruptKind::ForeignNode,
            ..
        }
    ));

    // First sequence disagrees with the file name.
    let env = Env::new("first-seq");
    let (mut o, _) = env.open(big());
    append(&mut o, T0);
    drop(o);
    fs::rename(env.dir.join(seg(0)), env.dir.join(seg(5))).unwrap();
    assert!(matches!(
        env.try_open(big()).err().unwrap(),
        OutboxError::Corrupt {
            kind: CorruptKind::FirstSeqMismatch,
            segment: Some(5)
        }
    ));

    // Bad file name, orphan digest, malformed digest file, two unsealed.
    let env = Env::new("names");
    fs::create_dir_all(&env.dir).unwrap();
    fs::write(env.dir.join("seg-12.saw"), b"").unwrap();
    assert!(matches!(
        env.try_open(big()).err().unwrap(),
        OutboxError::Corrupt {
            kind: CorruptKind::BadFileName,
            ..
        }
    ));
    fs::remove_file(env.dir.join("seg-12.saw")).unwrap();
    fs::write(env.dir.join(format!("{}.sha256", seg(0))), b"x").unwrap();
    assert!(matches!(
        env.try_open(big()).err().unwrap(),
        OutboxError::Corrupt {
            kind: CorruptKind::OrphanDigest,
            ..
        }
    ));
    fs::write(env.dir.join(seg(0)), b"").unwrap();
    assert!(matches!(
        env.try_open(big()).err().unwrap(),
        OutboxError::Corrupt {
            kind: CorruptKind::BadDigestFile,
            ..
        }
    ));
    fs::remove_file(env.dir.join(format!("{}.sha256", seg(0)))).unwrap();
    fs::write(env.dir.join(seg(7)), b"").unwrap();
    assert!(matches!(
        env.try_open(big()).err().unwrap(),
        OutboxError::Corrupt {
            kind: CorruptKind::UnsealedNotNewest,
            segment: Some(0)
        }
    ));
}

#[test]
fn an_outbox_too_small_for_one_record_is_a_configuration_error() {
    let env = Env::new("config");
    assert!(matches!(
        env.try_open(cfg(264, 1)).err().unwrap(),
        OutboxError::Config
    ));
    assert!(env.try_open(cfg(265, 1)).is_ok());
}

#[test]
fn stale_temporary_files_are_removed_on_open() {
    let env = Env::new("stale-tmp");
    fs::create_dir_all(&env.dir).unwrap();
    fs::write(env.dir.join(format!("{}.sha256.tmp", seg(0))), b"half").unwrap();
    let (_, rec) = env.open(big());
    assert_eq!(rec.next_seq, 0);
    assert!(segment_files(&env.dir).is_empty());
}

#[test]
fn append_with_checks_the_entry_and_uses_no_number_on_failure() {
    let env = Env::new("append-with");
    let (mut o, _) = env.open(big());
    let parts = |node: NodeId, seq: u64| EntryParts {
        node,
        seq,
        t_rx: UtcNanos::from_unix_nanos(T0),
        t_dev: None,
        tq: TimeQuality::HostReceive,
        t_unc_ms: None,
        tsrc: TimeSource::Unknown,
        held: false,
        tier: Trust::Unverified,
        ub: UnitBasis::Unknown,
        tr: Transport::Command,
        src: "a/b".into(),
        qty: "q".into(),
        val: "1".into(),
        unit: None,
    };
    let err = o
        .append_with(|_| Err(sawbones_export::BuildError::BadValue))
        .unwrap_err();
    assert!(matches!(err, OutboxError::Build(_)));
    assert_eq!(o.next_seq(), 0);
    let err = o.append_with(|_| Entry::new(parts(node(), 9))).unwrap_err();
    assert!(matches!(err, OutboxError::EntryMismatch));
    let err = o
        .append_with(|s| Entry::new(parts(NodeId::from_bytes([1; 16]), s)))
        .unwrap_err();
    assert!(matches!(err, OutboxError::EntryMismatch));
    assert_eq!(o.next_seq(), 0);
    assert!(segment_files(&env.dir).is_empty(), "nothing was written");
    let a = o.append_with(|s| Entry::new(parts(node(), s))).unwrap();
    assert_eq!(a.seq, 0);
}

#[test]
fn the_reader_checks_each_sealed_segment_before_returning_any_of_it() {
    let env = Env::new("reader-digest");
    let (mut o, _) = env.open(cfg(300, 86_400));
    for i in 0..7 {
        append(&mut o, T0 + i);
    }
    drop(o);
    let path = env.dir.join(seg(3));
    let mut bytes = fs::read(&path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    fs::write(&path, &bytes).unwrap();
    let items: Vec<_> = read_outbox(&env.dir).unwrap().collect();
    // Segment 0 reads fine, then the damaged one is refused as a whole, and
    // the iterator stops.
    assert_eq!(items.len(), 4);
    assert!(items[..3].iter().all(Result::is_ok));
    assert!(matches!(
        items[3],
        Err(OutboxError::Corrupt {
            kind: CorruptKind::DigestMismatch,
            segment: Some(3)
        })
    ));
}

#[test]
fn the_reader_accepts_a_pruned_start_but_reports_a_missing_middle() {
    let env = Env::new("reader-gap");
    let (mut o, _) = env.open(cfg(300, 86_400));
    for i in 0..10 {
        append(&mut o, T0 + i);
    }
    o.close().unwrap();
    // Removing the oldest segment (collected and pruned) is normal.
    fs::remove_file(env.dir.join(seg(0))).unwrap();
    fs::remove_file(env.dir.join(format!("{}.sha256", seg(0)))).unwrap();
    let seqs: Vec<u64> = read_all(&env.dir).iter().map(Entry::seq).collect();
    assert_eq!(seqs, (3..10).collect::<Vec<_>>());
    // Removing a middle one is a gap.
    fs::remove_file(env.dir.join(seg(6))).unwrap();
    fs::remove_file(env.dir.join(format!("{}.sha256", seg(6)))).unwrap();
    let items: Vec<_> = read_outbox(&env.dir).unwrap().collect();
    assert_eq!(items.iter().filter(|i| i.is_ok()).count(), 3);
    assert!(matches!(
        items.last().unwrap(),
        Err(OutboxError::Corrupt {
            kind: CorruptKind::SeqGap,
            segment: Some(9)
        })
    ));
}

fn frame(e: &Entry) -> Vec<u8> {
    let b = e.encode();
    let mut out = (b.len() as u16).to_be_bytes().to_vec();
    out.extend_from_slice(&b);
    out
}

fn hand_entry(seq: u64, t: i64, node: NodeId) -> Entry {
    Entry::new(EntryParts {
        node,
        seq,
        t_rx: UtcNanos::from_unix_nanos(t),
        t_dev: None,
        tq: TimeQuality::HostReceive,
        t_unc_ms: None,
        tsrc: TimeSource::Unknown,
        held: false,
        tier: Trust::Unverified,
        ub: UnitBasis::Unknown,
        tr: Transport::Command,
        src: "a/b".into(),
        qty: "q".into(),
        val: "1".into(),
        unit: None,
    })
    .unwrap()
}

#[test]
fn the_reader_refuses_files_a_correct_writer_would_never_make() {
    let check = |name: &str, entries: Vec<Entry>, want: CorruptKind| {
        let env = Env::new(name);
        fs::create_dir_all(&env.dir).unwrap();
        let bytes: Vec<u8> = entries.iter().flat_map(frame).collect();
        fs::write(env.dir.join(seg(0)), bytes).unwrap();
        let items: Vec<_> = read_outbox(&env.dir).unwrap().collect();
        match items.last().unwrap() {
            Err(OutboxError::Corrupt { kind, .. }) => assert_eq!(*kind, want, "{name}"),
            other => panic!("{name}: {other:?}"),
        }
    };
    check(
        "gap",
        vec![hand_entry(0, 1, node()), hand_entry(2, 2, node())],
        CorruptKind::SeqGap,
    );
    check(
        "repeat",
        vec![hand_entry(0, 1, node()), hand_entry(0, 2, node())],
        CorruptKind::SeqGap,
    );
    check(
        "back",
        vec![hand_entry(0, 5, node()), hand_entry(1, 4, node())],
        CorruptKind::TimeWentBack,
    );
    check(
        "node-change",
        vec![
            hand_entry(0, 1, node()),
            hand_entry(1, 2, NodeId::from_bytes([1; 16])),
        ],
        CorruptKind::ForeignNode,
    );
    check(
        "start",
        vec![hand_entry(1, 1, node())],
        CorruptKind::FirstSeqMismatch,
    );
}

#[test]
fn the_reader_stops_at_the_live_tail_of_an_unsealed_segment() {
    let env = Env::new("reader-live");
    let ends = four_entry_segment(&env);
    let path = env.dir.join(seg(0));
    let bytes = fs::read(&path).unwrap();
    fs::write(&path, &bytes[..(ends[2] + 30) as usize]).unwrap();
    assert_eq!(read_all(&env.dir).len(), 3);
    // The reader does not repair: the file is as it was.
    assert_eq!(fs::metadata(&path).unwrap().len(), ends[2] + 30);
}

#[test]
fn reading_a_missing_directory_is_an_error_and_an_empty_one_is_empty() {
    let env = Env::new("reader-missing");
    assert!(matches!(
        read_outbox(&env.root.join("nope")),
        Err(OutboxError::Io(..))
    ));
    fs::create_dir_all(&env.dir).unwrap();
    assert!(read_all(&env.dir).is_empty());
}

#[test]
fn no_outside_text_reaches_the_files_or_the_errors() {
    let env = Env::new("no-text");
    let (mut o, _) = env.open(big());
    append(&mut o, T0);
    o.close().unwrap();
    for name in segment_files(&env.dir) {
        let bytes = fs::read(env.dir.join(name)).unwrap();
        for needle in [
            &b"synthetic-endpoint"[..],
            b"SYNTHETIC RAW PAYLOAD",
            b"synthetic/topic",
        ] {
            assert!(!bytes.windows(needle.len()).any(|w| w == needle));
        }
    }
}
