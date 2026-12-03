//! The export envelope carries no outside text (alignment document, seam 4f,
//! code change rank 6).
//!
//! The repository-wide allow-list test in `policy_and_reading.rs` already
//! fails when any new file calls the untrusted-text accessor. These checks add
//! the two things rank 6 names for the exporter in particular: it is not on
//! the allow-list, and its source never names the untrusted-text type, so the
//! export type cannot hold one.

use std::fs;
use std::path::Path;

/// Joined from pieces so this file does not contain the strings it hunts for.
fn accessor() -> String {
    ["as_untrusted", "_str"].concat()
}

fn wrapper() -> String {
    ["World", "Text"].concat()
}

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for item in fs::read_dir(dir).unwrap().flatten() {
        let path = item.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn redteam_exp_001_the_exporter_is_not_on_the_untrusted_str_allow_list() {
    let root = sawbones_redteam::repo_root();
    let allow = fs::read_to_string(root.join("redteam/as_untrusted_str.allow")).unwrap();
    assert!(
        !allow
            .lines()
            .any(|l| !l.trim_start().starts_with('#') && l.contains("sawbones-export")),
        "sawbones-export must never be allow-listed for the raw accessor"
    );
}

#[test]
fn redteam_exp_002_the_export_source_never_names_the_untrusted_text_type_or_accessor() {
    let root = sawbones_redteam::repo_root();
    let src = root.join("crates/sawbones-export/src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    assert!(files.len() >= 8, "found only {} files", files.len());
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        for needle in [accessor(), wrapper()] {
            let in_code = text.lines().any(|l| {
                let t = l.trim_start();
                !t.starts_with("//") && l.contains(needle.as_str())
            });
            assert!(!in_code, "{} names {needle} in code", file.display());
        }
    }
}
