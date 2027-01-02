//! These tests check the classes of the kinds of leaf. The first reads every `u8` constant declared in the `merkle`
//! module's source files, other than the leaf and node prefixes. It fails on any whose value is the kind byte of no
//! classified kind. A version that adds a kind of leaf therefore fails here until the kind has a class. The second and
//! third check that every kind has at least one class and that every class allows at least one read mode. They also
//! check that a kind read only by key allows no walk. The last checks that the scan of the source finds a kind constant
//! whatever its visibility.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::*;

/// Every kind byte `merkle` gives a key, read from its source, is a classified kind's: a version that adds a kind of
/// leaf fails here until the kind is classed.
#[test]
fn every_kind_of_leaf_in_the_tree_is_classed() {
    let classed: BTreeSet<u8> = LeafKind::ALL.iter().map(|kind| kind.byte()).collect();
    let unclassed: Vec<String> = kind_constants(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src/merkle"))
        .into_iter()
        .filter(|(_, byte)| !classed.contains(byte))
        .map(|(name, byte)| format!("{name} = {byte}"))
        .collect();
    assert!(unclassed.is_empty(), "leaf kinds with no class: {unclassed:?}");
}

#[test]
fn every_kind_has_a_class_and_every_class_a_mode() {
    for kind in LeafKind::ALL {
        assert!(!kind.classes().is_empty(), "{kind}");
        assert!(kind.classes().iter().all(|class| !class.modes().is_empty()), "{kind}");
    }
    let listed: BTreeSet<LeafKind> = LeafKind::ALL.into_iter().collect();
    assert_eq!(listed.len(), LeafKind::ALL.len(), "each kind is listed once");
}

#[test]
fn a_kind_read_only_by_key_allows_no_walk() {
    assert_eq!(LeafKind::Counts.modes(), [ReadMode::Key]);
    assert!(!LeafKind::WithdrawalApproval.modes().contains(&ReadMode::Iteration));
    assert!(LeafKind::PeriodResult.modes().contains(&ReadMode::First));
    assert_eq!(collection_kind("markouts"), Some(LeafKind::Markout));
    assert_eq!(collection_kind("no_such_collection"), None);
}

#[test]
fn the_source_scan_finds_a_kind_constant() {
    let dir = std::env::temp_dir().join(format!("witness-kinds-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let source = "const NEW_KIND: u8 = 99;\npub const PUBLIC_KIND: u8 = 98;\npub(super) const NEAR_KIND: u8 = 0x61;\n\
                  // const COMMENTED: u8 = 1;\nconst LEAF_PREFIX: u8 = 0x00;\n";
    fs::write(dir.join("new.rs"), source).unwrap();
    let found = kind_constants(&dir);
    fs::remove_dir_all(&dir).unwrap();
    let names = |kinds: &[(&str, u8)]| kinds.iter().map(|(name, byte)| ((*name).to_owned(), *byte)).collect::<Vec<_>>();
    assert_eq!(found, names(&[("NEW_KIND", 99), ("PUBLIC_KIND", 98), ("NEAR_KIND", 0x61)]));
}

// ── Helpers ──

/// Each `const NAME: u8 = N;` in the Rust files under `dir` but the leaf and node prefixes, with its value.
fn kind_constants(dir: &Path) -> Vec<(String, u8)> {
    let mut found = Vec::new();
    for file in rust_files(dir) {
        let text = fs::read_to_string(&file).unwrap();
        for line in text.lines() {
            // Whatever its visibility: `const`, `pub const`, `pub(crate) const` and the rest.
            let line = line.trim();
            let Some((visibility, rest)) = line.split_once("const ") else { continue };
            if !(visibility.is_empty() || visibility.starts_with("pub")) {
                continue;
            }
            let Some((name, value)) = rest.split_once(": u8 = ") else { continue };
            if name.ends_with("_PREFIX") {
                continue;
            }
            let value = value.trim_end_matches(';');
            let byte = match value.strip_prefix("0x") {
                Some(hex) => u8::from_str_radix(hex, 16),
                None => value.parse(),
            };
            found.push((name.to_owned(), byte.unwrap_or_else(|_| panic!("{}: {line}", file.display()))));
        }
    }
    found
}

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(rust_files(&path));
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
    files.sort();
    files
}
