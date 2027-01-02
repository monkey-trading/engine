//! A micro-step's complete witness, from `V116`: what a step of a disputed command takes besides the claim it starts
//! from, and the step that checks it and runs one unit (`Engine::step`) on the state it gives.
//!
//! Each side of a dispute lists the addresses that the step reads, and the keys of other sets that it walks. The
//! witness gives the state of the union of both lists. It gives:
//!
//! - each listed address closed over its family. The family is the owner, from the address's sub-account leaf, and
//!   the owner's sub-accounts, derived from the factory. The witness gives the sub-accounts in index order. It stops
//!   at the first sub-account that has no sub-account leaf. Each address has every leaf keyed by it given or proven
//!   absent.
//! - each such account whole or in part (`entries`). An account given in part has the entries that the unit reads.
//!   At the market of each of its own positions, bets, open times or levels that the unit reads, it has all four
//!   kinds. Every account given in part has all four at each market where the unit queries an index built from the
//!   accounts (`hot_indexes::decided`). The witness states how many positions, bets, orders and pending markouts it
//!   leaves out, and the account's leaves count them.
//! - the leaves of the markets that the unit reads, and of the markets of the positions and bets given
//!   (`markets`), each with its markout-spread leaf. The remaining state names every other market.
//! - the remaining-state leaf, whose committed sizes stand for the members of each set that the witness leaves out
//!   (`merkle::SetCounts`), and the bounds of each market that the unit reads.
//! - every entry of the collections that have leaves of their own in protocol version `V114` and later
//!   (`merkle::relaid`), with two exceptions. An account's reversed deposits come only with the account. The bounds of
//!   each market whose bounds the unit does not read are left out. The witness lists each such market, and its part
//!   proves that the root holds the market's bounds (`Given::bounds_left`, `OperatorBounds::left_out`). No two entries
//!   that the witness gives may share a key.
//! - in protocol version `V123` and later, each of the largest parts of the remaining state that the unit reads, in a
//!   leaf of its own (`merkle::Lodging`). The witness leaves out every other such part.
//! - every holder of each corporate action whose holders the unit reads as a group, checked against the count in the
//!   action's leaf, and each holding that a walk of them reaches (`corporate::holdings`).
//! - the weight that a MONKEY period close's allocation unit takes, proven against the accumulator in its
//!   continuation (`weight`).
//! - the mark of the notes' market leaf (`Given::notes_mark`). While notes have claims, a note's value reads every
//!   market, and a witness may give only some markets. A step whose unit leaves every input of a note's value as it
//!   was marks the leaf at the given mark. The check binds that mark to the root.
//! - the parts of the trees of a command's touched accounts that the unit reads, proven against the roots in its
//!   continuation (`filled`). A command's touched accounts are the accounts that its fills touched.
//! - in protocol version `V119` and later, the exit terms, whose totals the step moves by what the unit changed
//!   (`terms`).
//! - each other entry that the unit reads.
//!
//! The witness's part of the state tree (`Part`) proves all of this against the claim's root. It gives each subtree
//! off its paths by the subtree's two children's hashes.
//!
//! The step first checks the witness. It then runs the unit with every read recorded. The exception is a check of
//! entries that the witness gives whole for another reason (`Engine::unrecorded`), such as a multi-order's check of
//! its account's matched markouts. The step checks each read against the classes of the kind of leaf that it reads
//! (`classes`). It writes what the unit changed into the part. It then gives the claim after the unit, with each
//! side's weight. A side's weight is how many addresses its list names, once closed over families, and how many
//! other keys it names.
//!
//! A step from a witness that lacks what the unit reads is rejected. Most such reads return an error. A read of one
//! of these entries in place ends the step instead, with a panic whose payload names the entry (`Missing`):
//!
//! - a market, or a market's bounds;
//! - an account's entry, or a market's resting orders while any account's orders are left out;
//! - an index built from the accounts, queried at a market where an account given in part may hold an entry that the
//!   witness left out (`Engine::require_decided`);
//! - a trailing-stop peak;
//! - a pending markout;
//! - an account that a command's fills touched;
//! - a part of the state with a leaf of its own (`merkle::Lodging`).
//!
//! In protocol version `V120` and later, a unit that returns to a restore point (`machine::horizon`) runs on the state
//! at that point. Its witness proves that state against the root that the continuation holds for the point. The parts
//! of the touched accounts' trees are proven against the root that the point holds for them (`filled`). A step from a
//! witness stores no state at a restore point, so each returning unit depends on its own witness alone.
//!
//! In protocol version `V116` and later, a market's leaf counts the accounts that hold a position in it
//! (`MarketState::holders`). A binary market's leaf counts the accounts that hold its contracts, once each, whatever
//! their quantity. A test of whether a market holds positions reads that count
//! and no account (`Engine::holds_positions`). A binary settlement's count of a strike's holders left to pay reads it
//! too. A test of whether a market holds levels reads the account of the market's first holder of levels
//! (`levels::trigger`). These reads keep a step from depending on whether an index rebuilt from the accounts given is
//! empty, or on its size.
//!
//! The step is sound only while every genuine superset of what a unit reads, closed under families, gives the same
//! result, which `docs/security-model.md` argues for each kind of unit. It refuses three kinds of unit: one under a
//! version before `V116`, whose root commits no count; a unit of an activation's walks, `V116`'s, which writes each
//! account's first count leaf from orders and markouts that no earlier root bounds, `V114`'s, which an activation from
//! before `V114` runs before it, and `V119`'s, which builds the custody indexes from every receipt once any `V118`
//! snapshot split the activation also runs is done; and a unit in protocol versions up to `V118` that changes custody
//! state or the finalised frontier, or that starts the custody indexes. In those versions the exit terms read every
//! receipt. In `V119` and later a custody command finds each entry it walks by a keyed search. One honest list fixes
//! the entry each search finds. No custody command reads a custody index whole.

mod build;
mod classes;
mod edit;
mod entries;
mod filled;
mod markets;
mod part;
mod reads;
mod state;
pub(crate) mod terms;
mod view;
mod weight;
pub use build::{Builder, honest_lists};
pub use classes::{Class, LeafKind, collection_kind};
pub use part::{OffPath, Part};
pub use view::Keep;

pub(crate) use reads::leaf_key;

pub use crate::tracked::Missing;

use std::collections::BTreeSet;
use std::sync::Arc;

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::engine::{Markout, SequenceError};
use crate::machine::{Claim, CommandInput, Continuation, Horizon, Standing, StepError, UnitReport};
use crate::merkle::{ExitTerms, Lodging, SetCounts};
use crate::types::{AccountId, MarketId};

/// The engine's keyed collections, by their fields in its encoding, whose members `Witness::members` lists.
const COLLECTIONS: [&str; 28] = [
    "accounts",
    "credited_refs",
    "staking_refs",
    "request_nonces",
    "request_buckets",
    "period_results",
    "entitlements",
    "corporate_actions",
    "corporate_refs",
    "corporate_holdings",
    "emission_ledgers",
    "deposits",
    "deposit_transactions",
    "legacy_deposits",
    "reversed_deposits",
    "withdrawal_queue",
    "withdrawal_approvals",
    "staked",
    "distributions",
    "awards",
    "session_keys",
    "toxicity_scores",
    "markout_spreads",
    "volumes",
    "sub_accounts",
    "eligibility",
    "held_deposits",
    "pending_deposits",
];

/// What a side lists: an address, closed over its family, or the key of another set a unit reads by key, as a unit's
/// reads name it (`machine::Read`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Listed {
    Account(AccountId),
    Key { collection: String, key: String },
}

/// A step's witness: the claim it starts from, the two sides' lists, and the state and part of the tree it gives.
#[derive(Clone, Debug, PartialEq)]
pub struct Witness {
    pub(crate) claim: Claim,
    pub(crate) continuation: Continuation,
    pub(crate) lists: [Vec<Listed>; 2],
    /// The engine as given (`Engine::witness_encoding`), with its markets apart.
    pub(crate) engine: Vec<u8>,
    /// The markets the witness gives, as `markets` encodes them.
    pub(crate) markets: Arc<[u8]>,
    pub(crate) given: Given,
    pub(crate) part: Part,
}

/// What a witness gives beside the engine's encoding. It gives the committed size of each set, which stands for the
/// members that the witness leaves out. It gives the pending markouts at their indices and the markets whose
/// trailing-stop peaks it gives. It also gives the weight that a period close's allocation unit reads, the parts of the
/// touched accounts' trees the unit reads, and the exit terms. It states what it leaves out of each account that it
/// gives in part, and the notes' market leaf's mark. It also names the markets whose bounds it leaves out, and the
/// parts with leaves of their own that it leaves out.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Given {
    pub(crate) sets: SetCounts,
    pub(crate) markouts: Vec<(u64, Markout)>,
    pub(crate) peaks: BTreeSet<MarketId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) weight: Option<weight::GivenWeight>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) filled: Option<filled::GivenFilled>,
    /// In protocol version `V119` and later, the exit terms that the claim's root holds, whose totals the step moves
    /// (`terms`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) terms: Option<ExitTerms>,
    /// What the witness leaves out of each account it gives in part (`entries`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) entries: std::collections::BTreeMap<AccountId, entries::LeftEntries>,
    /// The notes' market leaf's mark, which house NAV over every market sets: a step whose unit leaves what a note's
    /// value reads as it was marks the leaf at it (`Engine::note_value_inputs`), and the check binds it to the root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) notes_mark: Option<crate::Fixed>,
    /// The markets whose bounds, each a leaf of its own, the witness leaves out, which the part proves the root holds,
    /// so the count of those leaves the remaining state commits binds every other (`OperatorBounds::left_out`).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) bounds_left: BTreeSet<MarketId>,
    /// In protocol version `V123` and later, the parts with leaves of their own that the witness leaves out
    /// (`merkle::Lodging`).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) lodged_left: BTreeSet<Lodging>,
}

/// What a witness encodes before the engine and the part.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    claim: Claim,
    continuation: Continuation,
    lists: [Vec<Listed>; 2],
    given: Given,
}

/// What a step gives: the claim after its unit, the continuation it hashes, each side's weight and what the unit did.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub claim: Claim,
    pub continuation: Continuation,
    pub weights: [u64; 2],
    pub report: UnitReport,
}

/// Why a step refused its witness.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum WitnessError {
    #[error("the witness does not decode: {0}")]
    Malformed(String),
    #[error("the continuation does not hash to the claim's")]
    Continuation,
    #[error("the state is under protocol {0}, which a step does not prove")]
    Version(String),
    #[error("the witness's part of the tree does not give the claim's root")]
    Root,
    #[error("the leaf at {0} the witness gives is not the root's")]
    LeafMismatch(B256),
    #[error("the witness's part of the tree does not decide key {0}")]
    Undecided(B256),
    #[error("the root holds a leaf at {0} that the witness leaves out")]
    Omitted(B256),
    #[error("account {0:?} is read or given but no list names it or its family")]
    Unlisted(AccountId),
    #[error("a unit read {collection} by {mode}, which its kind's classes do not allow")]
    Unclassed { collection: String, mode: String },
    #[error("a unit read the size of {0}, which the root does not commit")]
    Uncounted(String),
    #[error("a unit read every entry of {0}, which the witness gives only some of")]
    Incomplete(String),
    #[error("a unit changed the leaf at {0}, which the witness's part of the tree does not reach")]
    Unwritable(B256),
    #[error("a unit moved pending markout {0}, which the witness leaves out")]
    MarkoutMoved(u64),
    #[error("a unit changed custody state in a protocol version up to V118, whose exit terms read every receipt")]
    Custody,
    #[error("a unit of an activation's walk, which counts or moves what no root before it bounds")]
    Activation,
    #[error("the weight the witness gives is not the period close's at its place")]
    Weight,
    #[error(
        "a part of the touched accounts' trees the witness gives does not hash to the root the continuation commits"
    )]
    Filled,
    #[error(transparent)]
    Step(#[from] StepError),
}

impl From<SequenceError> for WitnessError {
    fn from(e: SequenceError) -> Self {
        WitnessError::Step(StepError::Sequence(e))
    }
}

impl Witness {
    /// The witness as bytes: its header's JSON, the engine's encoding, its markets (`markets`) and the part, each but
    /// the last after its length as a little-endian `u64`.
    pub fn encode(&self) -> Vec<u8> {
        let header = Header {
            claim: self.claim,
            continuation: self.continuation.clone(),
            lists: self.lists.clone(),
            given: self.given.clone(),
        };
        // Every field is a map, list, string or integer.
        let header = serde_json::to_vec(&header).expect("a witness's header encodes");
        let mut out = Vec::with_capacity(header.len() + self.engine.len() + self.markets.len() + 1024);
        for part in [&header[..], &self.engine, &self.markets] {
            out.extend_from_slice(&(part.len() as u64).to_le_bytes());
            out.extend_from_slice(part);
        }
        self.part.encode(&mut out);
        out
    }

    /// A witness from its encoding.
    /// Error cases:
    /// - bytes that are not a witness's encoding, or that run past it
    pub fn decode(bytes: &[u8]) -> Result<Self, WitnessError> {
        let mut at = 0;
        let mut chunk = || -> Result<&[u8], WitnessError> {
            let len = bytes.get(at..at + 8).ok_or_else(|| WitnessError::Malformed("a length".into()))?;
            let len = usize::try_from(u64::from_le_bytes(len.try_into().expect("eight bytes")))
                .map_err(|_| WitnessError::Malformed("a length".into()))?;
            let start = at + 8;
            let part =
                bytes.get(start..start.saturating_add(len)).ok_or_else(|| WitnessError::Malformed("a part".into()))?;
            at = start + len;
            Ok(part)
        };
        let header: Header = serde_json::from_slice(chunk()?).map_err(|e| WitnessError::Malformed(e.to_string()))?;
        let engine = chunk()?.to_vec();
        let markets = Arc::from(chunk()?);
        let mut cursor = at;
        let part = Part::decode(bytes, &mut cursor).ok_or_else(|| WitnessError::Malformed("the part".into()))?;
        if cursor != bytes.len() {
            return Err(WitnessError::Malformed("bytes past the part".into()));
        }
        let Header { claim, continuation, lists, given } = header;
        Ok(Witness { claim, continuation, lists, engine, markets, given, part })
    }

    /// The claim the step starts from.
    pub fn claim(&self) -> Claim {
        self.claim
    }

    /// The two sides' lists.
    pub fn lists(&self) -> &[Vec<Listed>; 2] {
        &self.lists
    }

    /// The witness's part of the state tree.
    pub fn part(&self) -> &Part {
        &self.part
    }

    /// Returns the parts with leaves of their own that the witness leaves out (`merkle::Lodging`).
    pub fn lodged_left(&self) -> &BTreeSet<Lodging> {
        &self.given.lodged_left
    }

    /// Returns the markets whose bounds the witness leaves out. The witness also leaves out each such market's pending
    /// listing notice.
    pub fn bounds_left(&self) -> &BTreeSet<MarketId> {
        &self.given.bounds_left
    }

    /// Runs one unit of the command `input` holds from the witness's claim, on the state it gives, and gives the claim
    /// after it with each side's weight. From `V120` a unit that returns to a restore point (`machine::horizon`) runs on
    /// the state at that point, which its witness gives against the root the continuation holds for it.
    /// Error cases:
    /// - the witness does not decode, does not give the claim's root, or the restore point's for a unit that returns
    ///   to one, or leaves out what its lists or the unit need
    /// - a unit of an activation's walks, or under a version before `V116`
    /// - a unit read that the kind of leaf it reads does not allow, or whose answer the witness does not decide
    /// - in protocol version `V119` and later, exit terms that the witness does not give or that the part does not
    ///   hold (`terms`)
    /// - a changed pending or held deposit whose receipt the witness does not prove present or absent
    /// - in `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` and later, a changed receipt at whose reference the witness does
    ///   not prove the held or the pending deposit present or absent
    /// - in protocol versions up to `V118`, a unit that changes custody state or the finalised frontier, or that starts
    ///   the custody indexes
    /// - a part of the touched accounts' trees that does not hash to the root the continuation commits for its set
    /// - as `Engine::step`
    pub fn step(self, input: &CommandInput) -> Result<Outcome, WitnessError> {
        self.step_under(input, Horizon::RELEASE)
    }

    /// Checks the witness's state as `step` does before it runs a unit: the state one the step takes, its part and
    /// every leaf it encodes proven against the claim's root, for the lists it holds; for a statement that runs no
    /// unit, as a malformed command's.
    /// Error cases:
    /// - the continuation does not hash to the claim's, or the state is not one `step` takes (`state::sparse_engine`,
    ///   `state::check`, `terms::TermsBefore::proven`)
    pub(crate) fn check_state(&self) -> Result<(), WitnessError> {
        if self.continuation.hash() != self.claim.continuation {
            return Err(WitnessError::Continuation);
        }
        let (engine, markets) = state::sparse_engine(&self.engine, &self.markets, &self.given)?;
        state::check(&engine, markets, self, self.claim.root)?;
        terms::TermsBefore::proven(self.given.terms.as_ref(), &self.part, &engine).map(drop)
    }

    /// `step` under `horizon`: the release's, or a test's that its builder's engine runs to.
    pub(crate) fn step_under(self, input: &CommandInput, horizon: Horizon) -> Result<Outcome, WitnessError> {
        self.step_probed(input, horizon, None)
    }

    /// Runs the unit in the same way as `step_under`. With `probe`, runs a witness builder's trial instead
    /// (`Builder::prove`). A trial's witness gives every account whole, and `probe` records each read that would end a
    /// step whose witness gave the account in part.
    pub(crate) fn step_probed(
        self,
        input: &CommandInput,
        horizon: Horizon,
        probe: Option<&crate::account::Probe>,
    ) -> Result<Outcome, WitnessError> {
        if self.continuation.hash() != self.claim.continuation {
            return Err(WitnessError::Continuation);
        }
        let (mut engine, markets) = state::sparse_engine(&self.engine, &self.markets, &self.given)?;
        engine.horizon = horizon;
        engine.emission_weights = weight::GivenWeight::proven(self.given.weight.as_ref(), &self.continuation)?;
        engine.filled_accounts = filled::GivenFilled::proven(
            self.given.filled.as_ref(),
            &self.continuation,
            horizon,
            self.claim.root,
            input,
        )?;
        // A unit that returns to a restore point stands on the state there, at the root the continuation holds for it.
        let returns = self.continuation.next_return(horizon, self.claim.root, input);
        // Nothing the root committed before the walk bounds an account's orders or markouts, so no witness shows the
        // ones it gives are all there are; an activation from before `V114` moves collections into leaves first, and
        // `V119`'s builds the custody indexes from every receipt after them. `V118`'s snapshot split, which runs before
        // the build when one activation crosses both, is proven as it is alone.
        let building = engine.custody_build_pending() && engine.snapshot_split.is_none();
        if engine.counts_walk.is_some() || engine.relayout.is_some() || building {
            return Err(WitnessError::Activation);
        }
        let checked = state::check(&engine, markets, &self, returns.unwrap_or(self.claim.root))?;
        if let Some(probe) = probe {
            entries::probe(&mut engine, probe);
        }
        // The derived indexes read the specs of markets that rest orders, which the check has proven. The level index
        // is built once a unit reads a level (`Engine::ensure_level_index`).
        engine.build_indexes_but_levels();
        let (frontier, indexed) = (engine.custody_checkpoint, engine.custody_indexes.is_some());
        let terms = terms::TermsBefore::proven(self.given.terms.as_ref(), &self.part, &engine)?;
        let standing = Standing { root: Some(self.claim.root), at_point: returns.is_some() };
        let note_value = engine.note_value_inputs();
        let (continuation, report) = engine.step_at(self.continuation, input, standing)?;
        let notes_mark = self.given.notes_mark.filter(|_| engine.note_value_inputs() == note_value);
        // In protocol versions up to `V118` the exit terms' cursor and gaps are rebuilt from every receipt at each
        // root, which no witness gives. `V119`'s activation starts the committed custody indexes, which the step writes
        // the exit terms from.
        if !indexed && (engine.custody_checkpoint != frontier || engine.custody_indexes.is_some()) {
            return Err(WitnessError::Custody);
        }
        reads::check(&engine, &report.reads.reads, &checked, &self.part)?;
        let changes = engine
            .witness_changes(|account| checked.closure.contains(&account), terms.as_ref(), notes_mark)
            .map_err(state::unwritten)?;
        // A changed pending or held deposit's leaf depends on whether its receipt is recorded. In
        // `ProtocolVersion::DEPOSIT_RECEIPTS_FROM` and later, the root also writes again the leaf of a held or pending
        // deposit at a changed receipt's reference. The witness must prove each of those leaves present or absent.
        for key in changes.to_decide {
            state::decided(&self.part, &checked.leaves, key)?;
        }
        let mut part = self.part;
        let mut written = Vec::with_capacity(changes.writes.len());
        for (key, value) in changes.writes {
            part.write(&key, value).map_err(|OffPath(key)| WitnessError::Unwritable(key))?;
            written.push(key);
        }
        written.sort_unstable();
        written.dedup();
        let claim = Claim { root: part.rehash(&checked.hashes, &written), continuation: continuation.hash() };
        Ok(Outcome { claim, continuation, weights: checked.weights, report })
    }
}
