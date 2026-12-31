//! The accounts a command's fills touched (`Engine::note_filled`), which it checks for close-out once its fills are
//! done (`closeout::FilledCheck`), in account order. While the command runs unit by unit the continuation commits each
//! set by the root of its tree (`tree`) and its size, so it stays the same size however many accounts the fills touch:
//! the accounts noted since the last check, and those the check under way walks. The engine holds the members: every
//! one in an engine that ran the command's units, and in a micro-step's the part of each tree its witness gives, which
//! decides each account the unit reads and the next one a check takes. A unit that reads an account the part leaves
//! out ends with no claim (`tracked::Missing::Filled`).

use std::collections::BTreeSet;
use std::ops::Bound;

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::machine::Mode;
use crate::merkle::EMPTY;
use crate::tracked::{Missing, missing};
use crate::types::AccountId;
use crate::witness::Part;

mod tree;
use crate::closeout::filled::tree::{AccountTree, MEMBER, account_key, key_account, least_after};

/// The root a counted unit commits for a set of touched accounts that holds one or more (`FilledSet::counted`).
const COUNTED: B256 = B256::with_last_byte(1);

/// A set of touched accounts as the continuation commits it: its tree's root and how many accounts it holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FilledRoot {
    pub(crate) root: B256,
    pub(crate) count: u64,
}

impl FilledRoot {
    /// Whether it commits no account.
    pub(crate) fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Whether it is a set's: the empty tree's root exactly when it holds none, since no leaf hashes to it.
    pub(crate) fn well_formed(&self) -> bool {
        self.is_empty() == (self.root == EMPTY)
    }
}

/// The continuation's touched accounts: those noted since the last check, and those the check under way walks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FilledRoots {
    #[serde(default, skip_serializing_if = "FilledRoot::is_empty")]
    pub(crate) noted: FilledRoot,
    #[serde(default, skip_serializing_if = "FilledRoot::is_empty")]
    pub(crate) checking: FilledRoot,
}

impl FilledRoots {
    /// Whether both commit no account.
    pub(crate) fn is_empty(&self) -> bool {
        self.noted.is_empty() && self.checking.is_empty()
    }
}

/// The engine's touched accounts, as `FilledRoots` commits them.
#[derive(Debug, Default)]
pub(crate) struct Filled {
    pub(crate) noted: FilledSet,
    pub(crate) checking: FilledSet,
}

impl Filled {
    /// The sets as their parts, which a micro-step's witness gives.
    pub(crate) fn given(noted: FilledSet, checking: FilledSet) -> Self {
        Self { noted, checking }
    }

    /// Their roots, as the continuation commits them.
    pub(crate) fn roots(&mut self) -> FilledRoots {
        FilledRoots { noted: self.noted.root(), checking: self.checking.root() }
    }

    /// What the continuation commits of them under `mode`: their roots when proving, and their counts alone when
    /// counting, as `apply`'s count reads only the counts and keeps no root (`FilledSet::counted`).
    pub(crate) fn committed(&mut self, mode: Mode) -> FilledRoots {
        match mode {
            Mode::Prove => self.roots(),
            Mode::Count => FilledRoots { noted: self.noted.counted(), checking: self.checking.counted() },
        }
    }

    /// Empties both, as the command begins, keeping how they are held.
    pub(crate) fn clear(&mut self) {
        self.noted.clear();
        self.checking.clear();
    }

    /// Takes the accounts noted, leaving none noted.
    pub(crate) fn take_noted(&mut self) -> FilledSet {
        self.noted.take()
    }
}

/// One set of touched accounts as the engine holds it.
#[derive(Debug)]
pub(crate) enum FilledSet {
    /// Every member, as an engine that ran the command's units holds them, with their tree once a root is taken.
    Whole { accounts: BTreeSet<AccountId>, tree: Option<Box<AccountTree>> },
    /// A micro-step's: the part of the tree its witness gives, if any, the set's size and its root, which a write
    /// marks stale.
    Given { part: Option<Part>, count: u64, root: B256, stale: bool },
}

impl Default for FilledSet {
    fn default() -> Self {
        FilledSet::Whole { accounts: BTreeSet::new(), tree: None }
    }
}

impl FilledSet {
    /// The set of `accounts`, every member held.
    pub(crate) fn of(accounts: BTreeSet<AccountId>) -> Self {
        FilledSet::Whole { accounts, tree: None }
    }

    /// The set committed by `root`, of which a micro-step's witness gives `part`, proven against it.
    pub(crate) fn given(part: Option<Part>, root: FilledRoot) -> Self {
        FilledSet::Given { part, count: root.count, root: root.root, stale: false }
    }

    /// Every member, where the engine holds them all.
    pub(crate) fn whole(&self) -> Option<&BTreeSet<AccountId>> {
        match self {
            FilledSet::Whole { accounts, .. } => Some(accounts),
            FilledSet::Given { .. } => None,
        }
    }

    /// How many accounts it holds.
    pub(crate) fn len(&self) -> u64 {
        match self {
            FilledSet::Whole { accounts, .. } => accounts.len() as u64,
            FilledSet::Given { count, .. } => *count,
        }
    }

    /// Whether it holds no account.
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether `account` is a member.
    pub(crate) fn contains(&self, account: AccountId) -> bool {
        match self {
            FilledSet::Whole { accounts, .. } => accounts.contains(&account),
            FilledSet::Given { part, .. } => decided(part.as_ref(), account).is_some(),
        }
    }

    /// Adds `account`, which a set already holding it keeps once.
    pub(crate) fn insert(&mut self, account: AccountId) {
        if !self.contains(account) {
            self.write(account, true);
        }
    }

    /// Takes `account` out, where it is a member.
    pub(crate) fn remove(&mut self, account: AccountId) {
        if self.contains(account) {
            self.write(account, false);
        }
    }

    /// The least member past `after`, or the least with none.
    pub(crate) fn next_after(&self, after: Option<AccountId>) -> Option<AccountId> {
        match self {
            FilledSet::Whole { accounts, .. } => match after {
                Some(after) => accounts.range((Bound::Excluded(after), Bound::Unbounded)).next(),
                None => accounts.first(),
            }
            .copied(),
            FilledSet::Given { part, .. } => {
                let at = after.unwrap_or(AccountId([0; 20]));
                let Some(part) = part.as_ref() else { lost(at) };
                let Ok(key) = least_after(part, after.map(account_key).as_ref()) else { lost(at) };
                // A key whose last twelve bytes are not zero names no account, so no set's tree holds it.
                key.map(|key| key_account(&key).unwrap_or_else(|| lost(at)))
            }
        }
    }

    /// The size, with `COUNTED` in place of the root of a set that holds an account: what a counted unit commits,
    /// as a counted restore point holds no state root, with no tree built.
    pub(crate) fn counted(&self) -> FilledRoot {
        let count = self.len();
        FilledRoot { root: if count == 0 { EMPTY } else { COUNTED }, count }
    }

    /// The root and size, committing what changed since the last root.
    pub(crate) fn root(&mut self) -> FilledRoot {
        match self {
            FilledSet::Whole { accounts, tree } => {
                let tree = tree.get_or_insert_with(|| Box::new(AccountTree::over(accounts)));
                FilledRoot { root: tree.root(), count: accounts.len() as u64 }
            }
            FilledSet::Given { part, count, root, stale } => {
                if std::mem::take(stale) {
                    *root = part.as_ref().map_or(*root, Part::hash);
                }
                FilledRoot { root: *root, count: *count }
            }
        }
    }

    /// The part of its tree at its last root on the paths to `accounts`, where the engine holds every member and has
    /// taken a root since its last write.
    pub(crate) fn part(&self, accounts: impl IntoIterator<Item = AccountId>) -> Option<Part> {
        match self {
            FilledSet::Whole { tree: Some(tree), .. } => tree.part(accounts),
            FilledSet::Whole { tree: None, .. } | FilledSet::Given { .. } => None,
        }
    }

    /// Empties it, keeping how it is held: an engine's set with no tree, a micro-step's as the empty tree.
    pub(crate) fn clear(&mut self) {
        self.take();
    }

    /// Takes the members out, leaving it empty and held as it was.
    pub(crate) fn take(&mut self) -> FilledSet {
        let mut emptied = match self {
            FilledSet::Whole { .. } => FilledSet::default(),
            FilledSet::Given { .. } => FilledSet::given(Some(Part::Empty), FilledRoot::default()),
        };
        std::mem::swap(self, &mut emptied);
        emptied
    }

    /// Adds `account`, which it does not hold, where `member`, or takes it out, which it holds, where not.
    fn write(&mut self, account: AccountId, member: bool) {
        match self {
            FilledSet::Whole { accounts, tree } => {
                if member {
                    accounts.insert(account);
                } else {
                    accounts.remove(&account);
                }
                if let Some(tree) = tree {
                    tree.write(account, member);
                }
            }
            FilledSet::Given { part, count, stale, .. } => {
                let part = part.as_mut().expect("a micro-step reads an account before it writes it");
                part.write(&account_key(account), member.then_some(MEMBER))
                    .expect("the account's path was read before its write");
                *count = if member { count.saturating_add(1) } else { count.saturating_sub(1) };
                *stale = true;
            }
        }
    }
}

/// Whether the tree `part` shows holds `account`: its value hash, or none.
/// Ends the step where the part leaves the account's path out.
fn decided(part: Option<&Part>, account: AccountId) -> Option<B256> {
    let Some(part) = part else { lost(account) };
    let Ok(found) = part.get(&account_key(account)) else { lost(account) };
    found
}

/// Ends a micro-step whose witness leaves out the path to `account`, or past it, in a tree the unit reads.
fn lost(account: AccountId) -> ! {
    missing(Missing::Filled(account))
}

#[cfg(test)]
mod tests;
