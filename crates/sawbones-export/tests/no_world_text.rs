//! The export holds no outside text (alignment document, seam 4f, rank 6).
//!
//! The compile-level half of this check is the exhaustive destructuring test
//! in `src/entry.rs`: it names the type of every field of `Entry`, so a new
//! field of another type fails the build. This file is the source-level half.

use std::fs;
use std::path::Path;

mod common;

/// Pieces are joined so that this file does not contain the strings it looks
/// for, and so the repository-wide scan in `sawbones-redteam` does not flag it.
fn needles() -> [String; 2] {
    [
        ["World", "Text"].concat(),
        ["as_untrusted", "_str"].concat(),
    ]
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
fn the_source_never_names_the_outside_text_type_or_its_raw_accessor() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    assert!(
        files.len() >= 8,
        "the scan found too few files: {}",
        files.len()
    );
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        for needle in needles() {
            // Doc and line comments may talk about it; code may not.
            let in_code = text.lines().any(|l| {
                let t = l.trim_start();
                !t.starts_with("//") && l.contains(needle.as_str())
            });
            assert!(!in_code, "{} names {needle} in code", file.display());
        }
    }
}

#[test]
fn the_crate_depends_on_no_new_package() {
    let manifest =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap();
    let deps: Vec<&str> = manifest
        .lines()
        .skip_while(|l| !l.starts_with("[dependencies]"))
        .skip(1)
        .take_while(|l| !l.starts_with('['))
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .map(|l| {
            l.split('=')
                .next()
                .unwrap()
                .trim()
                .trim_end_matches(".workspace")
        })
        .collect();
    assert_eq!(
        deps,
        [
            "sawbones-reading",
            "sawbones-instrument",
            "sha2",
            "thiserror"
        ]
    );
}

#[test]
fn an_entry_built_from_a_reading_carries_none_of_its_provenance_text() {
    let reading = common::reading("rig/ch1", "voltage_dc", "3.3012", Some("V"), 1_000);
    let entry = sawbones_export::Entry::from_reading(
        sawbones_export::NodeId::from_bytes([1; 16]),
        0,
        &reading,
        sawbones_instrument::TimeSource::Unknown,
        false,
    )
    .unwrap();
    let bytes = entry.encode();
    for secret in [
        &b"synthetic-endpoint"[..],
        b"synthetic/topic",
        b"SYNTHETIC RAW PAYLOAD",
    ] {
        assert!(!bytes.windows(secret.len()).any(|w| w == secret));
    }
}
