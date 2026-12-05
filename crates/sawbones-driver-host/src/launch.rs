//! What the launcher does as root when the spawner asks it to switch users
//! (#534, step 2a): wait for its cgroup, then drop to the driver user and
//! check that the drop happened. Pure parsers are here so they can be tested
//! without root.

/// The ids of a process, as `/proc/<pid>/status` lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Creds {
    /// Real, effective, saved and filesystem user ids.
    pub uids: [u32; 4],
    /// Real, effective, saved and filesystem group ids.
    pub gids: [u32; 4],
    /// Supplementary groups.
    pub groups: Vec<u32>,
    /// Effective capability set, as the hex text the kernel prints.
    pub cap_eff: String,
    /// Permitted capability set.
    pub cap_prm: String,
}

fn four(text: &str) -> Option<[u32; 4]> {
    let v: Vec<u32> = text
        .split_whitespace()
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    v.try_into().ok()
}

/// Reads the ids and capability sets out of `/proc/<pid>/status` text.
pub fn parse_creds(status: &str) -> Option<Creds> {
    let field = |name: &str| status.lines().find_map(|l| l.strip_prefix(name));
    Some(Creds {
        uids: four(field("Uid:")?)?,
        gids: four(field("Gid:")?)?,
        groups: field("Groups:")?
            .split_whitespace()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()?,
        cap_eff: field("CapEff:")?.trim().to_owned(),
        cap_prm: field("CapPrm:")?.trim().to_owned(),
    })
}

/// Whether `creds` is exactly the driver user: every id equal to `uid` and
/// `gid`, no supplementary groups, no capabilities.
pub fn is_driver_user(creds: &Creds, uid: u32, gid: u32) -> bool {
    let zero = |s: &str| !s.is_empty() && s.bytes().all(|b| b == b'0');
    creds.uids.iter().all(|u| *u == uid)
        && creds.gids.iter().all(|g| *g == gid)
        && creds.groups.is_empty()
        && zero(&creds.cap_eff)
        && zero(&creds.cap_prm)
}

/// Whether a `/proc/self/cgroup` text (cgroup v2: `0::/path`) says the
/// process is in the group whose last path component is `leaf`.
pub fn in_cgroup(text: &str, leaf: &str) -> bool {
    text.lines()
        .find_map(|l| l.strip_prefix("0::"))
        .is_some_and(|path| path.trim_end().rsplit('/').next() == Some(leaf))
}

/// Waits (up to two seconds) until this process is in the cgroup `leaf`.
#[cfg(target_os = "linux")]
pub fn wait_for_cgroup(leaf: &str) -> bool {
    for _ in 0..200 {
        if std::fs::read_to_string("/proc/self/cgroup").is_ok_and(|t| in_cgroup(&t, leaf)) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    false
}

/// Drops to `uid` and `gid` with no supplementary groups, then reads
/// `/proc/self/status` to confirm. The launcher is single threaded, so the
/// per-thread calls cover the whole process.
///
/// # Errors
///
/// A failed call, or a status that is not exactly the driver user.
#[cfg(target_os = "linux")]
pub fn drop_to(uid: u32, gid: u32) -> Result<(), String> {
    use rustix::thread::{set_thread_groups, set_thread_res_gid, set_thread_res_uid};
    let (u, g) = (
        rustix::process::Uid::from_raw(uid),
        rustix::process::Gid::from_raw(gid),
    );
    // Groups first, then the group, then the user: after the user changes,
    // the process may no longer change the others.
    set_thread_groups(&[]).map_err(|e| format!("setgroups: {e}"))?;
    set_thread_res_gid(g, g, g).map_err(|e| format!("setgid: {e}"))?;
    set_thread_res_uid(u, u, u).map_err(|e| format!("setuid: {e}"))?;
    let status = std::fs::read_to_string("/proc/self/status").map_err(|e| e.to_string())?;
    match parse_creds(&status) {
        Some(c) if is_driver_user(&c, uid, gid) => Ok(()),
        _ => Err("the process is not exactly the driver user after the drop".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUS: &str = "Name:\tx\nUid:\t990\t990\t990\t990\nGid:\t989\t989\t989\t989\nGroups:\t\nCapPrm:\t0000000000000000\nCapEff:\t0000000000000000\n";

    #[test]
    fn the_driver_user_is_recognised_and_nothing_less() {
        let c = parse_creds(STATUS).unwrap();
        assert!(is_driver_user(&c, 990, 989));
        assert!(!is_driver_user(&c, 991, 989));
        assert!(!is_driver_user(&c, 990, 988));
        for (from, to) in [
            ("Uid:\t990\t990\t990\t990", "Uid:\t990\t0\t990\t990"),
            ("Uid:\t990\t990\t990\t990", "Uid:\t990\t990\t0\t990"),
            ("Gid:\t989\t989\t989\t989", "Gid:\t989\t989\t989\t0"),
            ("Groups:\t", "Groups:\t0 "),
            ("CapEff:\t0000000000000000", "CapEff:\t0000000000000040"),
            ("CapPrm:\t0000000000000000", "CapPrm:\t000001ffffffffff"),
        ] {
            let c = parse_creds(&STATUS.replace(from, to)).unwrap();
            assert!(!is_driver_user(&c, 990, 989), "{to}");
        }
        assert!(parse_creds("Uid:\t1\n").is_none());
        assert!(parse_creds(&STATUS.replace("Groups:\t", "Groups:\tx")).is_none());
    }

    #[test]
    fn the_cgroup_leaf_is_read_from_the_last_component() {
        assert!(in_cgroup(
            "0::/system.slice/s.service/driver-1-0\n",
            "driver-1-0"
        ));
        assert!(!in_cgroup(
            "0::/system.slice/s.service/driver-1-0\n",
            "driver-1"
        ));
        assert!(!in_cgroup(
            "0::/system.slice/s.service/spawner\n",
            "driver-1-0"
        ));
        assert!(
            !in_cgroup("1:name=x:/driver-1-0\n", "driver-1-0"),
            "v1 lines do not count"
        );
        assert!(!in_cgroup("", "driver-1-0"));
    }
}
