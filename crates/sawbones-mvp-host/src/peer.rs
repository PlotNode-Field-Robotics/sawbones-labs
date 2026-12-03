//! Who is on the other end of a socket, and whether the path to it can be
//! trusted. Linux only.
//!
//! - [`peer_uid`] is the one source of a caller's identity: the user id the
//!   kernel recorded when the peer connected (`SO_PEERCRED`). A process
//!   cannot choose it; only root, or a program that is set-user-id to
//!   another user, can differ from the login that started it. That is the
//!   limit of what this identifies, and it is the right one for "each
//!   principal is its own Unix user" (design section 3).
//! - [`check_dir_chain`] is the check the daemon makes on the directories
//!   above its socket and its state, in the way the serial sender checks the
//!   files it trusts: no link anywhere in the path, every directory owned by
//!   root or by the daemon's own user, none writable by group or others
//!   (a sticky world-writable directory such as `/tmp` is refused too), and
//!   none carrying an access control list. A directory that anyone else can
//!   write into is one where they can swap the socket for their own.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

/// This process's real user id.
#[must_use]
pub fn current_uid() -> u32 {
    #[cfg(target_os = "linux")]
    {
        rustix::process::getuid().as_raw()
    }
    #[cfg(not(target_os = "linux"))]
    {
        u32::MAX
    }
}

/// The user id of the process on the other end of `stream`, as the kernel
/// recorded it at connect time.
///
/// # Errors
///
/// An I/O error from the kernel, or `Unsupported` off Linux.
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    #[cfg(target_os = "linux")]
    {
        let cred = rustix::net::sockopt::socket_peercred(stream).map_err(io::Error::from)?;
        Ok(cred.uid.as_raw())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = stream;
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

/// Why a path was refused. Host-written, no path text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PathProblem {
    /// Not absolute, or has a `..` or `.` component.
    #[error("the path is not an absolute path in plain form")]
    NotPlain,
    /// A component could not be looked at.
    #[error("a directory in the path could not be looked at")]
    Unreadable,
    /// A component is a symbolic link.
    #[error("a directory in the path is a symbolic link")]
    Link,
    /// A component that should be a directory is not one.
    #[error("a component of the path is not a directory")]
    NotDirectory,
    /// A directory is owned by someone other than root or the daemon's user.
    #[error("a directory in the path is owned by a user other than root or the daemon's")]
    Owner,
    /// A directory is writable by group or others.
    #[error("a directory in the path is writable by its group or by others")]
    Writable,
    /// A directory carries an access control list.
    #[error("a directory in the path carries an access control list")]
    Acl,
}

/// What [`check_dir_chain`] needs to know about one directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirFacts {
    /// Owner.
    pub uid: u32,
    /// Permission bits.
    pub mode: u32,
    /// Whether it is a directory (not following a link).
    pub is_dir: bool,
    /// Whether it is a symbolic link.
    pub is_link: bool,
    /// Whether it has an access ACL.
    pub acl: bool,
}

/// The decision, with no I/O, for a directory chain from the innermost
/// directory outwards.
///
/// # Errors
///
/// The first [`PathProblem`] found, innermost first.
pub fn decide_chain(my_uid: u32, chain: &[DirFacts]) -> Result<(), PathProblem> {
    if chain.is_empty() {
        return Err(PathProblem::Unreadable);
    }
    for d in chain {
        if d.is_link {
            return Err(PathProblem::Link);
        }
        if !d.is_dir {
            return Err(PathProblem::NotDirectory);
        }
        if d.uid != 0 && d.uid != my_uid {
            return Err(PathProblem::Owner);
        }
        if d.mode & 0o022 != 0 {
            return Err(PathProblem::Writable);
        }
        if d.acl {
            return Err(PathProblem::Acl);
        }
    }
    Ok(())
}

fn facts(path: &Path) -> Result<DirFacts, PathProblem> {
    let m = fs::symlink_metadata(path).map_err(|_| PathProblem::Unreadable)?;
    let t = m.file_type();
    Ok(DirFacts {
        uid: m.uid(),
        mode: m.mode() & 0o7777,
        is_dir: t.is_dir(),
        is_link: t.is_symlink(),
        acl: has_access_acl(path)?,
    })
}

#[cfg(target_os = "linux")]
fn has_access_acl(path: &Path) -> Result<bool, PathProblem> {
    use rustix::io::Errno;
    match rustix::fs::lgetxattr_query(path, "system.posix_acl_access") {
        Ok(_) => Ok(true),
        Err(Errno::NODATA | Errno::NOTSUP) => Ok(false),
        Err(_) => Err(PathProblem::Unreadable),
    }
}

#[cfg(not(target_os = "linux"))]
fn has_access_acl(_path: &Path) -> Result<bool, PathProblem> {
    Ok(false)
}

/// Checks `dir` and every directory above it. `dir` must be given in its
/// real form: no `.` or `..`, and no component a link (it is not resolved
/// for the caller, because a path that resolves differently from how it is
/// written is exactly the surprise to refuse).
///
/// # Errors
///
/// The first [`PathProblem`] found.
pub fn check_dir_chain(dir: &Path, my_uid: u32) -> Result<(), PathProblem> {
    if !dir.is_absolute()
        || dir.components().any(|c| {
            matches!(
                c,
                std::path::Component::CurDir | std::path::Component::ParentDir
            )
        })
    {
        return Err(PathProblem::NotPlain);
    }
    let chain: Vec<PathBuf> = dir.ancestors().map(Path::to_path_buf).collect();
    let mut all = Vec::with_capacity(chain.len());
    for p in &chain {
        all.push(facts(p)?);
    }
    decide_chain(my_uid, &all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(uid: u32, mode: u32) -> DirFacts {
        DirFacts {
            uid,
            mode,
            is_dir: true,
            is_link: false,
            acl: false,
        }
    }

    #[test]
    fn a_chain_of_root_and_own_directories_passes() {
        assert_eq!(
            decide_chain(900, &[d(900, 0o711), d(0, 0o755), d(0, 0o755)]),
            Ok(())
        );
        assert_eq!(decide_chain(900, &[d(900, 0o700)]), Ok(()));
    }

    #[test]
    fn each_refusal_is_its_own_problem() {
        let mut link = d(0, 0o755);
        link.is_link = true;
        link.is_dir = false;
        let mut file = d(0, 0o755);
        file.is_dir = false;
        let mut acl = d(0, 0o755);
        acl.acl = true;
        for (chain, want) in [
            (vec![link], PathProblem::Link),
            (vec![file], PathProblem::NotDirectory),
            (vec![d(1234, 0o755)], PathProblem::Owner),
            (vec![d(0, 0o775)], PathProblem::Writable),
            (vec![d(0, 0o757)], PathProblem::Writable),
            // Sticky and world-writable, like /tmp: refused.
            (vec![d(0, 0o1777)], PathProblem::Writable),
            (vec![acl], PathProblem::Acl),
            (vec![], PathProblem::Unreadable),
            // A bad directory far up the chain counts.
            (
                vec![d(900, 0o700), d(0, 0o755), d(5, 0o755)],
                PathProblem::Owner,
            ),
        ] {
            assert_eq!(decide_chain(900, &chain), Err(want));
        }
    }

    #[test]
    fn the_real_checker_refuses_tmp_relative_and_dotdot_and_a_link() {
        let me = current_uid();
        assert_eq!(
            check_dir_chain(Path::new("/tmp"), me),
            Err(PathProblem::Writable)
        );
        assert_eq!(
            check_dir_chain(Path::new("relative"), me),
            Err(PathProblem::NotPlain)
        );
        assert_eq!(
            check_dir_chain(Path::new("/usr/../etc"), me),
            Err(PathProblem::NotPlain)
        );
        assert_eq!(
            check_dir_chain(Path::new("/nonexistent-dir-x"), me),
            Err(PathProblem::Unreadable)
        );
        let base = std::env::temp_dir().join(format!("peer-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let link = base.join("l");
        std::os::unix::fs::symlink("/usr", &link).unwrap();
        // /tmp is refused first when it is the base; the link itself is a
        // link whatever the base is, so look at it directly.
        let f = facts(&link).unwrap();
        assert!(f.is_link);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn this_process_is_its_own_peer() {
        let (a, b) = UnixStream::pair().unwrap();
        assert_eq!(peer_uid(&a).unwrap(), current_uid());
        assert_eq!(peer_uid(&b).unwrap(), current_uid());
    }
}
