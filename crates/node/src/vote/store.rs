//! What the voter keeps under `<data_dir>/vote/`, held by one voter at a time and bound to one vote contract on one
//! chain: each challenge's decision with the salt its commitment hides it under, the challenge it was made for and the
//! checked copy it was read from, written and synced before the commitment is sent, so a restart reveals what it
//! committed and never commits another answer; a record left for another challenge at its id by a reorganisation, or
//! read from a copy since replaced, set aside, used only to reveal a commitment it hides; the challenges it still
//! follows, the next one to read and each commitment's reveal deadline; and the asset-class catalog of the copy
//! (`copy::Catalog`). A store kept for another contract or chain is refused, as its ids name that contract's
//! challenges and its records hold commitments only that contract reveals.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use alloy::primitives::{Address, B256};
use anyhow::{Context, bail};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::vote::chain::{Challenge, Opening, Terms};
use crate::vote::copy::{Catalog, Generation};
use crate::vote::decide::{Decision, Named};

const LOCK: &str = "lock";
const STATE: &str = "state.json";
const CATALOG: &str = "catalog.json";
const CHALLENGES: &str = "challenges";

/// The voter's record of one challenge.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub decision: Decision,
    /// The challenge's opening the decision was made for, beside the quote the decision names.
    pub opened: Opened,
    /// The salt the commitment hides the answer under, secret until the reveal.
    pub salt: B256,
    /// The chain refused the commitment, as for no weight at the snapshot or a closed window: it is not sent again.
    #[serde(default)]
    pub refused: bool,
    /// The vote the record is of: none in a record kept before records named it.
    #[serde(default)]
    pub deployment: Option<Deployment>,
    /// The checked copy the decision was read from; none for one read from no copy, or kept before records named it.
    #[serde(default)]
    pub copy: Option<Generation>,
}

/// The vote contract the voter follows, the chain it is on, and the staking account it votes for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Deployment {
    pub chain_id: u64,
    pub contract: Address,
    /// None in a store kept before it named its account, which the first open under an account then names.
    #[serde(default)]
    pub account: Option<Address>,
}

/// What, beside the quote it names, identifies a challenge: who opened it, the checkpoint it holds, its subject and when
/// its commitments close. A reorganisation can put another challenge at an id; it differs in one of these or the quote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Opened {
    pub challenger: Address,
    pub checkpoint_seq: u64,
    pub subject: B256,
    pub commit_ends: u64,
}

/// The challenges the voter follows, the next id it has not read, and the vote they are of.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct State {
    pub next: u64,
    pub tracked: BTreeSet<u64>,
    /// None in a state kept before states named it.
    #[serde(default)]
    pub deployment: Option<Deployment>,
    /// Each commitment the voter has landed and not yet revealed, by challenge.
    #[serde(default)]
    pub unrevealed: BTreeMap<u64, Unrevealed>,
}

/// A commitment's reveal deadline, and the time from which `vote_unrevealed` pages while it is unrevealed: the last
/// quarter of its reveal window, in seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Unrevealed {
    pub ends: u64,
    pub pages_from: u64,
}

/// The store, locked for this voter's life.
pub(crate) struct Store {
    dir: PathBuf,
    _lock: File,
    records: BTreeMap<u64, Record>,
}

impl Opened {
    /// What identifies the challenge `opening` opened.
    pub(crate) fn of(opening: &Opening) -> Self {
        Self {
            challenger: opening.challenger,
            checkpoint_seq: opening.checkpointSeq,
            subject: opening.subject,
            commit_ends: opening.commitEnds,
        }
    }
}

impl Unrevealed {
    /// The deadline of a commitment in the challenge `opening` opened, under the vote's `terms`.
    pub(crate) fn of(opening: &Opening, terms: &Terms) -> Self {
        Self { ends: opening.revealEnds, pages_from: opening.revealEnds.saturating_sub(terms.reveal / 4) }
    }
}

impl Record {
    /// Whether the record was made for `challenge`: the quote it names and its opening both the same.
    pub(crate) fn made_for(&self, challenge: &Challenge) -> bool {
        self.decision.quote == Named::of(&challenge.quote) && self.opened == Opened::of(&challenge.opening)
    }
}

impl Default for State {
    /// Before the first challenge: ids run from 1.
    fn default() -> Self {
        Self { next: 1, tracked: BTreeSet::new(), deployment: None, unrevealed: BTreeMap::new() }
    }
}

impl Store {
    /// Opens the store in `dir`, taking its lock, and reads every record.
    /// Error cases:
    /// - the directory cannot be created, another voter holds the lock, or a record cannot be read or parsed
    pub(crate) fn open(dir: &Path) -> anyhow::Result<Self> {
        let records_dir = dir.join(CHALLENGES);
        std::fs::create_dir_all(&records_dir).with_context(|| format!("creating {}", records_dir.display()))?;
        let lock = File::create(dir.join(LOCK)).with_context(|| format!("creating {}", dir.join(LOCK).display()))?;
        if lock.try_lock().is_err() {
            bail!("another voter holds {}: one voter runs over a data directory", dir.display());
        }
        let mut records = BTreeMap::new();
        for item in std::fs::read_dir(&records_dir).with_context(|| format!("listing {}", records_dir.display()))? {
            let path = item.with_context(|| format!("listing {}", records_dir.display()))?.path();
            let Some(id) = record_id(&path) else { continue };
            let record = read_json(&path)?.with_context(|| format!("{} vanished", path.display()))?;
            records.insert(id, record);
        }
        Ok(Self { dir: dir.to_owned(), _lock: lock, records })
    }

    /// Challenge `id`'s record, if the voter decided it.
    pub(crate) fn record(&self, id: u64) -> Option<&Record> {
        self.records.get(&id)
    }

    /// Keeps `record` for challenge `id`, written and synced before it returns.
    /// Error cases:
    /// - the record cannot be written, synced or renamed into place
    pub(crate) fn put(&mut self, id: u64, record: Record) -> anyhow::Result<()> {
        write_synced(&self.dir.join(CHALLENGES).join(format!("{id}.json")), &serde_json::to_vec_pretty(&record)?)?;
        self.records.insert(id, record);
        Ok(())
    }

    /// Sets challenge `id`'s record aside, as one made for another challenge at the id: it is kept, under a name no
    /// open reads as a record, and the id holds no record until the next `put`.
    /// Error cases:
    /// - the record cannot be renamed, or the directory cannot be synced
    pub(crate) fn set_aside(&mut self, id: u64) -> anyhow::Result<()> {
        let dir = self.dir.join(CHALLENGES);
        let aside = (1..)
            .map(|n| dir.join(format!("{id}.aside-{n}.json")))
            .find(|path| !path.exists())
            .context("a free name to set the record aside under")?;
        let record = dir.join(format!("{id}.json"));
        std::fs::rename(&record, &aside).with_context(|| format!("setting {} aside", record.display()))?;
        File::open(&dir).and_then(|dir| dir.sync_all()).with_context(|| format!("syncing {}", dir.display()))?;
        self.records.remove(&id);
        Ok(())
    }

    /// The followed challenges and the next id, as last kept for `deployment`, which the state then names.
    /// Error cases:
    /// - the file cannot be read or parsed, or it or a record was kept for another vote contract or chain
    pub(crate) fn state(&self, deployment: Deployment) -> anyhow::Result<State> {
        let mut state: State = read_json(&self.dir.join(STATE))?.unwrap_or_default();
        let mut kept = state.deployment.into_iter().chain(self.records.values().filter_map(|record| record.deployment));
        let account = kept.find(|kept| kept.account.is_some_and(|account| Some(account) != deployment.account));
        if let (Some(other), Some(account)) = (account, deployment.account) {
            bail!(
                "the voter's store {} is of staking account {}, not {account}: its records hold commitments only \
                 that account reveals, and a restart under another key would drop the deadlines of the ones it has \
                 not revealed; run the voter for that account until its commitments are revealed, then move the \
                 store aside",
                self.dir.display(),
                other.account.unwrap_or_default()
            );
        }
        let mut kept = state.deployment.into_iter().chain(self.records.values().filter_map(|record| record.deployment));
        if let Some(other) =
            kept.find(|kept| (kept.chain_id, kept.contract) != (deployment.chain_id, deployment.contract))
        {
            bail!(
                "the voter's store {} is of vote contract {} on chain {}, not {} on chain {}: its ids name that \
                 contract's challenges and its records hold commitments only that contract reveals; run the voter \
                 for it until its challenges need nothing more, then move the store aside",
                self.dir.display(),
                other.contract,
                other.chain_id,
                deployment.contract,
                deployment.chain_id
            );
        }
        state.deployment = Some(deployment);
        Ok(state)
    }

    /// The records of challenge `id` set aside (`set_aside`).
    /// Error cases:
    /// - the directory cannot be listed, or a record read or parsed
    pub(crate) fn aside(&self, id: u64) -> anyhow::Result<Vec<Record>> {
        let dir = self.dir.join(CHALLENGES);
        let prefix = format!("{id}.aside-");
        let mut records = Vec::new();
        for item in std::fs::read_dir(&dir).with_context(|| format!("listing {}", dir.display()))? {
            let path = item.with_context(|| format!("listing {}", dir.display()))?.path();
            let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
            if name.starts_with(&prefix) && name.ends_with(".json") {
                records.extend(read_json::<Record>(&path)?);
            }
        }
        Ok(records)
    }

    /// Keeps `state`.
    /// Error cases:
    /// - the file cannot be written
    pub(crate) fn save_state(&self, state: &State) -> anyhow::Result<()> {
        write_synced(&self.dir.join(STATE), &serde_json::to_vec(state)?)
    }

    /// The catalog as last kept; an empty one when none was, or when the kept one does not parse, which a scan of
    /// the whole copy rebuilds.
    pub(crate) fn catalog(&self) -> Catalog {
        read_json(&self.dir.join(CATALOG))
            .unwrap_or_else(|e| {
                warn!("the asset-class catalog is rebuilt from the copy: {e:#}");
                None
            })
            .unwrap_or_default()
    }

    /// Keeps `catalog`.
    /// Error cases:
    /// - the file cannot be written
    pub(crate) fn save_catalog(&self, catalog: &Catalog) -> anyhow::Result<()> {
        write_synced(&self.dir.join(CATALOG), &serde_json::to_vec(catalog)?)
    }
}

/// Challenge `id`'s record in the store at `dir`, as `engine vote --show` prints it: its decision, and whether the
/// chain refused its commitment. The salt stays out until the reveal has no use for it.
/// Error cases:
/// - the voter keeps no record of the challenge, or it cannot be read
pub(crate) fn show(dir: &Path, id: u64) -> anyhow::Result<String> {
    let path = dir.join(CHALLENGES).join(format!("{id}.json"));
    let record: Record = read_json(&path)?.with_context(|| format!("the voter keeps no record of challenge {id}"))?;
    let shown = serde_json::json!({ "decision": record.decision, "refused": record.refused });
    Ok(serde_json::to_string_pretty(&shown)?)
}

/// The challenge id a record's file name stands for.
fn record_id(path: &Path) -> Option<u64> {
    let name = path.file_name()?.to_str()?.strip_suffix(".json")?;
    let id: u64 = name.parse().ok()?;
    (id.to_string() == name).then_some(id)
}

/// The value the JSON file at `path` holds; none when there is no file.
/// Error cases:
/// - the file cannot be read or does not parse
fn read_json<T: DeserializeOwned>(path: &Path) -> anyhow::Result<Option<T>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Replaces the file at `path` with `bytes`, whole or not at all, readable by its owner alone, synced with its
/// directory before it returns.
/// Error cases:
/// - the file cannot be written, synced or renamed, or the directory cannot be synced
fn write_synced(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let temporary = path.with_extension("tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)
        .with_context(|| format!("creating {}", temporary.display()))?;
    file.write_all(bytes).with_context(|| format!("writing {}", temporary.display()))?;
    file.sync_all().with_context(|| format!("syncing {}", temporary.display()))?;
    std::fs::rename(&temporary, path).with_context(|| format!("replacing {}", path.display()))?;
    let dir = path.parent().context("a stored file has a directory")?;
    File::open(dir).and_then(|dir| dir.sync_all()).with_context(|| format!("syncing {}", dir.display()))
}
