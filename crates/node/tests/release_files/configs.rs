//! Release configurations as text: without their snapshots table or their marker comments, by their values' dotted
//! paths, and where two differ.

use std::collections::{BTreeMap, BTreeSet};

use super::read;

/// `text` without its `[snapshots]` table, from its header to the next table's.
pub fn without_snapshots(text: &str) -> String {
    let mut inside = false;
    let mut kept = String::new();
    for line in text.lines() {
        if line.starts_with('[') {
            inside = line == "[snapshots]";
        }
        if !inside {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    kept
}

/// The file at `path` with every marker comment taken off, as a tag's must be.
pub fn without_markers(path: &str) -> String {
    read(path).lines().map(|line| format!("{}\n", unmarked(line))).collect()
}

/// `line` without its trailing marker comment.
pub fn unmarked(line: &str) -> &str {
    ["# OWNER", "# REPLACE"]
        .iter()
        .filter_map(|marker| line.find(marker))
        .min()
        .map_or(line, |at| line[..at].trim_end())
}

/// Every value in a config by its dotted path, descending into tables but not into arrays.
pub fn leaves(text: &str) -> BTreeMap<String, toml::Value> {
    fn descend(prefix: &str, table: &toml::Table, out: &mut BTreeMap<String, toml::Value>) {
        for (key, value) in table {
            let path = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
            match value {
                toml::Value::Table(inner) => descend(&path, inner, out),
                _ => {
                    out.insert(path, value.clone());
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    descend("", &toml::from_str(text).unwrap(), &mut out);
    out
}

/// The paths at which `a` and `b` differ, or which only one holds, other than those `except` names
/// whole or, ending in a dot, by prefix.
pub fn differences(
    a: &BTreeMap<String, toml::Value>,
    b: &BTreeMap<String, toml::Value>,
    except: &[&str],
) -> Vec<String> {
    let excepted = |path: &str| except.iter().any(|e| path == *e || (e.ends_with('.') && path.starts_with(e)));
    let paths: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    paths.into_iter().filter(|path| !excepted(path) && a.get(*path) != b.get(*path)).cloned().collect()
}
