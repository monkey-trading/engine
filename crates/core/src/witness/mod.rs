//! A micro-step's complete witness, from `V116`: what a step of a disputed command takes besides the claim it starts
//! from, and the step that checks it and runs one unit (`Engine::step`) on the state it gives.
//!
//! Each side of a dispute lists the addresses, and the keys of other walked sets, the step reads. The witness gives
//! the state of their union: every address closed over its family, the owner from its sub-account leaf and the owner's
//! sub-accounts derived from the factory, each with every leaf keyed by it given or proven absent, and its orders,
//! markouts and bets complete against its count leaf (`merkle::counts`); every committed market's leaves; the
//! remaining-state leaf, whose committed sizes stand for the members of each set the witness leaves out
//! (`merkle::SetCounts`); in protocol version `V123` and later, each of the largest parts of the remaining state that
//! the unit reads, each in a leaf of its own (`merkle::Lodging`), the others left out so that a read of one ends the
//! step (`Missing::Lodged`); every holder of each corporate action whose holders the unit reads as a group, against the
//! count the action's leaf holds, and each holding a walk of them reaches (`corporate::holdings`); the weight a MONKEY
//! period close's allocation unit takes, proven against the accumulator its continuation holds (`weight`); the parts
//! of the trees of the accounts a command's fills touched that the unit reads, proven against the roots its
//! continuation holds (`filled`); and each other entry the unit reads. In protocol version `V119` and later the
//! witness also gives the exit terms, whose totals the step moves by what the unit changed (`terms`). Its part of the
//! state tree (`Part`) proves all of it against the claim's root, and takes each subtree off its paths by its two
//! children's hashes.
//!
//! The step checks the witness, runs the unit on it with every read recorded but those a check makes of entries the
//! witness gives whole for another reason (`Engine::unrecorded`: a multi-order's matched markouts, its account's own),
//! checks each read against the classes of the kind of leaf it reads (`classes`), writes what the unit changed into the part, and gives the claim after it with
//! each side's weight: how many addresses its list names once closed over families, and how many other keys. A step
//! from a witness that lacks what a unit reads is refused: by an error, or for an entry the unit reads in place, a
//! trailing-stop peak, a pending markout or an account a command's fills touched, by a panic whose payload names it
//! (`Missing`). From `V120` a unit that
//! returns to a restore point (`machine::horizon`) runs on the state at that point, which its witness proves against
//! the root the continuation holds for it.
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
const COLLECTIONS: [&str; 27] = [
    "accounts",
    "credited_refs",
    "staking_refs",
    "request_nonces",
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
    /// Every market, as `markets` gives them.
    pub(crate) markets: Arc<[u8]>,
    pub(crate) given: Given,
    pub(crate) part: Part,
}

/// What a witness gives beside the engine's encoding. It gives the committed size of each set, which stands for the
/// members that the witness leaves out. It gives the pending markouts at their indices and the markets whose
/// trailing-stop peaks it gives. It also gives the weight that a period close's allocation unit reads, the parts of the
/// touched accounts' trees the unit reads, the exit terms, and the parts with leaves of their own that it leaves out.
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

    /// The witness with the entry at `path` in its engine's encoding left out: a map's entry by its key, or a set's
    /// value, below the engine's fields, as `["accounts", "0x…", "orders", "7"]`; or with the market `["markets", id]`
    /// or the pending markout `["markouts", index]` left out. For the tests that drop each member of a set a unit reads.
    #[doc(hidden)]
    pub fn without(&self, path: &[&str]) -> Option<Witness> {
        let mut witness = self.clone();
        if let ["markouts", index] = path {
            let index: u64 = index.parse().ok()?;
            let at = witness.given.markouts.iter().position(|(held, _)| *held == index)?;
            witness.given.markouts.remove(at);
            return Some(witness);
        }
        if let ["markets", id] = path {
            witness.markets = markets::without(&witness.markets, id.parse().ok()?)?.into();
            return Some(witness);
        }
        let mut engine: serde_json::Value = serde_json::from_slice(&witness.engine).ok()?;
        let (last, parents) = path.split_last()?;
        let parent = parents.iter().try_fold(&mut engine, |node, step| node.get_mut(*step))?;
        let removed = match parent {
            serde_json::Value::Object(map) => map.remove(*last).is_some(),
            serde_json::Value::Array(values) => {
                let before = values.len();
                values.retain(|value| value.as_str() != Some(*last));
                values.len() < before
            }
            _ => false,
        };
        removed.then(|| {
            witness.engine = serde_json::to_vec(&engine).expect("a value encodes");
            witness
        })
    }

    /// Returns the witness with its engine's encoding changed by `change` and its set of parts left out replaced by
    /// `left`, or `None` when the encoding does not decode as JSON. The tests that forge a part use it.
    #[doc(hidden)]
    pub fn forged(&self, change: impl FnOnce(&mut serde_json::Value), left: BTreeSet<Lodging>) -> Option<Witness> {
        let mut engine: serde_json::Value = serde_json::from_slice(&self.engine).ok()?;
        change(&mut engine);
        let mut witness = self.clone();
        witness.engine = serde_json::to_vec(&engine).expect("a value encodes");
        witness.given.lodged_left = left;
        Some(witness)
    }

    /// The witness with the market `id` it gives changed by `change`, its leaf's fields and JSON written from the market
    /// as changed and its peaks given while they hold a record price, or `None` when it gives no such market or its
    /// markets do not decode. For the tests that forge a market.
    #[doc(hidden)]
    pub fn with_market(&self, id: MarketId, change: impl FnOnce(&mut crate::engine::MarketState)) -> Option<Witness> {
        let version = serde_json::from_slice::<serde_json::Value>(&self.engine).ok()?["protocol_version"].clone();
        let version = serde_json::from_value(version).ok()?;
        let mut given = markets::decode(&self.markets).ok()?.markets;
        change(given.get_mut(&id)?);
        let peaks = given.iter().filter(|(_, market)| !market.trail_peaks.is_empty_of_prices()).map(|(id, _)| *id);
        let mut witness = self.clone();
        witness.markets = markets::encode_markets(&given, version, &peaks.collect()).into();
        Some(witness)
    }

    /// The witness with the exit terms it gives changed by `change`. For the tests that forge them.
    #[doc(hidden)]
    pub fn with_terms(&self, change: impl FnOnce(&mut Option<ExitTerms>)) -> Witness {
        let mut witness = self.clone();
        change(&mut witness.given.terms);
        witness
    }

    /// The paths of the entries of the witness's engine below its keyed collections, and of its markets and pending
    /// markouts, as `without` takes them.
    #[doc(hidden)]
    pub fn members(&self) -> Vec<Vec<String>> {
        let Ok(engine) = serde_json::from_slice::<serde_json::Value>(&self.engine) else { return Vec::new() };
        let mut paths: Vec<Vec<String>> = Vec::new();
        let mut under = |path: Vec<String>, node: &serde_json::Value| match node {
            serde_json::Value::Object(map) => {
                paths.extend(map.keys().map(|key| path.iter().cloned().chain([key.clone()]).collect()))
            }
            serde_json::Value::Array(values) => paths.extend(
                values
                    .iter()
                    .filter_map(|value| value.as_str())
                    .map(|value| path.iter().cloned().chain([value.to_owned()]).collect()),
            ),
            _ => {}
        };
        for collection in COLLECTIONS {
            if let Some(node) = engine.get(collection) {
                under(vec![collection.to_owned()], node);
            }
        }
        if let Some(accounts) = engine.get("accounts").and_then(|accounts| accounts.as_object()) {
            for (account, acct) in accounts {
                for inner in ["positions", "orders", "levels", "opened_at", "binaries"] {
                    if let Some(node) = acct.get(inner) {
                        under(vec!["accounts".to_owned(), account.clone(), inner.to_owned()], node);
                    }
                }
            }
        }
        // From `V119`, the custody indexes' entries.
        if let Some(custody) = engine.get("custody_indexes") {
            for (path, inner) in
                [(&["custody_indexes"][..], "legacy"), (&["custody_indexes"][..], "tickets")].into_iter().chain(
                    ["pending", "holds", "above", "by_id", "missing", "unheld"]
                        .map(|inner| (&["custody_indexes", "coverage"][..], inner)),
                )
            {
                let node = path[1..].iter().try_fold(custody, |node, step| node.get(*step)).and_then(|n| n.get(inner));
                if let Some(node) = node {
                    under(path.iter().map(|step| (*step).to_owned()).chain([inner.to_owned()]).collect(), node);
                }
            }
        }
        paths.extend(markets::ids(&self.markets).into_iter().map(|id| vec!["markets".to_owned(), id.to_string()]));
        paths.extend(self.given.markouts.iter().map(|(index, _)| vec!["markouts".to_owned(), index.to_string()]));
        paths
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
        // The derived indexes read the specs of markets that rest orders, which the check has proven. The level index
        // is built once a unit reads a level (`Engine::ensure_level_index`).
        engine.build_indexes_but_levels();
        let (frontier, indexed) = (engine.custody_checkpoint, engine.custody_indexes.is_some());
        let terms = terms::TermsBefore::proven(self.given.terms.as_ref(), &self.part, &engine)?;
        let standing = Standing { root: Some(self.claim.root), at_point: returns.is_some() };
        let (continuation, report) = engine.step_at(self.continuation, input, standing)?;
        // In protocol versions up to `V118` the exit terms' cursor and gaps are rebuilt from every receipt at each
        // root, which no witness gives. `V119`'s activation starts the committed custody indexes, which the step writes
        // the exit terms from.
        if !indexed && (engine.custody_checkpoint != frontier || engine.custody_indexes.is_some()) {
            return Err(WitnessError::Custody);
        }
        reads::check(&engine, &report.reads.reads, &checked, &self.part)?;
        let changes = engine
            .witness_changes(|account| checked.closure.contains(&account), terms.as_ref())
            .map_err(state::unwritten)?;
        // A changed pending or held deposit's leaf depends on whether its receipt is recorded, so the witness must
        // prove the receipt present or absent.
        for receipt in changes.receipts {
            state::decided(&self.part, &checked.leaves, receipt)?;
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
