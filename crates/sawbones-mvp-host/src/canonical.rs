//! The canonical text of a parsed configuration: what the owner signs.
//!
//! Built from the typed [`Config`], never from the file's text, so comments,
//! spacing and the order of keys, instruments and pairs cannot change it.
//! Every field that changes the bench's behaviour is in it. The text is
//! line-oriented and deterministic: a version header, the host's settings,
//! then every instrument (sorted by id) and every pair (sorted by name), one
//! `key value` line per field, so a change shows as a short line diff
//! ([`diff`]) and not as a whole file.
//!
//! After the header come the bench id and the serial (`bench_id none` and
//! `config_serial 0` when the file sets neither), so a signature is for one
//! bench and one point in its history (#497). In the daemon the principals
//! (name and Unix user id, sorted by user id) follow as `daemon principal`
//! lines, so who may connect is signed too (#496); single-process mode has
//! none and no such lines.
//!
//! The Bluetooth address of a Pinecil is in the text (a different address is
//! a different instrument). The text stays in the owner's own files: the
//! state directory (mode 0600) and the owner's terminal. No tool shows it.

use crate::config::{Config, Endpoint, InstrumentConfig, NodeConfig, PairConfig, PortMark};

/// The first line of every canonical text.
pub const HEADER: &str = "sawbones-config canonical v2";

fn flag(b: bool) -> &'static str {
    if b {
        "true"
    } else {
        "false"
    }
}

fn instrument_lines(out: &mut String, i: &InstrumentConfig) {
    let id = i.id.as_str();
    let mut line = |key: &str, value: &str| {
        out.push_str("instrument ");
        out.push_str(id);
        out.push(' ');
        out.push_str(key);
        out.push(' ');
        out.push_str(value);
        out.push('\n');
    };
    line("kind", i.kind.as_str());
    line("label", i.label.as_str());
    line("poll_ms", &i.poll_ms.to_string());
    line(
        "temp_unit",
        i.temp_unit
            .map_or("none", sawbones_xdm1241::TempUnit::spelling),
    );
    line("open_resets_device", i.open_resets_device.as_str());
    match &i.endpoint {
        Endpoint::Serial { port, line: l } => {
            line("port", &port.display().to_string());
            line("line", l);
        }
        Endpoint::Sysfs(dir) => line("sysfs", &dir.display().to_string()),
        Endpoint::Discover(dir) => line("discover", &dir.display().to_string()),
        Endpoint::Roots { sys, proc } => {
            line("sys_root", &sys.display().to_string());
            line("proc_root", &proc.display().to_string());
        }
        Endpoint::Tap {
            port,
            line: l,
            max_seconds,
            max_bytes,
        } => {
            line("port", &port.display().to_string());
            line("line", l);
            line("max_seconds", &max_seconds.to_string());
            line("max_bytes", &max_bytes.to_string());
        }
        Endpoint::Net {
            interface,
            net_root,
        } => {
            line("interface", &interface.to_string());
            line("net_root", &net_root.display().to_string());
        }
        Endpoint::Bluetooth { adapter, address } => {
            line("adapter", adapter.as_str());
            line("address", &address.to_string());
        }
    }
    match &i.port_mark {
        None => line("mark", "none"),
        Some(PortMark {
            mark,
            role,
            power,
            power_declared,
            mark_set,
        }) => {
            line("mark", mark.as_str());
            line("role", role.map_or("none", |r| r.as_str()));
            line("power", power.as_str());
            line(
                "power_declared",
                &power_declared.map_or("none".to_owned(), |d| d.to_string()),
            );
            line("mark_set", &mark_set.to_string());
        }
    }
}

fn pair_lines(out: &mut String, p: &PairConfig) {
    let name = p.name.as_str();
    let mut line = |key: &str, value: &str| {
        out.push_str("pair ");
        out.push_str(name);
        out.push(' ');
        out.push_str(key);
        out.push(' ');
        out.push_str(value);
        out.push('\n');
    };
    line("a", p.a.source.as_str());
    line("b", p.b.source.as_str());
    line("relative_ppm", &p.relative_ppm.to_string());
    line("absolute", p.absolute.text());
    line("max_skew_ms", &p.max_skew_ms.to_string());
    line("max_age_ms", &p.max_age_ms.to_string());
}

fn node_lines(out: &mut String, n: &NodeConfig) {
    let name = n.name.as_str();
    let mut line = |key: &str, value: &str| {
        out.push_str("node ");
        out.push_str(name);
        out.push(' ');
        out.push_str(key);
        out.push(' ');
        out.push_str(value);
        out.push('\n');
    };
    line("source", n.source.as_str());
    line("noise_floor", n.noise_floor.text());
    line("placement", n.placement.as_str());
}

/// The canonical text of `config` with no daemon principals (the
/// single-process modes): [`canonical_with`] and an empty list.
#[must_use]
pub fn canonical(config: &Config) -> String {
    canonical_with(config, &[])
}

/// The SHA-256 of [`canonical_with`].
#[must_use]
pub fn digest_with(config: &Config, principals: &[(String, u32)]) -> [u8; 32] {
    use sha2::{Digest as _, Sha256};
    let mut h = Sha256::new();
    h.update(canonical_with(config, principals).as_bytes());
    h.finalize().into()
}

/// The canonical text of `config` and the daemon's `principals` (name and
/// user id): deterministic, line-oriented, ending in a newline. Principals
/// are sorted by user id, instruments by id and pairs by name.
#[must_use]
pub fn canonical_with(config: &Config, principals: &[(String, u32)]) -> String {
    let mut out = String::new();
    out.push_str(HEADER);
    out.push('\n');
    out.push_str("bench_id ");
    out.push_str(config.bench_id.as_ref().map_or("none", |b| b.as_str()));
    out.push('\n');
    out.push_str(&format!("config_serial {}\n", config.config_serial));
    let mut sorted: Vec<&(String, u32)> = principals.iter().collect();
    sorted.sort_by_key(|(name, uid)| (*uid, name.as_str()));
    for (name, uid) in sorted {
        out.push_str(&format!("daemon principal {name} {uid}\n"));
    }
    let mut host = |key: &str, value: &str| {
        out.push_str("host ");
        out.push_str(key);
        out.push(' ');
        out.push_str(value);
        out.push('\n');
    };
    host("poll_ms", &config.poll_ms.to_string());
    host("history", &config.history.to_string());
    host("allow_stimulus", flag(config.allow_stimulus));
    host("bench_max_volts", config.bench_max_volts.text());
    host("usb_sys_root", &config.usb_sys_root.display().to_string());
    host(
        "time_source",
        crate::tools::time_source_word(config.time_source),
    );
    host("heartbeat_s", &config.heartbeat_s.to_string());
    let mut instruments: Vec<&InstrumentConfig> = config.instruments.iter().collect();
    instruments.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
    for i in instruments {
        instrument_lines(&mut out, i);
    }
    let mut pairs: Vec<&PairConfig> = config.pairs.iter().collect();
    pairs.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
    for p in pairs {
        pair_lines(&mut out, p);
    }
    // Nodes come last, and a configuration with none adds no line, so every
    // signature made before nodes existed still matches its text.
    let mut nodes: Vec<&NodeConfig> = config.nodes.iter().collect();
    nodes.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
    for n in nodes {
        node_lines(&mut out, n);
    }
    out
}

/// A line diff of `new` against `old`: each removed line as `- <line>`, each
/// added line as `+ <line>`, unchanged lines left out. Both texts are small
/// (a configuration is at most 64 KiB), so the longest-common-subsequence
/// table is fine. Identical texts give an empty string.
#[must_use]
pub fn diff(old: &str, new: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    // Unchanged lines at the start and the end are never printed and need no
    // table, so only the middle is compared.
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let a = &a[prefix..a.len() - suffix];
    let b = &b[prefix..b.len() - suffix];
    let mut out = String::new();
    // The table is `(a+1)*(b+1)` cells. Past the cap (far above a 64 KiB
    // text with a few changed lines, #468) the middle is shown whole, every
    // old line removed and every new line added, rather than allocating
    // without bound.
    if (a.len() + 1).saturating_mul(b.len() + 1) > MAX_DIFF_CELLS {
        for line in a {
            out.push_str("- ");
            out.push_str(line);
            out.push('\n');
        }
        for line in b {
            out.push_str("+ ");
            out.push_str(line);
            out.push('\n');
        }
        return out;
    }
    let width = b.len() + 1;
    let mut table = vec![0u32; (a.len() + 1) * width];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            table[i * width + j] = if a[i] == b[j] {
                table[(i + 1) * width + j + 1] + 1
            } else {
                table[(i + 1) * width + j].max(table[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            i += 1;
            j += 1;
        } else if j == b.len()
            || (i < a.len() && table[(i + 1) * width + j] >= table[i * width + j + 1])
        {
            out.push_str("- ");
            out.push_str(a[i]);
            out.push('\n');
            i += 1;
        } else {
            out.push_str("+ ");
            out.push_str(b[j]);
            out.push('\n');
            j += 1;
        }
    }
    out
}

/// The most cells [`diff`] fills in its comparison table: 4 million, 16 MiB.
pub const MAX_DIFF_CELLS: usize = 4_000_000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_diff_shows_only_what_changed() {
        let d = diff("a\nb\nc\n", "a\nc\nd\n");
        assert_eq!(d, "- b\n+ d\n");
        assert_eq!(diff("a\n", "a\n"), "");
        assert_eq!(diff("", "x\ny\n"), "+ x\n+ y\n");
    }

    #[test]
    fn regression_468_a_diff_of_two_huge_texts_is_bounded_and_still_true() {
        let a: String = (0..3000).map(|n| format!("old {n}\n")).collect();
        let b: String = (0..3000).map(|n| format!("new {n}\n")).collect();
        let d = diff(&a, &b);
        assert_eq!(d.lines().filter(|l| l.starts_with("- ")).count(), 3000);
        assert_eq!(d.lines().filter(|l| l.starts_with("+ ")).count(), 3000);
        // A small change among many equal lines still shows as one pair.
        let base: String = (0..5000).map(|n| format!("line {n}\n")).collect();
        let changed = base.replace("line 2500\n", "line 2500 changed\n");
        assert_eq!(diff(&base, &changed), "- line 2500\n+ line 2500 changed\n");
    }
}
