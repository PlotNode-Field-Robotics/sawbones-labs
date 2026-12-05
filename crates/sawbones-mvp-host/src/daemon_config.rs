//! The daemon's part of the configuration file: where the socket is, who may
//! connect, and which Unix user id is which principal.
//!
//! ```toml
//! [daemon]
//! socket = "/run/sawbones/saw-bench.sock"   # default
//! socket_group = "sawbones-mcp"             # a group name or a number; default: the daemon's own group
//! socket_mode = "0660"                      # "0660" (default) or "0600"
//! max_connections = 16                      # the whole daemon, 1 to 64
//! max_connections_per_principal = 4         # 1 to max_connections
//!
//! [[principal]]
//! name = "mac-1"        # letters, digits, '_', '-', '.'; at most 32 bytes
//! uid = 1000            # the Unix user id of the login that connects
//! ```
//!
//! The owner's allowed-signers file is not named here: this table is not
//! signed, and a trust anchor must not come from the file it vouches for
//! (#496). It is the daemon's `--config-allowed-signers PATH` argument. The
//! principals below are in the signed canonical text.
//!
//! The principal is whoever the operating system says is on the other end of
//! the socket ([`crate::peer`]), looked up here by user id. There is no key
//! in this file and nothing a client sends is consulted. A file with no
//! `[[principal]]` is refused: a daemon nobody may use has no business
//! holding the ports.
//!
//! A user id is a number on purpose: the daemon does no name lookup of a user
//! (no NSS, no directory service) while it is deciding who is asking. A
//! group name is looked up once, at start, in `/etc/group`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use serde::Deserialize;

use crate::config::{ConfigError, MAX_CONFIG_BYTES};

/// Where the socket is when the file says nothing.
pub const DEFAULT_SOCKET: &str = "/run/sawbones/saw-bench.sock";
/// The default file mode of the socket.
pub const DEFAULT_SOCKET_MODE: u32 = 0o660;
/// The default most connections the daemon serves at once.
pub const DEFAULT_MAX_CONNECTIONS: usize = 16;
/// The most connections the file may allow.
pub const MAX_MAX_CONNECTIONS: usize = 64;
/// The default most connections one principal may hold open.
pub const DEFAULT_MAX_PER_PRINCIPAL: usize = 4;
/// The most principals.
pub const MAX_PRINCIPALS: usize = 16;
/// The longest principal name, in bytes.
pub const MAX_PRINCIPAL_BYTES: usize = 32;

/// A principal's name: a name from the operator's file, never from a client.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Principal(Arc<str>);

impl Principal {
    /// A principal named `name`, if the name is 1 to 32 bytes of ASCII
    /// letters, digits, `_`, `-` and `.`, starting with a letter or digit.
    #[must_use]
    pub fn new(name: &str) -> Option<Principal> {
        let ok = !name.is_empty()
            && name.len() <= MAX_PRINCIPAL_BYTES
            && name.starts_with(|c: char| c.is_ascii_alphanumeric())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
        ok.then(|| Principal(Arc::from(name)))
    }

    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Principal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// How the file names the socket's group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupSpec {
    /// A group name, looked up once at start in `/etc/group`.
    Name(String),
    /// A numeric group id.
    Gid(u32),
}

/// Which principal a user id is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrincipalMap {
    by_uid: BTreeMap<u32, Principal>,
}

impl PrincipalMap {
    /// A map from `(name, uid)` pairs.
    ///
    /// # Errors
    ///
    /// A message when a name or a user id repeats, or a name is not valid.
    pub fn new(entries: &[(String, u32)]) -> Result<Self, String> {
        let mut by_uid = BTreeMap::new();
        let mut names = BTreeSet::new();
        for (name, uid) in entries {
            let principal = Principal::new(name).ok_or(
                "a principal name is not valid (1 to 32 bytes of letters, digits, '_', '-', '.')",
            )?;
            if !names.insert(name.clone()) {
                return Err("two principals have the same name".to_owned());
            }
            if by_uid.insert(*uid, principal).is_some() {
                return Err("two principals have the same user id".to_owned());
            }
        }
        Ok(PrincipalMap { by_uid })
    }

    /// The principal of `uid`, or `None` for a user id that maps to nothing.
    #[must_use]
    pub fn of_uid(&self, uid: u32) -> Option<&Principal> {
        self.by_uid.get(&uid)
    }

    /// Every user id and its principal, in user-id order.
    pub fn entries(&self) -> impl Iterator<Item = (u32, &Principal)> {
        self.by_uid.iter().map(|(u, p)| (*u, p))
    }

    /// Every principal, in user-id order.
    pub fn principals(&self) -> impl Iterator<Item = &Principal> {
        self.by_uid.values()
    }

    /// How many principals.
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_uid.len()
    }

    /// Whether there is none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_uid.is_empty()
    }
}

/// The daemon's configuration, validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonConfig {
    /// The socket's path.
    pub socket: PathBuf,
    /// The socket's group; `None` leaves the daemon's own group on it.
    pub socket_group: Option<GroupSpec>,
    /// The socket's file mode (`0o660` or `0o600`).
    pub socket_mode: u32,
    /// The most connections served at once.
    pub max_connections: usize,
    /// The most one principal may hold open.
    pub max_per_principal: usize,
    /// Who is who.
    pub principals: PrincipalMap,
}

impl DaemonConfig {
    /// Every principal's name and user id, in user-id order: what the
    /// canonical text signs.
    #[must_use]
    pub fn principal_entries(&self) -> Vec<(String, u32)> {
        self.principals
            .entries()
            .map(|(uid, p)| (p.as_str().to_owned(), uid))
            .collect()
    }
}

#[derive(Debug, Deserialize)]
struct RawFile {
    #[serde(default)]
    daemon: RawDaemon,
    #[serde(default)]
    principal: Vec<RawPrincipal>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDaemon {
    socket: Option<String>,
    socket_group: Option<toml::Value>,
    socket_mode: Option<String>,
    max_connections: Option<usize>,
    max_connections_per_principal: Option<usize>,
    /// Refused (#496): the trust anchor is a start argument, not a key here.
    config_allowed_signers: Option<toml::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPrincipal {
    name: String,
    uid: u32,
}

fn invalid(message: &str) -> ConfigError {
    ConfigError::Invalid(message.to_owned())
}

/// Parses the daemon's sections out of configuration text. Every other
/// section is `crate::config`'s and is not looked at here.
///
/// # Errors
///
/// [`ConfigError`] for a shape or value the daemon refuses.
pub fn parse(text: &str) -> Result<DaemonConfig, ConfigError> {
    if text.len() as u64 > MAX_CONFIG_BYTES {
        return Err(ConfigError::TooLarge);
    }
    let raw: RawFile = toml::from_str(text).map_err(|_| ConfigError::Shape)?;
    let socket = raw.daemon.socket.as_deref().unwrap_or(DEFAULT_SOCKET);
    if socket.len() > MAX_SOCKET_PATH {
        return Err(invalid(
            "daemon: socket path is longer than 107 bytes, the most a Unix socket address holds",
        ));
    }
    if !is_plain_absolute(socket) {
        return Err(invalid(
            "daemon: socket must be an absolute path of printable ASCII without spaces or '..'",
        ));
    }
    let socket_group = match raw.daemon.socket_group {
        None => None,
        Some(toml::Value::Integer(n)) => {
            Some(GroupSpec::Gid(u32::try_from(n).map_err(|_| {
                invalid("daemon: socket_group is not a group id")
            })?))
        }
        Some(toml::Value::String(s)) => {
            if let Ok(n) = s.parse::<u32>() {
                Some(GroupSpec::Gid(n))
            } else if is_group_name(&s) {
                Some(GroupSpec::Name(s))
            } else {
                return Err(invalid("daemon: socket_group is not a valid group name"));
            }
        }
        Some(_) => return Err(invalid("daemon: socket_group is a name or a number")),
    };
    let socket_mode = match raw.daemon.socket_mode.as_deref() {
        None | Some("0660") => 0o660,
        Some("0600") => 0o600,
        Some(_) => return Err(invalid("daemon: socket_mode must be \"0660\" or \"0600\"")),
    };
    let max_connections = raw
        .daemon
        .max_connections
        .unwrap_or(DEFAULT_MAX_CONNECTIONS);
    if !(1..=MAX_MAX_CONNECTIONS).contains(&max_connections) {
        return Err(invalid("daemon: max_connections must be 1 to 64"));
    }
    let max_per_principal = raw
        .daemon
        .max_connections_per_principal
        .unwrap_or(DEFAULT_MAX_PER_PRINCIPAL.min(max_connections));
    if !(1..=max_connections).contains(&max_per_principal) {
        return Err(invalid(
            "daemon: max_connections_per_principal must be 1 to max_connections",
        ));
    }
    if raw.daemon.config_allowed_signers.is_some() {
        return Err(invalid(
            "daemon: config_allowed_signers is no longer read from the file (it is not signed, so it cannot name the key that vouches for it); remove it and start the daemon with --config-allowed-signers PATH",
        ));
    }
    if raw.principal.is_empty() {
        return Err(invalid(
            "no [[principal]]: the daemon needs at least one name and user id, or nobody may connect",
        ));
    }
    if raw.principal.len() > MAX_PRINCIPALS {
        return Err(invalid("at most 16 principals"));
    }
    let entries: Vec<(String, u32)> = raw.principal.into_iter().map(|p| (p.name, p.uid)).collect();
    let principals = PrincipalMap::new(&entries).map_err(ConfigError::Invalid)?;
    // One slot is kept free for every principal that has none, so there must
    // be a slot for each.
    if principals.len() > max_connections {
        return Err(invalid(
            "daemon: max_connections must be at least the number of principals (a slot is kept for each)",
        ));
    }
    Ok(DaemonConfig {
        socket: PathBuf::from(socket),
        socket_group,
        socket_mode,
        max_connections,
        max_per_principal,
        principals,
    })
}

/// Reads the file once and returns both halves: the host's configuration
/// and the daemon's.
///
/// # Errors
///
/// [`ConfigError`], with the same wording `crate::config::load` uses.
pub fn load(path: &std::path::Path) -> Result<(crate::config::Config, DaemonConfig), ConfigError> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|e| ConfigError::Read(e.kind().to_string()))?;
    let mut text = String::new();
    file.take(MAX_CONFIG_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| ConfigError::Read(e.kind().to_string()))?;
    if text.len() as u64 > MAX_CONFIG_BYTES {
        return Err(ConfigError::TooLarge);
    }
    let mut config = crate::config::parse(&text)?;
    let daemon = parse(&text)?;
    // The daemon's digest is of the text the owner signs, which carries the
    // principals.
    config.digest = crate::canonical::digest_with(&config, &daemon.principal_entries());
    Ok((config, daemon))
}

/// The principals the owner signs for the file at `path`, as `config
/// canonical` needs them (#510): none for a file that has no `[daemon]` table
/// and no `[[principal]]` (a file for the single-process modes), and the
/// daemon's own principals otherwise.
///
/// A file that has either section and that the daemon would refuse is an
/// error, never a text without principals: the daemon would never build that
/// text, so a signature on it would vouch for nothing.
///
/// # Errors
///
/// [`ConfigError`] for a file that cannot be read, or that has a daemon
/// section the daemon refuses.
pub fn principals_for_signing(path: &std::path::Path) -> Result<Vec<(String, u32)>, ConfigError> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|e| ConfigError::Read(e.kind().to_string()))?;
    let mut text = String::new();
    file.take(MAX_CONFIG_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| ConfigError::Read(e.kind().to_string()))?;
    if text.len() as u64 > MAX_CONFIG_BYTES {
        return Err(ConfigError::TooLarge);
    }
    let table: toml::Table = toml::from_str(&text).map_err(|_| ConfigError::Shape)?;
    if !table.contains_key("daemon") && !table.contains_key("principal") {
        return Ok(Vec::new());
    }
    load(path).map(|(_, d)| d.principal_entries())
}

/// The longest a socket path can be: `sockaddr_un.sun_path` holds 108 bytes,
/// one of them the terminating NUL.
pub const MAX_SOCKET_PATH: usize = 107;

fn is_plain_absolute(s: &str) -> bool {
    s.starts_with('/')
        && s.len() <= MAX_SOCKET_PATH
        && s.bytes().all(|b| b.is_ascii_graphic())
        && !s.split('/').any(|c| c == "..")
        && !s.ends_with('/')
}

fn is_group_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

/// Looks `name` up in the text of an `/etc/group` file. Reads no other
/// source.
#[must_use]
pub fn gid_in_group_file(text: &str, name: &str) -> Option<u32> {
    text.lines().find_map(|line| {
        let mut f = line.split(':');
        (f.next()? == name).then(|| f.nth(1)?.parse().ok())?
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: &str = "[[principal]]\nname = \"mac-1\"\nuid = 1000\n";

    #[test]
    fn defaults_and_the_one_principal() {
        let c = parse(P).unwrap();
        assert_eq!(c.socket, PathBuf::from(DEFAULT_SOCKET));
        assert_eq!(c.socket_mode, 0o660);
        assert_eq!(c.socket_group, None);
        assert_eq!(c.max_connections, 16);
        assert_eq!(c.max_per_principal, 4);
        assert_eq!(c.principals.of_uid(1000).unwrap().as_str(), "mac-1");
        assert!(c.principals.of_uid(1001).is_none());
    }

    #[test]
    fn the_host_sections_do_not_trouble_it_and_it_does_not_trouble_them() {
        let text = format!("[host]\npoll_ms = 500\n\n[[instrument]]\nid = \"b\"\nkind = \"brain\"\n\n[daemon]\nsocket_group = \"sawbones-mcp\"\n\n{P}");
        let c = parse(&text).unwrap();
        assert_eq!(
            c.socket_group,
            Some(GroupSpec::Name("sawbones-mcp".to_owned()))
        );
        // The host parser accepts the same text and ignores both sections.
        crate::config::parse(&text).unwrap();
    }

    #[test]
    fn regression_496_the_allowed_signers_path_is_refused_in_the_file() {
        for value in [
            "\"/etc/sawbones/config_allowed_signers\"",
            "\"/tmp/mine\"",
            "1",
        ] {
            let t = format!("[daemon]\nconfig_allowed_signers = {value}\n\n{P}");
            let m = parse(&t).unwrap_err().to_string();
            assert!(m.contains("--config-allowed-signers"), "{m}");
            assert!(!m.contains("/tmp/mine"), "{m}");
        }
        // The principals the daemon signs are its map, in user-id order.
        let two = format!("{P}\n[[principal]]\nname = \"a\"\nuid = 5\n");
        let c = parse(&two).unwrap();
        assert_eq!(
            c.principal_entries(),
            vec![("a".to_owned(), 5), ("mac-1".to_owned(), 1000)]
        );
    }

    #[test]
    fn no_principal_is_refused() {
        assert!(matches!(parse("[daemon]\n"), Err(ConfigError::Invalid(_))));
        assert!(matches!(parse(""), Err(ConfigError::Invalid(_))));
    }

    #[test]
    fn repeats_and_bad_names_are_refused() {
        let two_uids = format!("{P}\n[[principal]]\nname = \"mac-2\"\nuid = 1000\n");
        assert!(parse(&two_uids).is_err());
        let two_names = format!("{P}\n[[principal]]\nname = \"mac-1\"\nuid = 1001\n");
        assert!(parse(&two_names).is_err());
        for bad in ["", "-x", "a b", "a/b", "a\u{e9}", &"x".repeat(33), "a\nb"] {
            let t = format!("[[principal]]\nname = {bad:?}\nuid = 5\n");
            assert!(parse(&t).is_err(), "{bad:?}");
        }
        assert!(parse("[[principal]]\nname = \"a\"\nuid = -1\n").is_err());
    }

    #[test]
    fn unknown_keys_and_wide_modes_are_refused() {
        for extra in [
            "socket_mode = \"0666\"",
            "socket_mode = \"0640\"",
            "mystery = 1",
            "max_connections = 0",
            "max_connections = 65",
            "max_connections_per_principal = 17",
            "socket = \"relative.sock\"",
            "socket = \"/run/../etc/x\"",
            "socket = \"/run/a b\"",
            "socket_group = \"Bad Group\"",
            "socket_group = -3",
        ] {
            let t = format!("[daemon]\n{extra}\n\n{P}");
            assert!(parse(&t).is_err(), "{extra}");
        }
        let unknown_principal_key = "[[principal]]\nname = \"a\"\nuid = 5\nrole = \"x\"\n";
        assert!(parse(unknown_principal_key).is_err());
    }

    #[test]
    fn review_369_3_there_must_be_a_connection_slot_for_every_principal() {
        let two = "[[principal]]\nname = \"a\"\nuid = 5\n\n[[principal]]\nname = \"b\"\nuid = 6\n";
        let t = format!("[daemon]\nmax_connections = 1\n\n{two}");
        assert!(parse(&t).is_err());
        let t = format!("[daemon]\nmax_connections = 2\n\n{two}");
        assert!(parse(&t).is_ok());
    }

    #[test]
    fn a_socket_path_longer_than_a_unix_address_holds_says_so() {
        let ok = format!("/{}", "a".repeat(MAX_SOCKET_PATH - 1));
        let t = format!("[daemon]\nsocket = \"{ok}\"\n\n{P}");
        assert!(parse(&t).is_ok());
        let long = format!("/{}", "a".repeat(MAX_SOCKET_PATH));
        let t = format!("[daemon]\nsocket = \"{long}\"\n\n{P}");
        let e = parse(&t).unwrap_err().to_string();
        assert!(e.contains("longer than 107 bytes"), "{e}");
    }

    #[test]
    fn a_group_given_as_a_number_is_a_gid() {
        let t = format!("[daemon]\nsocket_group = 990\n\n{P}");
        assert_eq!(parse(&t).unwrap().socket_group, Some(GroupSpec::Gid(990)));
        let t = format!("[daemon]\nsocket_group = \"990\"\n\n{P}");
        assert_eq!(parse(&t).unwrap().socket_group, Some(GroupSpec::Gid(990)));
    }

    #[test]
    fn the_group_file_is_read_by_name() {
        let g = "root:x:0:\nsawbones-mcp:x:991:saw\nbroken\n:x:7:\n";
        assert_eq!(gid_in_group_file(g, "sawbones-mcp"), Some(991));
        assert_eq!(gid_in_group_file(g, "sawbones"), None);
        assert_eq!(gid_in_group_file(g, "broken"), None);
    }

    #[test]
    fn a_principal_name_is_all_the_text_a_host_line_may_carry() {
        assert!(Principal::new("mac-1.a_b").is_some());
        assert!(Principal::new("mac 1").is_none());
        assert!(Principal::new("ma\u{202e}c").is_none());
    }

    fn temp_config(name: &str, text: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("saw-dc-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("saw-bench.toml");
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn regression_510_a_broken_daemon_table_is_an_error_for_canonical() {
        // No daemon sections: a single-process file, no principals.
        let ok = temp_config("none", "[host]\npoll_ms = 500\n");
        assert_eq!(principals_for_signing(&ok).unwrap(), Vec::new());
        // A good daemon file: its principals.
        let good = temp_config("good", &format!("{P}"));
        assert_eq!(
            principals_for_signing(&good).unwrap(),
            vec![("mac-1".to_owned(), 1000)]
        );
        // A broken [daemon] table, a bad principal table and a file with a
        // [daemon] table and no principal each fail, never an empty list.
        for (name, text) in [
            ("sock", format!("[daemon]\nsocket = \"relative\"\n\n{P}")),
            ("mode", format!("[daemon]\nsocket_mode = \"0777\"\n\n{P}")),
            ("noprin", "[daemon]\nmax_connections = 4\n".to_owned()),
            ("shape", "[daemon]\nbogus = 1\n".to_owned()),
        ] {
            let path = temp_config(name, &text);
            assert!(principals_for_signing(&path).is_err(), "{name}");
        }
    }
}
