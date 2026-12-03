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

use sawbones_mcp::{origin_name, Latch};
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

fn token_origin(t: &str) -> Option<Origin> {
    Some(match t {
        "device" => Origin::Device,
        "plugin" => Origin::Plugin,
        "file" => Origin::File,
        "page" => Origin::Page,
        "image" => Origin::Image,
        "speech" => Origin::Speech,
        "note" => Origin::Note,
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
        let Some(origin) = token_origin(token) else {
            return Remembered::Unreadable;
        };
        if crate::daemon_config::Principal::new(name).is_none() {
            return Remembered::Unreadable;
        }
        map.entry(name.to_owned())
            .or_default()
            .insert(origin_token(origin));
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
#[derive(Debug)]
pub struct PrincipalLatches {
    latches: BTreeMap<String, HostLatch>,
    record: BTreeMap<String, BTreeSet<&'static str>>,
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
        let (record, unreadable) = match remembered {
            Remembered::Nothing => (BTreeMap::new(), false),
            Remembered::Record(m) => (m, false),
            Remembered::Unreadable => (BTreeMap::new(), true),
        };
        let latches = principals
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
    /// content of a kind the record does not hold, remembers it. Persisting
    /// is retried at the next call while a write has failed.
    pub fn after_call(&mut self, name: &str) {
        if let Some(Tripped::Input { origin, .. }) = self.latches.get(name).map(HostLatch::tripped)
        {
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
                Ok(()) => self.dirty = false,
                Err(()) => {
                    self.write_failures = self.write_failures.saturating_add(1);
                }
            }
        }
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
}
