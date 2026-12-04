//! The host's taint latch (S.C.R.U.B. for the bench MVP).
//!
//! [`HostLatch`] is one latch. `saw-bench daemon` keeps one per principal in
//! [`PrincipalLatches`]: outside text returned on any connection of a
//! principal trips that principal's latch for every connection it has, now
//! and later, and no other principal's (owner's decision 9, design section
//! 3). What a restart does is stated on [`PrincipalLatches`].
//!
//! The bench MVP has no actions, so nothing waits on this latch today. It is
//! kept so every result says, in the same host line `sawbones-mcp` writes,
//! whether outside content has reached the agent, and so the first action
//! added later inherits a latch that is already tripped. It starts tripped
//! (by the host's start) and nothing in the bench MVP clears it: there is no
//! arm cycle and no lease.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use sawbones_mcp::{origin_name, origin_word, Latch, LatchView};
use sawbones_supervisor::Origin;

/// What tripped the latch last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tripped {
    /// The host started. Nothing has cleared it since.
    HostStart,
    /// The daemon restarted after outside content had reached this
    /// principal (or after the record of it could not be read). Nothing has
    /// cleared it since; the restart did not.
    Carried,
    /// Outside content of this origin entered a result in this turn.
    Input {
        /// Where the content came from.
        origin: Origin,
        /// The turn (one `tools/call`) it entered, counted from 1.
        turn: u64,
    },
}

/// The host's latch.
#[derive(Debug, Clone)]
pub struct HostLatch {
    tripped: Tripped,
    turns: u64,
    open: Option<u64>,
}

impl Default for HostLatch {
    fn default() -> Self {
        Self::new()
    }
}

impl HostLatch {
    /// A latch tripped by the host's start, with no turn open.
    #[must_use]
    pub const fn new() -> Self {
        HostLatch {
            tripped: Tripped::HostStart,
            turns: 0,
            open: None,
        }
    }

    /// A latch tripped by outside content read before a daemon restart.
    #[must_use]
    pub const fn carried() -> Self {
        HostLatch {
            tripped: Tripped::Carried,
            turns: 0,
            open: None,
        }
    }

    /// Opens a turn and returns its number.
    pub fn begin_turn(&mut self) -> u64 {
        self.turns = self.turns.saturating_add(1);
        self.open = Some(self.turns);
        self.turns
    }

    /// Closes the open turn.
    pub fn end_turn(&mut self) {
        self.open = None;
    }

    /// The open turn, if any.
    #[must_use]
    pub const fn open_turn(&self) -> Option<u64> {
        self.open
    }

    /// How many turns have been opened.
    #[must_use]
    pub const fn turns(&self) -> u64 {
        self.turns
    }

    /// What tripped it last.
    #[must_use]
    pub const fn tripped(&self) -> Tripped {
        self.tripped
    }
}

impl Latch for HostLatch {
    fn taint(&mut self, origin: Origin) {
        self.tripped = Tripped::Input {
            origin,
            turn: self.open.unwrap_or(0),
        };
    }

    fn latch_line(&self) -> String {
        let by = match self.tripped {
            Tripped::HostStart => "host start".to_owned(),
            Tripped::Carried => {
                "outside content read before the daemon's last restart (carried over)".to_owned()
            }
            Tripped::Input { origin, turn } => format!("{} in turn {turn}", origin_name(origin)),
        };
        format!(
            "latch: tripped by {by}; the bench MVP has no actions, so nothing waits on it, and nothing here clears it"
        )
    }

    fn view(&self) -> LatchView {
        let (by, turn) = match self.tripped {
            Tripped::HostStart => ("host_start", None),
            Tripped::Carried => ("carried_over", None),
            Tripped::Input { origin, turn } => (origin_word(origin), (turn > 0).then_some(turn)),
        };
        LatchView {
            tripped: true,
            by,
            turn,
        }
    }
}

/// The file in the state directory that remembers which principals have
/// read outside content.
pub const LATCH_FILE: &str = "latch-state";
const LATCH_HEADER: &str = "saw-bench latch-state v1";
const LATCH_FILE_MAX: u64 = 4096;

const fn origin_token(o: Origin) -> &'static str {
    match o {
        Origin::Device => "device",
        Origin::Plugin => "plugin",
        Origin::File => "file",
        Origin::Page => "page",
        Origin::Image => "image",
        Origin::Speech => "speech",
        Origin::Note => "note",
    }
}

/// The token kept for a principal whose record could not be read: it stays in
/// the record, for every configured principal, until the owner deletes the
/// file (see [`PrincipalLatches`]).
const CARRIED_TOKEN: &str = "carried";

fn known_token(t: &str) -> Option<&'static str> {
    Some(match t {
        "device" => "device",
        "plugin" => "plugin",
        "file" => "file",
        "page" => "page",
        "image" => "image",
        "speech" => "speech",
        "note" => "note",
        CARRIED_TOKEN => CARRIED_TOKEN,
        _ => return None,
    })
}

/// What the state directory remembers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Remembered {
    /// No record: nothing has been tainted since the directory was made.
    Nothing,
    /// A record of these principals and the kinds of outside content each
    /// read.
    Record(BTreeMap<String, BTreeSet<&'static str>>),
    /// A record exists and cannot be trusted (unreadable, too large, not
    /// ours, a link, loose permissions, or not in the expected form). Every
    /// principal is treated as tainted.
    Unreadable,
}

/// Reads the latch record under `state_dir`. Never fails open: anything
/// other than an absent file or a well-formed private regular file owned by
/// this user is [`Remembered::Unreadable`].
#[must_use]
pub fn read_record(state_dir: &Path, my_uid: u32) -> Remembered {
    use std::os::unix::fs::MetadataExt;
    let path = state_dir.join(LATCH_FILE);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Remembered::Nothing,
        Err(_) => return Remembered::Unreadable,
    };
    if !meta.file_type().is_file()
        || meta.uid() != my_uid
        || meta.mode() & 0o077 != 0
        || meta.len() > LATCH_FILE_MAX
    {
        return Remembered::Unreadable;
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Remembered::Unreadable;
    };
    let mut lines = text.lines();
    if lines.next() != Some(LATCH_HEADER) {
        return Remembered::Unreadable;
    }
    let mut map: BTreeMap<String, BTreeSet<&'static str>> = BTreeMap::new();
    for line in lines {
        let Some((name, token)) = line.split_once(' ') else {
            return Remembered::Unreadable;
        };
        let Some(token) = known_token(token) else {
            return Remembered::Unreadable;
        };
        if crate::daemon_config::Principal::new(name).is_none() {
            return Remembered::Unreadable;
        }
        map.entry(name.to_owned()).or_default().insert(token);
    }
    Remembered::Record(map)
}

/// One latch per principal, and the record that makes a restart keep what it
/// saw.
///
/// **What a restart does (design silent; this is the fail-closed reading,
/// open to veto).** The design says approvals and leases die at a restart and
/// says nothing of the latch itself. Here every principal's latch starts
/// tripped, as `HostLatch::new` always did, and a principal that had read
/// outside content before the restart (or whose record cannot be read) starts
/// as [`Tripped::Carried`]. Nothing in the bench MVP clears a latch, so the
/// restart cannot either; the record is there so that a later clear
/// (an arm cycle, a signature after the taint) must be a deliberate act and
/// not a side effect of restarting the daemon. The record is written the
/// first time each principal reads each kind of outside content, so the
/// writes are few and a client cannot make more of them.
///
/// **A record that cannot be read** taints every configured principal, and
/// the record written in its place holds a `carried` entry for every one of
/// them, so a second restart finds every principal still tainted. Only the
/// owner clears it, by deleting the file (`latch-state` in the state
/// directory) after looking at why it was bad. **A record that cannot be
/// written** is not allowed to lose a taint: [`PrincipalLatches::after_call`]
/// says so, and the daemon then does not send the outside text.
///
/// The record is keyed by principal *name*: renaming a principal in the
/// configuration (same user id, new name) gives the new name a fresh latch.
#[derive(Debug)]
pub struct PrincipalLatches {
    latches: BTreeMap<String, HostLatch>,
    record: BTreeMap<String, BTreeSet<&'static str>>,
    /// What the file on disk holds, as far as this daemon knows.
    durable: BTreeMap<String, BTreeSet<&'static str>>,
    unreadable: bool,
    dir: Option<PathBuf>,
    dirty: bool,
    /// Writes of the record that failed (kept for tests and the log).
    pub write_failures: u64,
}

impl PrincipalLatches {
    /// Latches for `principals`, starting from `remembered`, persisting to
    /// `dir` when it is given.
    pub fn new<'a>(
        principals: impl IntoIterator<Item = &'a str>,
        remembered: Remembered,
        dir: Option<PathBuf>,
    ) -> Self {
        let names: Vec<&str> = principals.into_iter().collect();
        let (record, durable, unreadable) = match remembered {
            Remembered::Nothing => (BTreeMap::new(), BTreeMap::new(), false),
            Remembered::Record(m) => (m.clone(), m, false),
            Remembered::Unreadable => {
                // Every principal is remembered as tainted until the owner
                // looks: the file written in place of the bad one says so.
                let seeded = names
                    .iter()
                    .map(|n| ((*n).to_owned(), BTreeSet::from([CARRIED_TOKEN])))
                    .collect();
                (seeded, BTreeMap::new(), true)
            }
        };
        let latches = names
            .into_iter()
            .map(|name| {
                let carried = unreadable || record.contains_key(name);
                let l = if carried {
                    HostLatch::carried()
                } else {
                    HostLatch::new()
                };
                (name.to_owned(), l)
            })
            .collect();
        PrincipalLatches {
            latches,
            record,
            durable,
            unreadable,
            dir,
            // An unreadable record is replaced by the next write so that it
            // does not stay unreadable for ever.
            dirty: unreadable,
            write_failures: 0,
        }
    }

    /// The latch of `name`, if `name` is a configured principal.
    pub fn get_mut(&mut self, name: &str) -> Option<&mut HostLatch> {
        self.latches.get_mut(name)
    }

    /// Every configured principal's name and what tripped its latch, in
    /// name order: what `orient` shows to each of them. Host data only.
    #[must_use]
    pub fn summaries(&self) -> Vec<(String, Tripped)> {
        self.latches
            .iter()
            .map(|(name, l)| (name.clone(), l.tripped()))
            .collect()
    }

    /// The latch of `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&HostLatch> {
        self.latches.get(name)
    }

    /// Whether the record could not be trusted at start.
    #[must_use]
    pub const fn started_unreadable(&self) -> bool {
        self.unreadable
    }

    /// Called after a call made for `name`: if its latch now names outside
    /// content of a kind the record does not hold, remembers it, and writes
    /// the record (retrying a write that failed earlier).
    ///
    /// Returns whether it is safe to send what the call returned: `false`
    /// when this call returned outside content (it tripped the latch in the
    /// turn just ended) whose kind is not in the record on disk, so a restart
    /// would forget it. The daemon then sends a fixed host error instead of
    /// the outside text. A call that returned no outside text is safe to send
    /// whatever the state of the record.
    pub fn after_call(&mut self, name: &str) -> bool {
        let tripped = self.latches.get(name).map(HostLatch::tripped);
        if let Some(Tripped::Input { origin, .. }) = tripped {
            if self
                .record
                .entry(name.to_owned())
                .or_default()
                .insert(origin_token(origin))
            {
                self.dirty = true;
            }
        }
        if self.dirty {
            match self.persist() {
                Ok(()) => {
                    self.dirty = false;
                    self.durable = self.record.clone();
                }
                Err(()) => {
                    self.write_failures = self.write_failures.saturating_add(1);
                }
            }
        }
        let turns = self.latches.get(name).map_or(0, HostLatch::turns);
        match tripped {
            Some(Tripped::Input { origin, turn }) if turn == turns => self
                .durable
                .get(name)
                .is_some_and(|s| s.contains(origin_token(origin))),
            _ => true,
        }
    }

    /// Whether the record has a change it could not write.
    #[must_use]
    pub const fn record_failing(&self) -> bool {
        self.dirty
    }

    fn persist(&self) -> Result<(), ()> {
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        let mut text = String::from(LATCH_HEADER);
        text.push('\n');
        for (name, tokens) in &self.record {
            for t in tokens {
                text.push_str(name);
                text.push(' ');
                text.push_str(t);
                text.push('\n');
            }
        }
        let tmp = dir.join(format!("{LATCH_FILE}.tmp"));
        let _ = std::fs::remove_file(&tmp);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut f = opts.open(&tmp).map_err(|_| ())?;
        f.write_all(text.as_bytes()).map_err(|_| ())?;
        f.sync_all().map_err(|_| ())?;
        drop(f);
        std::fs::rename(&tmp, dir.join(LATCH_FILE)).map_err(|_| ())?;
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_tripped_and_names_the_turn_that_tripped_it() {
        let mut l = HostLatch::new();
        assert_eq!(l.tripped(), Tripped::HostStart);
        assert!(l.latch_line().starts_with("latch: tripped by host start;"));
        assert_eq!(l.begin_turn(), 1);
        assert_eq!(l.open_turn(), Some(1));
        l.end_turn();
        assert_eq!(l.begin_turn(), 2);
        l.taint(Origin::Device);
        assert_eq!(
            l.tripped(),
            Tripped::Input {
                origin: Origin::Device,
                turn: 2
            }
        );
        assert!(l
            .latch_line()
            .starts_with("latch: tripped by device input in turn 2;"));
        l.end_turn();
        assert_eq!(l.open_turn(), None);
        // A later turn without outside content leaves the record as it was.
        l.begin_turn();
        l.end_turn();
        assert!(l.latch_line().contains("in turn 2"));
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("latch-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn uid() -> u32 {
        crate::peer::current_uid()
    }

    #[test]
    fn one_principal_tainted_leaves_the_others_alone() {
        let mut l = PrincipalLatches::new(["a", "b"], Remembered::Nothing, None);
        {
            let a = l.get_mut("a").unwrap();
            a.begin_turn();
            a.taint(Origin::Device);
            a.end_turn();
        }
        assert!(l.get("a").unwrap().latch_line().contains("device input"));
        assert_eq!(l.get("b").unwrap().tripped(), Tripped::HostStart);
        assert!(l.get_mut("c").is_none());
    }

    #[test]
    fn a_taint_is_written_once_per_kind_and_survives_a_restart_as_tripped() {
        let dir = tmp("persist");
        let mut l = PrincipalLatches::new(["a", "b"], Remembered::Nothing, Some(dir.clone()));
        for _ in 0..3 {
            let a = l.get_mut("a").unwrap();
            a.begin_turn();
            a.taint(Origin::Device);
            a.end_turn();
            l.after_call("a");
        }
        assert_eq!(l.write_failures, 0);
        let text = std::fs::read_to_string(dir.join(LATCH_FILE)).unwrap();
        assert_eq!(text, "saw-bench latch-state v1\na device\n");
        let again = PrincipalLatches::new(["a", "b"], read_record(&dir, uid()), Some(dir.clone()));
        assert_eq!(again.get("a").unwrap().tripped(), Tripped::Carried);
        assert!(again.get("a").unwrap().latch_line().starts_with(
            "latch: tripped by outside content read before the daemon's last restart"
        ));
        // Still tripped for the one that read nothing, and not carried.
        assert_eq!(again.get("b").unwrap().tripped(), Tripped::HostStart);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_record_that_cannot_be_trusted_taints_everyone() {
        let dir = tmp("bad");
        let f = dir.join(LATCH_FILE);
        for bad in [
            "garbage\n",
            "saw-bench latch-state v1\na nonsense\n",
            "saw-bench latch-state v1\nbad name device\n",
            "saw-bench latch-state v1\nnoseparator\n",
            "",
        ] {
            std::fs::write(&f, bad).unwrap();
            std::fs::set_permissions(&f, std::os::unix::fs::PermissionsExt::from_mode(0o600))
                .unwrap();
            assert_eq!(read_record(&dir, uid()), Remembered::Unreadable, "{bad:?}");
        }
        // Loose permissions, a link, a directory and a wrong owner.
        std::fs::write(&f, "saw-bench latch-state v1\n").unwrap();
        std::fs::set_permissions(&f, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
        assert_eq!(read_record(&dir, uid()), Remembered::Unreadable);
        std::fs::set_permissions(&f, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        assert_eq!(
            read_record(&dir, uid().wrapping_add(1)),
            Remembered::Unreadable
        );
        assert!(matches!(read_record(&dir, uid()), Remembered::Record(_)));
        std::fs::remove_file(&f).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", &f).unwrap();
        assert_eq!(read_record(&dir, uid()), Remembered::Unreadable);
        std::fs::remove_file(&f).unwrap();
        std::fs::create_dir(&f).unwrap();
        assert_eq!(read_record(&dir, uid()), Remembered::Unreadable);
        std::fs::remove_dir(&f).unwrap();
        assert_eq!(read_record(&dir, uid()), Remembered::Nothing);

        let l = PrincipalLatches::new(["a", "b"], Remembered::Unreadable, None);
        assert!(l.started_unreadable());
        assert_eq!(l.get("a").unwrap().tripped(), Tripped::Carried);
        assert_eq!(l.get("b").unwrap().tripped(), Tripped::Carried);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_write_is_counted_and_retried_and_the_latch_stays_tripped() {
        let dir = tmp("fail").join("missing");
        let mut l = PrincipalLatches::new(["a"], Remembered::Nothing, Some(dir.clone()));
        let a = l.get_mut("a").unwrap();
        a.begin_turn();
        a.taint(Origin::File);
        a.end_turn();
        l.after_call("a");
        l.after_call("a");
        assert_eq!(l.write_failures, 2);
        assert!(matches!(
            l.get("a").unwrap().tripped(),
            Tripped::Input { .. }
        ));
        std::fs::create_dir_all(&dir).unwrap();
        l.after_call("a");
        assert_eq!(l.write_failures, 2);
        assert!(dir.join(LATCH_FILE).exists());
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn review_369_1_an_unreadable_record_keeps_everyone_tainted_over_a_second_restart() {
        let dir = tmp("two-restarts");
        std::fs::write(dir.join(LATCH_FILE), "garbage\n").unwrap();
        std::fs::set_permissions(
            dir.join(LATCH_FILE),
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .unwrap();
        // Start 1: unreadable, so everyone is carried; the first call (of
        // anyone, reading nothing outside) rewrites the record.
        let mut one =
            PrincipalLatches::new(["a", "b"], read_record(&dir, uid()), Some(dir.clone()));
        assert!(one.started_unreadable());
        assert!(one.after_call("a"));
        // Start 2: the record is now readable, and still holds both.
        let two = PrincipalLatches::new(["a", "b"], read_record(&dir, uid()), Some(dir.clone()));
        assert!(!two.started_unreadable());
        assert_eq!(two.get("a").unwrap().tripped(), Tripped::Carried);
        assert_eq!(two.get("b").unwrap().tripped(), Tripped::Carried);
        // Start 3, after a call that read outside text: still both.
        let mut two = two;
        let a = two.get_mut("a").unwrap();
        a.begin_turn();
        a.taint(Origin::Device);
        a.end_turn();
        assert!(two.after_call("a"));
        let three = PrincipalLatches::new(["a", "b"], read_record(&dir, uid()), None);
        assert_eq!(three.get("b").unwrap().tripped(), Tripped::Carried);
        // Only the owner deleting the file clears it.
        std::fs::remove_file(dir.join(LATCH_FILE)).unwrap();
        let clear = PrincipalLatches::new(["a", "b"], read_record(&dir, uid()), None);
        assert_eq!(clear.get("b").unwrap().tripped(), Tripped::HostStart);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn review_369_2_a_call_whose_taint_could_not_be_written_is_not_safe_to_send() {
        let dir = tmp("nosend").join("missing");
        let mut l = PrincipalLatches::new(["a", "b"], Remembered::Nothing, Some(dir.clone()));
        // Nothing outside read: nothing to lose, so it is safe.
        assert!(l.after_call("b"));
        let a = l.get_mut("a").unwrap();
        a.begin_turn();
        a.taint(Origin::File);
        a.end_turn();
        assert!(!l.after_call("a"), "taint not on disk: do not send");
        assert!(l.record_failing());
        // A call that returned no outside text (a later turn that tainted
        // nothing) is still sent.
        let a = l.get_mut("a").unwrap();
        a.begin_turn();
        a.end_turn();
        assert!(l.after_call("a"));
        assert!(l.record_failing());
        // Another call with outside text, still not on disk.
        let a = l.get_mut("a").unwrap();
        a.begin_turn();
        a.taint(Origin::File);
        a.end_turn();
        assert!(!l.after_call("a"), "still not on disk");
        // The disk comes back: the retry writes it, and the call is safe.
        std::fs::create_dir_all(&dir).unwrap();
        let a = l.get_mut("a").unwrap();
        a.begin_turn();
        a.taint(Origin::File);
        a.end_turn();
        assert!(l.after_call("a"));
        assert!(!l.record_failing());
        assert!(dir.join(LATCH_FILE).exists());
        // A different kind of outside text is its own entry.
        let a = l.get_mut("a").unwrap();
        a.begin_turn();
        a.taint(Origin::Device);
        a.end_turn();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!l.after_call("a"));
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }
}
