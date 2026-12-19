//! The walk over an encoding's JSON shape: every collection and string must take a bound from the table, and the
//! walk gives the most bytes the encoding takes with every bound full.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

/// How one collection or string in an encoding is bounded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Bound {
    /// A string of at most this many bytes.
    Bytes(usize),
    /// A list or set of at most this many items.
    Items(usize),
    /// A map of at most `most` entries, each key at most `key` bytes as written.
    Entries { most: usize, key: usize },
    /// A map nested in a map, of at most `most` entries across all of the outer map's values together, each key at
    /// most `key` bytes as written.
    Total { most: usize, key: usize },
    /// A map or set whose every entry is a leaf of its own, each key at most `key` bytes as written; any number of
    /// them, none counted in the encoding that holds them.
    Leaves { key: usize },
    /// A command's list whose every entry acts on a leaf of its own and is neither kept whole nor echoed: bounded by
    /// `MAX_COMMAND_BYTES` alone.
    Command,
    /// A collection no rule caps yet, for the reason given: walked, reported and counted as empty.
    Open(&'static str),
}

/// The bounds of each field that holds a collection or string, by the type and field that hold it, one bound for each
/// collection or string the field nests, outermost first.
pub(super) type Table = BTreeMap<(&'static str, &'static str), &'static [Bound]>;

/// What a walk found.
#[derive(Debug, Default)]
pub(super) struct Walk {
    /// Each collection or string with no bound, and each fault in the table, by path.
    pub(super) gaps: BTreeSet<String>,
    /// The table entries the walk used.
    pub(super) used: BTreeSet<(&'static str, &'static str)>,
    /// The most bytes each leaf of a leaf set takes, by the path of the set.
    pub(super) leaves: BTreeMap<String, u64>,
    /// Each collection no rule caps yet, by path, with the reason.
    pub(super) open: BTreeMap<String, &'static str>,
    /// The most bytes each field takes, by path.
    pub(super) fields: BTreeMap<String, u64>,
}

/// One walk's view of the shape and the table.
struct Walker<'a> {
    defs: &'a Map<String, Value>,
    table: &'a Table,
    /// The types being expanded, so a type that holds itself is a gap and not an endless walk.
    stack: Vec<String>,
    found: &'a mut Walk,
}

impl Walk {
    /// Walks `root`, the schema of the type `name` with its definitions under `$defs`, as the encoding at `path`,
    /// returning the most bytes it takes.
    pub(super) fn root(&mut self, path: &str, name: &str, root: &Value, table: &Table) -> u64 {
        let empty = Map::new();
        let defs = root.get("$defs").and_then(Value::as_object).unwrap_or(&empty);
        let mut walker = Walker { defs, table, stack: vec![name.to_owned()], found: self };
        walker.size(root, path, name, &[])
    }
}

impl Walker<'_> {
    /// The most bytes `node` takes as written, inside the type `owner`, with `bounds` the bounds left for the
    /// collections and strings it nests.
    fn size(&mut self, node: &Value, path: &str, owner: &str, bounds: &[Bound]) -> u64 {
        let Some(node) = node.as_object() else {
            self.gap(path, "takes any value");
            return 0;
        };
        if let Some(reference) = node.get("$ref").and_then(Value::as_str) {
            return self.reference(reference, path, bounds);
        }
        if let Some(value) = node.get("const") {
            return written(value);
        }
        if let Some(values) = node.get("enum").and_then(Value::as_array) {
            return values.iter().map(written).max().unwrap_or(0);
        }
        for key in ["anyOf", "oneOf"] {
            if let Some(branches) = node.get(key).and_then(Value::as_array) {
                return branches.iter().map(|branch| self.size(branch, path, owner, bounds)).max().unwrap_or(0);
            }
        }
        if node.contains_key("allOf") || node.contains_key("not") || node.contains_key("if") {
            self.gap(path, "uses a combination the walk does not read");
            return 0;
        }
        match node.get("type") {
            Some(Value::String(kind)) => self.typed(kind, node, path, owner, bounds),
            Some(Value::Array(kinds)) => kinds
                .iter()
                .filter_map(Value::as_str)
                .map(|kind| self.typed(kind, node, path, owner, bounds))
                .max()
                .unwrap_or(0),
            _ => {
                self.gap(path, "has no type");
                0
            }
        }
    }

    /// The most bytes a definition takes, refusing one that holds itself. A newtype's definition, which holds no
    /// fields, takes the bounds of the field that names it.
    fn reference(&mut self, reference: &str, path: &str, bounds: &[Bound]) -> u64 {
        let name = reference.trim_start_matches("#/$defs/").to_owned();
        let newtype = self.defs.get(&name).is_some_and(|def| def.get("properties").is_none());
        if !bounds.is_empty() && !newtype {
            self.gap(path, &format!("has bounds left over at the type {name}"));
        }
        if self.stack.contains(&name) {
            self.gap(path, &format!("holds the type {name} inside itself"));
            return 0;
        }
        let Some(def) = self.defs.get(&name) else {
            self.gap(path, &format!("names the type {name}, which has no definition"));
            return 0;
        };
        self.stack.push(name.clone());
        let size = self.size(def, path, &name, if newtype { bounds } else { &[] });
        self.stack.pop();
        size
    }

    /// The most bytes a node of one JSON type takes.
    fn typed(&mut self, kind: &str, node: &Map<String, Value>, path: &str, owner: &str, bounds: &[Bound]) -> u64 {
        match kind {
            "null" => 4,
            "boolean" => 5,
            "integer" => integer(node).unwrap_or_else(|| {
                self.gap(path, "is an integer of no known width");
                0
            }),
            "string" => self.string(node, path, owner, bounds),
            "array" => self.array(node, path, owner, bounds),
            "object" => self.object(node, path, owner, bounds),
            _ => {
                self.gap(path, &format!("is of the type {kind}"));
                0
            }
        }
    }

    /// The most bytes a string takes: its own most length in an alphabet JSON writes as is, else its bound, each
    /// byte written as a six-byte escape at worst.
    fn string(&mut self, node: &Map<String, Value>, path: &str, owner: &str, bounds: &[Bound]) -> u64 {
        let fixed = node.get("maxLength").and_then(Value::as_u64);
        let plain = node.get("x-ascii").is_some() || node.get("pattern").is_some();
        match (fixed, plain, node.get("format").and_then(Value::as_str)) {
            (Some(chars), true, _) => return chars + 2,
            // A date, `+262143-12-31`, and a date and time with nanoseconds.
            (_, _, Some("date")) => return 15,
            (_, _, Some("partial-date-time" | "date-time")) => return 34,
            _ => {}
        }
        match bounds.first() {
            Some(Bound::Bytes(bytes)) => {
                self.leftover(path, &bounds[1..]);
                *bytes as u64 * 6 + 2
            }
            Some(Bound::Command) => crate::bounds::MAX_COMMAND_BYTES as u64,
            Some(other) => {
                self.gap(path, &format!("is a string bounded as {other:?}"));
                0
            }
            None => {
                self.gap(path, &format!("is a string with no bound, in {owner}"));
                0
            }
        }
    }

    /// The most bytes a list or set takes.
    fn array(&mut self, node: &Map<String, Value>, path: &str, owner: &str, bounds: &[Bound]) -> u64 {
        if let Some(prefix) = node.get("prefixItems").and_then(Value::as_array) {
            let items: u64 = prefix.iter().map(|item| self.size(item, &format!("{path}/#"), owner, bounds)).sum();
            return items + prefix.len() as u64 + 1;
        }
        let item = node.get("items").cloned().unwrap_or(Value::Bool(true));
        let item_path = format!("{path}/*");
        // A fixed-length array states its own length.
        if let (None, Some(most)) = (bounds.first(), node.get("maxItems").and_then(Value::as_u64)) {
            let size = self.size(&item, &item_path, owner, bounds);
            return most * (size + 1) + 2;
        }
        match bounds.first() {
            Some(Bound::Items(most)) => {
                let size = self.size(&item, &item_path, owner, &bounds[1..]);
                *most as u64 * (size + 1) + 2
            }
            Some(Bound::Leaves { .. }) => {
                let size = self.size(&item, &item_path, owner, &bounds[1..]);
                self.record_leaf(path, size);
                2
            }
            Some(Bound::Command) => {
                self.size(&item, &item_path, owner, &bounds[1..]);
                2
            }
            Some(Bound::Open(reason)) => {
                self.size(&item, &item_path, owner, &bounds[1..]);
                self.found.open.insert(path.to_owned(), reason);
                2
            }
            Some(other) => {
                self.gap(path, &format!("is a list bounded as {other:?}"));
                0
            }
            None => {
                self.gap(path, &format!("is a list with no bound, in {owner}"));
                0
            }
        }
    }

    /// The most bytes an object takes: a struct's fields, each bounded by the table, or a map's entries.
    fn object(&mut self, node: &Map<String, Value>, path: &str, owner: &str, bounds: &[Bound]) -> u64 {
        let mut size = 2;
        if let Some(fields) = node.get("properties").and_then(Value::as_object) {
            let variant = variant_of(fields);
            for (field, shape) in fields {
                let named = variant.map_or_else(|| field.clone(), |tag| format!("{tag}.{field}"));
                let entry = self.entry(owner, &named).or_else(|| self.entry(owner, field)).unwrap_or(&[]);
                let field_path = format!("{path}/{field}");
                let field_size = self.size(shape, &field_path, owner, entry);
                let most = self.found.fields.entry(field_path).or_default();
                *most = (*most).max(field_size);
                size += field.len() as u64 + 4 + field_size;
            }
        }
        let values: Vec<&Value> = node
            .get("additionalProperties")
            .filter(|value| value.is_object())
            .into_iter()
            .chain(node.get("patternProperties").and_then(Value::as_object).into_iter().flat_map(|map| map.values()))
            .collect();
        let Some(value) = values.first() else { return size };
        let entry_path = format!("{path}/*");
        match bounds.first() {
            // Inner maps sharing one total: each outer entry's key and empty map, and the total's entries once.
            Some(Bound::Entries { most, key }) if matches!(bounds.get(1), Some(Bound::Total { .. })) => {
                let Some(Bound::Total { most: total, key: inner_key }) = bounds.get(1) else { unreachable!() };
                let inner = node_values(value)
                    .first()
                    .map_or(0, |inner| self.size(inner, &format!("{entry_path}/*"), owner, &bounds[2..]));
                size + *most as u64 * (*key as u64 + 4) + *total as u64 * (*inner_key as u64 + inner + 2)
            }
            Some(Bound::Entries { most, key }) => {
                let value = self.size(value, &entry_path, owner, &bounds[1..]);
                size + *most as u64 * (*key as u64 + value + 2)
            }
            Some(Bound::Leaves { .. }) => {
                let value = self.size(value, &entry_path, owner, &bounds[1..]);
                self.record_leaf(path, value);
                size
            }
            Some(Bound::Open(reason)) => {
                self.size(value, &entry_path, owner, &bounds[1..]);
                self.found.open.insert(path.to_owned(), reason);
                size
            }
            Some(other) => {
                self.gap(path, &format!("is a map bounded as {other:?}"));
                size
            }
            None => {
                self.gap(path, &format!("is a map with no bound, in {owner}"));
                size
            }
        }
    }

    /// The table's bounds for `field` of `owner`, marking the entry used.
    fn entry(&mut self, owner: &str, field: &str) -> Option<&'static [Bound]> {
        let (key, bounds) = self.table.iter().find(|((type_name, name), _)| *type_name == owner && *name == field)?;
        self.found.used.insert(*key);
        Some(bounds)
    }

    /// Records the most bytes one leaf of the set at `path` takes.
    fn record_leaf(&mut self, path: &str, size: u64) {
        let most = self.found.leaves.entry(path.to_owned()).or_default();
        *most = (*most).max(size);
    }

    /// Refuses bounds a string has left over: the table names more nesting than the shape holds.
    fn leftover(&mut self, path: &str, bounds: &[Bound]) {
        if !bounds.is_empty() {
            self.gap(path, "has bounds left over");
        }
    }

    /// Records a gap at `path`.
    fn gap(&mut self, path: &str, what: &str) {
        self.found.gaps.insert(format!("{path} {what}"));
    }
}

/// The schemas of a map node's values: its additional properties' and each pattern's.
fn node_values(node: &Value) -> Vec<&Value> {
    node.get("additionalProperties")
        .filter(|value| value.is_object())
        .into_iter()
        .chain(node.get("patternProperties").and_then(Value::as_object).into_iter().flat_map(|map| map.values()))
        .collect()
}

/// The variant an internally tagged enum's branch names: its one field whose shape is a constant string.
fn variant_of(fields: &Map<String, Value>) -> Option<&str> {
    fields.values().find_map(|shape| shape.get("const").and_then(Value::as_str))
}

/// The bytes a constant takes as written.
fn written(value: &Value) -> u64 {
    // A schema's constants are JSON values, which serialise.
    serde_json::to_string(value).expect("a JSON value serialises").len() as u64
}

/// The most digits and sign an integer of the node's width prints.
fn integer(node: &Map<String, Value>) -> Option<u64> {
    let digits = match node.get("format").and_then(Value::as_str)? {
        "uint8" => 3,
        "int8" => 4,
        "uint16" => 5,
        "int16" => 6,
        "uint32" => 10,
        "int32" => 11,
        "uint" | "uint64" | "int" | "int64" => 20,
        "uint128" => 39,
        "int128" => 40,
        _ => return None,
    };
    Some(digits)
}
