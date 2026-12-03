//! Checking the owner's signature: the sealed [`Verifier`] trait, the real
//! [`SshKeygenVerifier`] and the fixed-argument runner it uses.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use sawbones_reading::Ident;

use crate::hex;
use crate::sshsig::{self, short_type_name};

/// Most bytes kept from each of the verifier's output streams. More is a
/// refusal.
pub const MAX_TOOL_OUTPUT_BYTES: usize = 4096;

/// How long `ssh-keygen` may run unless the caller says otherwise.
pub const DEFAULT_VERIFY_DEADLINE: Duration = Duration::from_secs(5);

/// Most bytes of an allowed-signers file.
pub const MAX_ALLOWED_SIGNERS_BYTES: usize = 64 * 1024;

/// Who signed, as the verifier found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    /// The principal named in the allowed-signers file.
    pub principal: Ident,
    /// The signing key's fingerprint (`SHA256:...`).
    pub fingerprint: String,
}

/// Why a verifier did not say yes. No variant carries tool output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum VerifyError {
    /// The signature's key is not in the allowed-signers file.
    #[error("the signing key is not an allowed signer")]
    UnknownSigner,
    /// The tool ran and said no (non-zero exit status).
    #[error("the signature did not verify")]
    NotVerified,
    /// The tool said yes for another key than the one in the signature.
    #[error("the verified key is not the signature's key")]
    FingerprintMismatch,
    /// The signature could not be read for the pre-checks.
    #[error("the signature is malformed")]
    Malformed,
    /// The tool did not finish before its deadline and was killed.
    #[error("the verifier timed out")]
    Timeout,
    /// The tool wrote more than [`MAX_TOOL_OUTPUT_BYTES`] on a stream.
    #[error("the verifier wrote too much output")]
    OutputTooLarge,
    /// The tool exited 0 but its output was not the one success line.
    #[error("the verifier's output was not recognised")]
    UnexpectedOutput,
    /// The tool could not be run.
    #[error("the verifier could not be run")]
    Unavailable,
}

mod sealed {
    pub trait Sealed {}
}

/// Checks a signature over a message in a namespace.
///
/// Sealed: only [`SshKeygenVerifier`] (and this crate's own test double)
/// implement it, so host code cannot plug in a verifier that says yes to
/// everything.
pub trait Verifier: sealed::Sealed {
    /// Verifies `armored` over exactly `message` in `namespace`.
    fn verify(
        &self,
        namespace: &str,
        message: &[u8],
        armored: &str,
    ) -> Result<Verified, VerifyError>;
}

/// Why an [`SshKeygenVerifier`] could not be set up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SetupError {
    /// The program path is not absolute or is not a file.
    #[error("the verifier program must be an absolute path to a file")]
    BadProgram,
    /// The allowed-signers file could not be read.
    #[error("the allowed-signers file could not be read")]
    AllowedSignersUnreadable,
    /// The bench process could change the allowed-signers file: it, or a
    /// directory between it and `/`, is owned by the process's user, or is
    /// writable by a group the process is in, or by everyone.
    #[error("the bench process could change the allowed-signers file")]
    AllowedSignersWritable,
    /// The allowed-signers path is a symbolic link.
    #[error("the allowed-signers path is a symbolic link")]
    AllowedSignersLink,
    /// One of the bench process's user ids (real, effective, saved or
    /// filesystem) is 0: it is root or can become root again, and root can
    /// always rewrite the allowed-signers file. The bench runs as its own
    /// non-root user.
    #[error("the bench process must not run as root or be able to become root")]
    BenchIsRoot,
    /// The bench process holds a capability (in its inheritable,
    /// permitted, effective or ambient set). Any capability is refused.
    #[error("the bench process must hold no capabilities")]
    BenchHasCapabilities,
    /// The allowed-signers file, or a directory above it, carries a POSIX
    /// access-control list, which can grant write the mode bits do not
    /// show.
    #[error("the allowed-signers file or a directory above it has an access-control list")]
    AllowedSignersAcl,
    /// `/proc/self/status` could not be read or parsed, so the process's
    /// ids and capabilities are unknown.
    #[error("the process's ids and capabilities could not be read")]
    ProcessStatusUnreadable,
    /// The allowed-signers file is too large, malformed, lists no key for
    /// the principal, or a line does not limit its key to our namespace.
    #[error("the allowed-signers file is not in the accepted form")]
    AllowedSignersMalformed,
    /// The work directory is not an existing directory, or is writable by
    /// group or others.
    #[error("the work directory must exist and be private")]
    BadWorkDir,
}

/// Verifies with OpenSSH's `ssh-keygen -Y verify`, run through a fixed
/// argument list: no shell, an empty environment, working directory `/`,
/// output capped, a deadline.
#[derive(Debug)]
pub struct SshKeygenVerifier {
    program: PathBuf,
    allowed_signers: PathBuf,
    principal: Ident,
    fingerprints: BTreeSet<String>,
    work_dir: PathBuf,
    deadline: Duration,
}

impl sealed::Sealed for SshKeygenVerifier {}

static NEXT_SIG_FILE: AtomicU64 = AtomicU64::new(0);

/// Reads and checks an allowed-signers file: each non-comment line is
/// `<principal> namespaces="sawbones-serial-send" <key type> <base64> [comment]`.
/// Returns the fingerprints listed for `principal`.
fn allowed_fingerprints(text: &str, principal: &Ident) -> Result<BTreeSet<String>, SetupError> {
    let bad = SetupError::AllowedSignersMalformed;
    let want_option = format!("namespaces=\"{}\"", crate::NAMESPACE);
    let mut found = BTreeSet::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut words = line.split_ascii_whitespace();
        let (Some(who), Some(option), Some(key_type), Some(b64)) =
            (words.next(), words.next(), words.next(), words.next())
        else {
            return Err(bad);
        };
        if option != want_option {
            return Err(bad);
        }
        let blob = hex::base64_decode(b64.as_bytes()).ok_or(bad)?;
        let info_type = {
            // The blob starts with its own type name.
            let n = blob
                .get(..4)
                .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
                .ok_or(bad)?;
            blob.get(4..4 + n).ok_or(bad)?
        };
        if info_type != key_type.as_bytes() {
            return Err(bad);
        }
        if who == principal.as_str() {
            found.insert(sshsig::fingerprint(&blob));
        }
    }
    if found.is_empty() {
        return Err(bad);
    }
    Ok(found)
}

/// What a path is, for the allowed-signers protection check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NodeKind {
    File,
    Dir,
    Link,
    Other,
}

/// The facts the protection check needs about one path: owner, group,
/// permission bits and kind (from `lstat`), and whether it carries a POSIX
/// access-control list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NodeFacts {
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) mode: u32,
    pub(crate) kind: NodeKind,
    /// A `system.posix_acl_access` attribute is present. An ACL can grant
    /// write that the mode bits do not show.
    pub(crate) acl: bool,
}

impl NodeFacts {
    fn of(path: &Path) -> Result<Self, SetupError> {
        let m = fs::symlink_metadata(path).map_err(|_| SetupError::AllowedSignersUnreadable)?;
        let t = m.file_type();
        let kind = if t.is_symlink() {
            NodeKind::Link
        } else if t.is_file() {
            NodeKind::File
        } else if t.is_dir() {
            NodeKind::Dir
        } else {
            NodeKind::Other
        };
        Ok(Self {
            uid: m.uid(),
            gid: m.gid(),
            mode: m.mode() & 0o7777,
            kind,
            acl: has_access_acl(path)?,
        })
    }
}

/// Whether `path` (not followed) carries a POSIX access ACL. A filesystem
/// without extended attributes has none.
#[cfg(target_os = "linux")]
fn has_access_acl(path: &Path) -> Result<bool, SetupError> {
    use rustix::io::Errno;
    match rustix::fs::lgetxattr_query(path, "system.posix_acl_access") {
        Ok(_) => Ok(true),
        Err(Errno::NODATA) | Err(Errno::NOTSUP) => Ok(false),
        Err(_) => Err(SetupError::AllowedSignersUnreadable),
    }
}

/// Off Linux the bench never runs (every port open fails); no ACL check.
#[cfg(not(target_os = "linux"))]
fn has_access_acl(_path: &Path) -> Result<bool, SetupError> {
    Ok(false)
}

/// The kernel's name for the inheritable capability set's line in
/// `/proc/self/status`, written in two parts so the spell checker does not
/// read it as a typo.
const INHERITABLE: &str = concat!("CapI", "nh");

/// Who the process is and what it may do, from `/proc/self/status`: the
/// real, effective, saved and filesystem user and group ids, the
/// supplementary groups, and the inheritable, permitted, effective and
/// ambient capability sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessFacts {
    pub(crate) uids: [u32; 4],
    pub(crate) gids: [u32; 4],
    pub(crate) groups: Vec<u32>,
    pub(crate) cap_inheritable: u64,
    pub(crate) cap_permitted: u64,
    pub(crate) cap_effective: u64,
    pub(crate) cap_ambient: u64,
}

impl ProcessFacts {
    /// Parses the text of `/proc/<pid>/status`. Strict: the `Uid:`, `Gid:`,
    /// `Groups:` lines and the four capability-set lines (inheritable,
    /// permitted, effective, ambient; not the bounding set) must
    /// each appear exactly once and parse exactly (four decimal ids; any
    /// number of decimal groups; 16 hex digits per set). Anything else is
    /// `None`, which refuses.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let mut seen = std::collections::BTreeMap::new();
        for line in text.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            if matches!(
                key,
                "Uid" | "Gid" | "Groups" | INHERITABLE | "CapPrm" | "CapEff" | "CapAmb"
            ) && seen.insert(key, value).is_some()
            {
                return None;
            }
        }
        let decimal = |t: &str| -> Option<u32> {
            if t.is_empty() || t.len() > 10 || !t.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            t.parse().ok()
        };
        let ids = |key: &str| -> Option<[u32; 4]> {
            let v: Vec<u32> = seen
                .get(key)?
                .split_ascii_whitespace()
                .map(decimal)
                .collect::<Option<_>>()?;
            v.try_into().ok()
        };
        let caps = |key: &str| -> Option<u64> {
            let t = seen.get(key)?.trim_matches(|c| c == ' ' || c == '\t');
            if t.len() != 16 || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            u64::from_str_radix(t, 16).ok()
        };
        Some(Self {
            uids: ids("Uid")?,
            gids: ids("Gid")?,
            groups: seen
                .get("Groups")?
                .split_ascii_whitespace()
                .map(decimal)
                .collect::<Option<_>>()?,
            cap_inheritable: caps(INHERITABLE)?,
            cap_permitted: caps("CapPrm")?,
            cap_effective: caps("CapEff")?,
            cap_ambient: caps("CapAmb")?,
        })
    }

    /// The running process, read from `/proc/self/status`.
    fn current() -> Result<Self, SetupError> {
        let text = fs::read_to_string("/proc/self/status")
            .map_err(|_| SetupError::ProcessStatusUnreadable)?;
        Self::parse(&text).ok_or(SetupError::ProcessStatusUnreadable)
    }

    /// Every group the process is in or can switch to.
    fn all_groups(&self) -> impl Iterator<Item = u32> + '_ {
        self.gids.iter().chain(&self.groups).copied()
    }
}

/// Whether the process could change `n`: one of its user ids owns it (an
/// owner can always change the mode, and a process can switch to its real
/// or saved id), or a group it is in may write it, or everyone may.
fn changeable(p: &ProcessFacts, n: &NodeFacts) -> bool {
    p.uids.contains(&n.uid)
        || (n.mode & 0o020 != 0 && p.all_groups().any(|g| g == n.gid))
        || n.mode & 0o002 != 0
}

/// The allowed-signers decision (R3-1 and R4-1 of #326), with no I/O:
///
/// - no user id of the process (real, effective, saved, filesystem) is 0,
///   since a process with any of them at 0 can become root again;
/// - every capability set (inheritable, permitted, effective, ambient) is
///   empty: `CAP_DAC_OVERRIDE` or `CAP_FOWNER` alone defeat mode bits, and
///   refusing any capability is simplest and safe;
/// - `file` is a regular file, not a link;
/// - neither it nor any directory in `ancestors` (its parent up to `/`)
///   carries an access ACL;
/// - neither it nor any of those directories is changeable by the process.
///   A world-writable directory is refused even with the sticky bit.
pub(crate) fn signers_protected(
    p: &ProcessFacts,
    file: &NodeFacts,
    ancestors: &[NodeFacts],
) -> Result<(), SetupError> {
    if p.uids.contains(&0) {
        return Err(SetupError::BenchIsRoot);
    }
    if p.cap_inheritable | p.cap_permitted | p.cap_effective | p.cap_ambient != 0 {
        return Err(SetupError::BenchHasCapabilities);
    }
    match file.kind {
        NodeKind::File => {}
        NodeKind::Link => return Err(SetupError::AllowedSignersLink),
        NodeKind::Dir | NodeKind::Other => return Err(SetupError::AllowedSignersUnreadable),
    }
    if ancestors.is_empty() || ancestors.iter().any(|a| a.kind != NodeKind::Dir) {
        return Err(SetupError::AllowedSignersUnreadable);
    }
    let chain = || std::iter::once(file).chain(ancestors);
    if chain().any(|n| n.acl) {
        return Err(SetupError::AllowedSignersAcl);
    }
    if chain().any(|n| changeable(p, n)) {
        return Err(SetupError::AllowedSignersWritable);
    }
    Ok(())
}

/// The I/O side of [`signers_protected`]: resolves the directory part of
/// `path` (links in it followed), `lstat`s the file and every directory up
/// to `/` and reads their ACL attribute, and decides for the process `p`.
/// Returns the resolved path, which is the one `ssh-keygen` is given, so a
/// link above it cannot be moved later.
pub(crate) fn protected_signers_path(path: &Path, p: &ProcessFacts) -> Result<PathBuf, SetupError> {
    if !path.is_absolute() {
        return Err(SetupError::AllowedSignersUnreadable);
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(SetupError::AllowedSignersUnreadable);
    };
    let file = fs::canonicalize(parent)
        .map_err(|_| SetupError::AllowedSignersUnreadable)?
        .join(name);
    let facts = NodeFacts::of(&file)?;
    let ancestors = file
        .ancestors()
        .skip(1)
        .map(NodeFacts::of)
        .collect::<Result<Vec<_>, _>>()?;
    signers_protected(p, &facts, &ancestors)?;
    Ok(file)
}

/// Whether [`SshKeygenVerifier`]'s setup checks that the bench cannot
/// change the allowed-signers file, and for which process.
enum Protection {
    Required(ProcessFacts),
    /// Tests only: their files are owned by the test user.
    #[cfg(test)]
    SkippedForTests,
}

impl SshKeygenVerifier {
    /// Sets up a verifier.
    ///
    /// - `program`: the absolute path of `ssh-keygen` (normally
    ///   `/usr/bin/ssh-keygen`).
    /// - `allowed_signers`: OpenSSH's allowed-signers file, an absolute
    ///   path. Every line must limit its key to
    ///   `namespaces="sawbones-serial-send"`. The bench process must not be
    ///   able to change it: no user id of the process (real, effective,
    ///   saved, filesystem) is 0, it holds no capability, the file is a
    ///   regular file (not a link), and neither it nor any directory up to
    ///   `/` carries an access ACL, is owned by one of the process's user
    ///   ids, or is writable by a group the process is in or by everyone.
    ///   Bring-up makes it root-owned, mode 0644, in a root-owned
    ///   directory.
    /// - `principal`: the one principal accepted.
    /// - `work_dir`: a private directory where the signature is written for
    ///   `ssh-keygen` to read, and removed after.
    pub fn new(
        program: impl Into<PathBuf>,
        allowed_signers: impl Into<PathBuf>,
        principal: Ident,
        work_dir: impl Into<PathBuf>,
    ) -> Result<Self, SetupError> {
        Self::build(
            program.into(),
            allowed_signers.into(),
            principal,
            work_dir.into(),
            Protection::Required(ProcessFacts::current()?),
        )
    }

    /// [`SshKeygenVerifier::new`] without the one check that the bench
    /// cannot change the allowed-signers file: tests cannot make
    /// root-owned files. Every other check still runs. Test builds only.
    #[cfg(test)]
    pub(crate) fn new_unprotected_for_tests(
        program: impl Into<PathBuf>,
        allowed_signers: impl Into<PathBuf>,
        principal: Ident,
        work_dir: impl Into<PathBuf>,
    ) -> Result<Self, SetupError> {
        Self::build(
            program.into(),
            allowed_signers.into(),
            principal,
            work_dir.into(),
            Protection::SkippedForTests,
        )
    }

    fn build(
        program: PathBuf,
        allowed_signers: PathBuf,
        principal: Ident,
        work_dir: PathBuf,
        protection: Protection,
    ) -> Result<Self, SetupError> {
        if !program.is_absolute() || !program.is_file() {
            return Err(SetupError::BadProgram);
        }
        let allowed_signers = match protection {
            Protection::Required(process) => protected_signers_path(&allowed_signers, &process)?,
            #[cfg(test)]
            Protection::SkippedForTests => allowed_signers,
        };
        // Never through a link; the checks below are on the file opened.
        let mut file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(&allowed_signers)
            .map_err(|e| {
                if e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) {
                    SetupError::AllowedSignersLink
                } else {
                    SetupError::AllowedSignersUnreadable
                }
            })?;
        let meta = file
            .metadata()
            .map_err(|_| SetupError::AllowedSignersUnreadable)?;
        if !meta.is_file() {
            return Err(SetupError::AllowedSignersUnreadable);
        }
        if meta.permissions().mode() & 0o022 != 0 {
            return Err(SetupError::AllowedSignersWritable);
        }
        if meta.len() > MAX_ALLOWED_SIGNERS_BYTES as u64 {
            return Err(SetupError::AllowedSignersMalformed);
        }
        let mut bytes = Vec::new();
        (&mut file)
            .take(MAX_ALLOWED_SIGNERS_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| SetupError::AllowedSignersUnreadable)?;
        if bytes.len() > MAX_ALLOWED_SIGNERS_BYTES {
            return Err(SetupError::AllowedSignersMalformed);
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| SetupError::AllowedSignersMalformed)?;
        let fingerprints = allowed_fingerprints(text, &principal)?;
        let wmeta = fs::metadata(&work_dir).map_err(|_| SetupError::BadWorkDir)?;
        if !wmeta.is_dir() || wmeta.permissions().mode() & 0o022 != 0 {
            return Err(SetupError::BadWorkDir);
        }
        Ok(Self {
            program,
            allowed_signers,
            principal,
            fingerprints,
            work_dir,
            deadline: DEFAULT_VERIFY_DEADLINE,
        })
    }

    /// The same verifier with another deadline.
    pub fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    /// The fingerprints the allowed-signers file lists for the principal.
    pub fn fingerprints(&self) -> &BTreeSet<String> {
        &self.fingerprints
    }

    /// Writes the signature to a fresh private file; removed on drop.
    fn signature_file(&self, armored: &str) -> Result<SigFile, VerifyError> {
        for _ in 0..16 {
            let n = NEXT_SIG_FILE.fetch_add(1, Ordering::SeqCst);
            let path = self
                .work_dir
                .join(format!("approval-{}-{n}.sig", std::process::id()));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(mut f) => {
                    let file = SigFile(path);
                    f.write_all(armored.as_bytes())
                        .and_then(|()| f.sync_data())
                        .map_err(|_| VerifyError::Unavailable)?;
                    return Ok(file);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(_) => return Err(VerifyError::Unavailable),
            }
        }
        Err(VerifyError::Unavailable)
    }
}

struct SigFile(PathBuf);

impl Drop for SigFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl Verifier for SshKeygenVerifier {
    fn verify(
        &self,
        namespace: &str,
        message: &[u8],
        armored: &str,
    ) -> Result<Verified, VerifyError> {
        let info = sshsig::inspect(armored).map_err(|_| VerifyError::Malformed)?;
        if info.namespace != namespace || namespace != crate::NAMESPACE {
            return Err(VerifyError::NotVerified);
        }
        if !self.fingerprints.contains(&info.fingerprint) {
            return Err(VerifyError::UnknownSigner);
        }
        let type_name = short_type_name(&info.key_type).ok_or(VerifyError::Malformed)?;
        let sig = self.signature_file(armored)?;
        let args: Vec<OsString> = vec![
            "-Y".into(),
            "verify".into(),
            "-f".into(),
            self.allowed_signers.clone().into(),
            "-I".into(),
            self.principal.as_str().into(),
            "-n".into(),
            namespace.into(),
            "-s".into(),
            sig.0.clone().into(),
        ];
        let out = run_fixed(&self.program, &args, message, self.deadline).map_err(|e| match e {
            RunError::Timeout => VerifyError::Timeout,
            RunError::OutputTooLarge => VerifyError::OutputTooLarge,
            RunError::Spawn | RunError::NotAbsolute => VerifyError::Unavailable,
        })?;
        drop(sig);
        if out.status != Some(0) {
            return Err(VerifyError::NotVerified);
        }
        let want = format!(
            "Good \"{namespace}\" signature for {} with {type_name} key {}\n",
            self.principal, info.fingerprint
        );
        if out.stdout == want.as_bytes() {
            return Ok(Verified {
                principal: self.principal.clone(),
                fingerprint: info.fingerprint,
            });
        }
        // A success line for some other key is worse than garbage: say so.
        let prefix = format!(
            "Good \"{namespace}\" signature for {} with ",
            self.principal
        );
        let one_line =
            out.stdout.ends_with(b"\n") && out.stdout.iter().filter(|&&b| b == b'\n').count() == 1;
        if one_line && out.stdout.starts_with(prefix.as_bytes()) {
            return Err(VerifyError::FingerprintMismatch);
        }
        Err(VerifyError::UnexpectedOutput)
    }
}

/// Why [`run_fixed`] failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunError {
    NotAbsolute,
    Spawn,
    Timeout,
    OutputTooLarge,
}

/// What a finished program produced.
#[derive(Debug)]
pub(crate) struct RunOutput {
    pub(crate) status: Option<i32>,
    pub(crate) stdout: Vec<u8>,
    #[allow(dead_code)]
    pub(crate) stderr: Vec<u8>,
}

fn read_capped(mut from: impl Read) -> Result<Vec<u8>, ()> {
    let mut out = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) => return Ok(out),
            Ok(n) => {
                if out.len() + n > MAX_TOOL_OUTPUT_BYTES {
                    return Err(());
                }
                out.extend_from_slice(&buf[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Ok(out),
        }
    }
}

/// Runs `program` with exactly `args`: no shell, an empty environment,
/// working directory `/`, `input` on standard input, each output stream
/// capped at [`MAX_TOOL_OUTPUT_BYTES`], killed at `deadline`.
pub(crate) fn run_fixed(
    program: &Path,
    args: &[OsString],
    input: &[u8],
    deadline: Duration,
) -> Result<RunOutput, RunError> {
    if !program.is_absolute() {
        return Err(RunError::NotAbsolute);
    }
    let started = Instant::now();
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| RunError::Spawn)?;
    let (tx, rx) = mpsc::channel::<(bool, Result<Vec<u8>, ()>)>();
    if let Some(out) = child.stdout.take() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send((true, read_capped(out)));
        });
    }
    if let Some(err) = child.stderr.take() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send((false, read_capped(err)));
        });
    }
    drop(tx);
    if let Some(mut stdin) = child.stdin.take() {
        let input = input.to_vec();
        std::thread::spawn(move || {
            // A program that exits without reading gives a broken pipe;
            // that is its business, judged by its exit status.
            let _ = stdin.write_all(&input);
        });
    }
    let kill = |child: &mut std::process::Child| {
        let _ = child.kill();
        let _ = child.wait();
    };
    let mut stdout = None;
    let mut stderr = None;
    while stdout.is_none() || stderr.is_none() {
        let left = deadline.saturating_sub(started.elapsed());
        match rx.recv_timeout(left) {
            Ok((is_out, Ok(bytes))) => {
                if is_out {
                    stdout = Some(bytes);
                } else {
                    stderr = Some(bytes);
                }
            }
            Ok((_, Err(()))) => {
                kill(&mut child);
                return Err(RunError::OutputTooLarge);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                kill(&mut child);
                return Err(RunError::Timeout);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    // Both streams closed. Wait for the exit, still within the deadline.
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return Ok(RunOutput {
                    status: status.code(),
                    stdout: stdout.unwrap_or_default(),
                    stderr: stderr.unwrap_or_default(),
                })
            }
            Ok(None) if started.elapsed() < deadline => {
                std::thread::sleep(Duration::from_millis(2));
            }
            _ => {
                kill(&mut child);
                return Err(RunError::Timeout);
            }
        }
    }
}

/// A verifier that follows a script, for this crate's tests only.
#[cfg(test)]
pub(crate) mod scripted {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use super::*;

    /// Each call pops the next answer and records what it was asked.
    #[derive(Debug, Default)]
    pub(crate) struct ScriptedVerifier {
        pub(crate) answers: RefCell<VecDeque<Result<Verified, VerifyError>>>,
        pub(crate) calls: RefCell<Vec<(String, Vec<u8>, String)>>,
        /// When set, stands in for the cryptography: any other message is
        /// refused, as a real signature over this message would be.
        pub(crate) signed_message: Option<Vec<u8>>,
    }

    impl ScriptedVerifier {
        pub(crate) fn new(
            answers: impl IntoIterator<Item = Result<Verified, VerifyError>>,
        ) -> Self {
            Self {
                answers: RefCell::new(answers.into_iter().collect()),
                calls: RefCell::new(Vec::new()),
                signed_message: None,
            }
        }
    }

    impl sealed::Sealed for ScriptedVerifier {}

    impl Verifier for ScriptedVerifier {
        fn verify(
            &self,
            namespace: &str,
            message: &[u8],
            armored: &str,
        ) -> Result<Verified, VerifyError> {
            self.calls.borrow_mut().push((
                namespace.to_owned(),
                message.to_vec(),
                armored.to_owned(),
            ));
            if self.signed_message.as_deref().is_some_and(|m| m != message) {
                return Err(VerifyError::NotVerified);
            }
            // An empty script says no.
            self.answers
                .borrow_mut()
                .pop_front()
                .unwrap_or(Err(VerifyError::NotVerified))
        }
    }
}

#[cfg(test)]
mod protection_tests {
    use super::*;

    const ME: u32 = 1000;
    const MY_GROUP: u32 = 1000;
    const BENCH_GROUP: u32 = 2000;
    const OTHER_GROUP: u32 = 3000;

    /// A plain unprivileged process: every id `uid`/`gid`, no capability.
    fn plain(uid: u32, gid: u32, groups: &[u32]) -> ProcessFacts {
        ProcessFacts {
            uids: [uid; 4],
            gids: [gid; 4],
            groups: groups.to_vec(),
            cap_inheritable: 0,
            cap_permitted: 0,
            cap_effective: 0,
            cap_ambient: 0,
        }
    }

    fn me() -> ProcessFacts {
        plain(ME, MY_GROUP, &[BENCH_GROUP])
    }

    fn node(uid: u32, gid: u32, mode: u32, kind: NodeKind) -> NodeFacts {
        NodeFacts {
            uid,
            gid,
            mode,
            kind,
            acl: false,
        }
    }

    fn root_file() -> NodeFacts {
        node(0, 0, 0o644, NodeKind::File)
    }

    fn root_dir() -> NodeFacts {
        node(0, 0, 0o755, NodeKind::Dir)
    }

    /// What, the process, the file, its directories, the answer.
    type Case = (
        &'static str,
        ProcessFacts,
        NodeFacts,
        Vec<NodeFacts>,
        Result<(), SetupError>,
    );

    /// R3-1: the allowed-signers file decides whose signature counts, so
    /// the bench process must not be able to change it, or any directory
    /// above it, and must not be root.
    #[test]
    fn regression_326_allowed_signers_must_not_be_writable_by_the_bench() {
        let dirs = [root_dir(), root_dir()];
        let with_acl = |mut n: NodeFacts| {
            n.acl = true;
            n
        };
        use SetupError::*;
        let cases: Vec<Case> = vec![
            (
                "root-owned 0644 under root-owned dirs",
                me(),
                root_file(),
                dirs.to_vec(),
                Ok(()),
            ),
            (
                "root-owned 0640, group we read",
                me(),
                node(0, BENCH_GROUP, 0o640, NodeKind::File),
                dirs.to_vec(),
                Ok(()),
            ),
            (
                "group-writable by a group we are not in",
                me(),
                node(0, OTHER_GROUP, 0o664, NodeKind::File),
                dirs.to_vec(),
                Ok(()),
            ),
            (
                "parent group-writable by another group",
                me(),
                root_file(),
                vec![node(0, OTHER_GROUP, 0o775, NodeKind::Dir), root_dir()],
                Ok(()),
            ),
            (
                "we are root",
                plain(0, 0, &[]),
                root_file(),
                dirs.to_vec(),
                Err(BenchIsRoot),
            ),
            (
                "owned by us, 0644",
                me(),
                node(ME, MY_GROUP, 0o644, NodeKind::File),
                dirs.to_vec(),
                Err(AllowedSignersWritable),
            ),
            (
                "owned by us, read-only 0444",
                me(),
                node(ME, MY_GROUP, 0o444, NodeKind::File),
                dirs.to_vec(),
                Err(AllowedSignersWritable),
            ),
            (
                "group-writable, we are in the group",
                me(),
                node(0, BENCH_GROUP, 0o664, NodeKind::File),
                dirs.to_vec(),
                Err(AllowedSignersWritable),
            ),
            (
                "world-writable",
                me(),
                node(0, 0, 0o646, NodeKind::File),
                dirs.to_vec(),
                Err(AllowedSignersWritable),
            ),
            (
                "parent owned by us",
                me(),
                root_file(),
                vec![node(ME, MY_GROUP, 0o755, NodeKind::Dir), root_dir()],
                Err(AllowedSignersWritable),
            ),
            (
                "parent group-writable, we are in it",
                me(),
                root_file(),
                vec![node(0, BENCH_GROUP, 0o775, NodeKind::Dir), root_dir()],
                Err(AllowedSignersWritable),
            ),
            (
                "parent world-writable and sticky",
                me(),
                root_file(),
                vec![node(0, 0, 0o1777, NodeKind::Dir), root_dir()],
                Err(AllowedSignersWritable),
            ),
            (
                "grandparent writable",
                me(),
                root_file(),
                vec![root_dir(), node(0, 0, 0o757, NodeKind::Dir)],
                Err(AllowedSignersWritable),
            ),
            (
                "/ owned by us",
                me(),
                root_file(),
                vec![root_dir(), node(ME, 0, 0o755, NodeKind::Dir)],
                Err(AllowedSignersWritable),
            ),
            (
                "a link",
                me(),
                node(0, 0, 0o777, NodeKind::Link),
                dirs.to_vec(),
                Err(AllowedSignersLink),
            ),
            (
                "a directory",
                me(),
                node(0, 0, 0o755, NodeKind::Dir),
                dirs.to_vec(),
                Err(AllowedSignersUnreadable),
            ),
            (
                "a device",
                me(),
                node(0, 0, 0o644, NodeKind::Other),
                dirs.to_vec(),
                Err(AllowedSignersUnreadable),
            ),
            (
                "no directories",
                me(),
                root_file(),
                vec![],
                Err(AllowedSignersUnreadable),
            ),
            (
                "an ancestor that is not a directory",
                me(),
                root_file(),
                vec![node(0, 0, 0o755, NodeKind::Link)],
                Err(AllowedSignersUnreadable),
            ),
            // R4-2: an ACL anywhere in the chain.
            (
                "file with an ACL",
                me(),
                with_acl(root_file()),
                dirs.to_vec(),
                Err(AllowedSignersAcl),
            ),
            (
                "parent with an ACL",
                me(),
                root_file(),
                vec![with_acl(root_dir()), root_dir()],
                Err(AllowedSignersAcl),
            ),
            (
                "/ with an ACL",
                me(),
                root_file(),
                vec![root_dir(), with_acl(root_dir())],
                Err(AllowedSignersAcl),
            ),
        ];
        for (what, p, file, ancestors, want) in cases {
            assert_eq!(signers_protected(&p, &file, &ancestors), want, "{what}");
        }
        // Every single write bit, on the file and on each directory.
        for bit in [0o200, 0o020, 0o002] {
            let want = if bit == 0o200 {
                Ok(())
            } else {
                Err(AllowedSignersWritable)
            };
            let f = node(0, BENCH_GROUP, 0o444 | bit, NodeKind::File);
            assert_eq!(signers_protected(&me(), &f, &dirs), want, "file {bit:o}");
            let d = node(0, BENCH_GROUP, 0o555 | bit, NodeKind::Dir);
            assert_eq!(
                signers_protected(&me(), &root_file(), &[d, root_dir()]),
                want,
                "dir {bit:o}"
            );
        }
    }

    /// R4-1: a process that is root under any of its user ids, or holds
    /// any capability, is refused; its real, saved and filesystem ids and
    /// groups count like the effective ones.
    #[test]
    fn regression_326_bench_with_root_ids_or_capabilities_is_refused() {
        let dirs = [root_dir(), root_dir()];
        let ok = |p: &ProcessFacts| signers_protected(p, &root_file(), &dirs);
        assert_eq!(ok(&me()), Ok(()), "a plain unprivileged process passes");
        for i in 0..4 {
            let mut p = me();
            p.uids[i] = 0;
            assert_eq!(ok(&p), Err(SetupError::BenchIsRoot), "uid slot {i}");
        }
        for set in 0..4 {
            for bit in [0u32, 1, 5, 21, 40, 63] {
                let mut p = me();
                let cap = 1u64 << bit;
                match set {
                    0 => p.cap_inheritable = cap,
                    1 => p.cap_permitted = cap,
                    2 => p.cap_effective = cap,
                    _ => p.cap_ambient = cap,
                }
                assert_eq!(
                    ok(&p),
                    Err(SetupError::BenchHasCapabilities),
                    "set {set} bit {bit}"
                );
            }
        }
        // A file owned by our real or saved uid, or writable by our real,
        // saved or filesystem gid, counts as ours.
        for i in 0..4 {
            let mut p = me();
            p.uids[i] = 4242;
            let f = node(4242, 0, 0o644, NodeKind::File);
            assert_eq!(
                signers_protected(&p, &f, &dirs),
                Err(SetupError::AllowedSignersWritable),
                "uid slot {i}"
            );
            let mut p = me();
            p.gids[i] = 4343;
            let f = node(0, 4343, 0o664, NodeKind::File);
            assert_eq!(
                signers_protected(&p, &f, &dirs),
                Err(SetupError::AllowedSignersWritable),
                "gid slot {i}"
            );
        }
        // Unparsable status refuses.
        for bad in [
            "",
            "Uid:\t1000\t1000\t1000\n",
            &STATUS.replace("Uid:\t1000\t1000\t1000\t1000", "Uid:\t1000\t1000\t1000"),
            &STATUS.replace(
                "Uid:\t1000\t1000\t1000\t1000",
                "Uid:\t1000\t1000\t1000\t1000\t1000",
            ),
            &STATUS.replace("Uid:\t1000\t1000\t1000\t1000", "Uid:\t1000\t-1\t1000\t1000"),
            &STATUS.replace("Gid:\t1000", "Gid:\tx"),
            &STATUS.replace("Groups:\t2000 3000 ", "Groups:\t2000 3o00 "),
            &STATUS.replace("CapEff:\t0000000000000000", "CapEff:\t000000000000000"),
            &STATUS.replace("CapEff:\t0000000000000000", "CapEff:\t000000000000000g"),
            &STATUS.replace("CapAmb:\t0000000000000000\n", ""),
            &STATUS.replace(&format!("{INHERITABLE}:\t0000000000000000\n"), ""),
            &STATUS.replace("Groups:\t2000 3000 \n", ""),
            &format!("{STATUS}Uid:\t1000\t1000\t1000\t1000\n"),
            &STATUS.replace(
                "Uid:\t1000\t1000\t1000\t1000",
                "Uid:\t99999999999\t1000\t1000\t1000",
            ),
        ] {
            assert_eq!(ProcessFacts::parse(bad), None, "{bad:?}");
        }
    }

    /// Canned `/proc/self/status` text (the lines that matter, among
    /// others).
    const STATUS: &str = concat!("Name:\tsaw-bench\nUmask:\t0022\nState:\tS (sleeping)\nUid:\t1000\t1000\t1000\t1000\nGid:\t1000\t1000\t1000\t1000\nFDSize:\t64\nGroups:\t2000 3000 \nCapI", "nh:\t0000000000000000\nCapPrm:\t0000000000000000\nCapEff:\t0000000000000000\nCapBnd:\t000001ffffffffff\nCapAmb:\t0000000000000000\nNoNewPrivs:\t0\n");

    /// R4-1: the status parser reads the ids, groups and capability sets.
    #[test]
    fn regression_326_process_status_is_parsed_strictly() {
        let p = ProcessFacts::parse(STATUS).unwrap();
        assert_eq!(p, plain(1000, 1000, &[2000, 3000]));
        let root = STATUS
            .replace("Uid:\t1000\t1000\t1000\t1000", "Uid:\t0\t65534\t0\t65534")
            .replace("Gid:\t1000\t1000\t1000\t1000", "Gid:\t0\t65534\t1\t65534")
            .replace("Groups:\t2000 3000 ", "Groups:\t")
            .replace("CapAmb:\t0000000000000000", "CapAmb:\t0000000000000002")
            .replace("CapPrm:\t0000000000000000", "CapPrm:\t000001fffeffffff");
        let p = ProcessFacts::parse(&root).unwrap();
        assert_eq!(p.uids, [0, 65534, 0, 65534]);
        assert_eq!(p.gids, [0, 65534, 1, 65534]);
        assert!(p.groups.is_empty());
        assert_eq!(p.cap_ambient, 2);
        assert_eq!(p.cap_permitted, 0x1fffeffffff);
        // The running process parses too.
        assert!(ProcessFacts::current().is_ok());
    }

    /// R3-1, R4-2, R4-5: the I/O side feeds real metadata to the decision.
    #[test]
    fn regression_326_allowed_signers_wrapper_reads_real_metadata() {
        let tmp = crate::tests_common::TempDir::new("signers-io");
        let ours = tmp.0.join("allowed_signers");
        fs::write(&ours, b"x").unwrap();
        fs::set_permissions(&ours, fs::Permissions::from_mode(0o644)).unwrap();
        let owner = fs::metadata(&ours).unwrap().uid();
        // A file we own: refused (as root, for being root).
        let want = if owner == 0 {
            SetupError::BenchIsRoot
        } else {
            SetupError::AllowedSignersWritable
        };
        assert_eq!(
            protected_signers_path(&ours, &plain(owner, 4343, &[])).unwrap_err(),
            want
        );
        // Through the public constructor, with the process's real facts.
        let real = ProcessFacts::current().unwrap();
        let want = if real.uids.contains(&0) {
            SetupError::BenchIsRoot
        } else if real.cap_inheritable | real.cap_permitted | real.cap_effective | real.cap_ambient
            != 0
        {
            SetupError::BenchHasCapabilities
        } else {
            SetupError::AllowedSignersWritable
        };
        assert_eq!(
            SshKeygenVerifier::new("/bin/sh", &ours, Ident::new("owner").unwrap(), &tmp.0)
                .unwrap_err(),
            want
        );
        let stranger = plain(4242, 4242, &[]);
        // A link, seen as a link (checked before the directories).
        let link = tmp.0.join("link");
        std::os::unix::fs::symlink(&ours, &link).unwrap();
        assert_eq!(
            protected_signers_path(&link, &stranger).unwrap_err(),
            SetupError::AllowedSignersLink
        );
        // R4-2: an access ACL on the file is seen (checked before the
        // world-writable temporary directory above it).
        let acl_file = tmp.0.join("with-acl");
        fs::write(&acl_file, b"x").unwrap();
        // user::rw- user:65534:rwx group::r-- mask::rwx other::r--
        let mut blob = 2u32.to_le_bytes().to_vec();
        for (tag, perm, id) in [
            (1u16, 6u16, u32::MAX),
            (2, 7, 65534),
            (4, 4, u32::MAX),
            (0x10, 7, u32::MAX),
            (0x20, 4, u32::MAX),
        ] {
            blob.extend_from_slice(&tag.to_le_bytes());
            blob.extend_from_slice(&perm.to_le_bytes());
            blob.extend_from_slice(&id.to_le_bytes());
        }
        match rustix::fs::lsetxattr(
            &acl_file,
            "system.posix_acl_access",
            &blob,
            rustix::fs::XattrFlags::empty(),
        ) {
            Ok(()) => assert_eq!(
                protected_signers_path(&acl_file, &stranger).unwrap_err(),
                SetupError::AllowedSignersAcl
            ),
            Err(e) => {
                assert!(
                    std::env::var_os("CI").is_none(),
                    "could not set an ACL under CI: {e}"
                );
                eprintln!("note: this filesystem refuses ACLs ({e}); ACL case not run");
            }
        }
        assert!(!has_access_acl(&ours).unwrap());
        // A relative path or a missing file is unreadable.
        assert_eq!(
            protected_signers_path(Path::new("allowed_signers"), &stranger).unwrap_err(),
            SetupError::AllowedSignersUnreadable
        );
        assert_eq!(
            protected_signers_path(&tmp.0.join("none"), &stranger).unwrap_err(),
            SetupError::AllowedSignersUnreadable
        );
    }

    /// R4-5: the protected success path, end to end without root: a
    /// root-owned system file under root-owned directories passes for an
    /// unprivileged process, through the wrapper and through the
    /// verifier's setup (which then refuses the file's content, not its
    /// protection).
    #[test]
    fn regression_326_a_root_owned_signers_file_passes_for_an_unprivileged_bench() {
        let candidate = ["/etc/passwd", "/etc/hostname", "/usr/bin/env"]
            .into_iter()
            .map(Path::new)
            .find(|p| {
                let stranger = plain(4242, 4242, &[]);
                protected_signers_path(p, &stranger).is_ok()
            });
        let Some(system) = candidate else {
            assert!(
                std::env::var_os("CI").is_none(),
                "no root-owned, unwritable system file found to test with"
            );
            eprintln!("note: no root-owned, unwritable system file found; not run");
            return;
        };
        let stranger = plain(4242, 4242, &[]);
        assert_eq!(protected_signers_path(system, &stranger).unwrap(), system);
        let work = crate::tests_common::TempDir::new("signers-ok");
        let got = SshKeygenVerifier::build(
            "/bin/sh".into(),
            system.to_path_buf(),
            Ident::new("owner").unwrap(),
            work.0.clone(),
            Protection::Required(stranger),
        )
        .unwrap_err();
        // Past the protection check: the content is not an allowed-signers
        // file (or is too large to be one).
        assert_eq!(got, SetupError::AllowedSignersMalformed);
        // The same file for root, or for a process with a capability: refused.
        assert_eq!(
            protected_signers_path(system, &plain(0, 0, &[])).unwrap_err(),
            SetupError::BenchIsRoot
        );
        let mut capable = plain(4242, 4242, &[]);
        capable.cap_ambient = 1 << 1;
        assert_eq!(
            protected_signers_path(system, &capable).unwrap_err(),
            SetupError::BenchHasCapabilities
        );
    }
}
