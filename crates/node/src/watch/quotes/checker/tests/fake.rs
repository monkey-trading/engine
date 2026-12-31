//! This module provides the fake `PriceVote`, bond escrow, USDC and vault checkpoint store that the quote check's
//! tests run against.

use alloy::consensus::{Transaction, TxEnvelope};
use alloy::eips::Decodable2718;

use super::*;

/// The fake vote, its escrow, USDC and the vault's checkpoint store.
pub(super) struct Fake {
    /// The current rule set's version and crypto's tolerance.
    pub(super) rules: Mutex<(u64, u16)>,
    /// The current rule set's version at the latest block. When it is `None`, the version at the poll's block applies.
    pub(super) latest_rules: Mutex<Option<u64>>,
    /// The window in seconds and crypto's tolerance in basis points that the rule set gives at the latest block. When
    /// it is `None`, the poll block's terms apply. A reorganisation can put such other terms under the same version.
    pub(super) latest_terms: Mutex<Option<(u32, u16)>>,
    /// The current rule set's version, and its window in seconds and crypto's tolerance in basis points, at the chain's
    /// final block. When either is `None`, the poll block's applies.
    pub(super) final_rules: Mutex<Option<u64>>,
    pub(super) final_terms: Mutex<Option<(u32, u16)>>,
    /// The price bond at the poll's block. `latest_bond` is the bond at the latest block, when that bond differs.
    pub(super) bond: Mutex<u64>,
    pub(super) latest_bond: Mutex<Option<u64>>,
    /// The rule set version and the price bond that apply at the latest block just before the next challenge lands. A
    /// timelock's change, or a lost challenge's settlement that lands first, has that effect.
    pub(super) next_rules: Mutex<Option<u64>>,
    pub(super) next_bond: Mutex<Option<u64>>,
    /// The current rule set's window on either side of a quote's time, in seconds.
    pub(super) window: Mutex<u32>,
    /// The store that the vote names. When it is `None`, the vote names the vault's store.
    pub(super) store: Mutex<Option<Address>>,
    /// Whether the current rule set fails to read.
    pub(super) rules_fail: Mutex<bool>,
    /// The store's checkpoints by seq, each with its epoch and the time, in seconds, from which it is past its window.
    pub(super) checkpoints: Mutex<BTreeMap<u64, (u64, u64)>>,
    /// The root and the prefix that the store holds at a seq. Where none is named, they are `root(seq)` and
    /// `prefix(seq)`. `latest_prefixes` holds the prefix at the latest block, where that prefix differs.
    pub(super) roots: Mutex<BTreeMap<u64, B256>>,
    pub(super) prefixes: Mutex<BTreeMap<u64, B256>>,
    pub(super) latest_prefixes: Mutex<BTreeMap<u64, B256>>,
    /// The subjects that a challenge is open of, each with the challenge's id. `decided` holds the subjects that a vote
    /// decided.
    pub(super) open: Mutex<BTreeMap<B256, u64>>,
    pub(super) decided: Mutex<BTreeSet<B256>>,
    /// The challenges that ended without deciding their quote, by id, each with its subject and status. `ids` counts
    /// the ids given.
    pub(super) ended: Mutex<BTreeMap<u64, (B256, u8)>>,
    pub(super) ids: Mutex<u64>,
    /// Whether no receipt reads. `reverts` says whether each challenge sent is mined and reverts. `refused_on_landing`
    /// holds the challenges that the vote rejected as they landed (`RulesChanged`, `BondAboveMax`). Each named a rule
    /// set that was not current, or a maximum bond below the vote's bond.
    pub(super) receipts_fail: Mutex<bool>,
    pub(super) reverts: Mutex<bool>,
    pub(super) refused_on_landing: Mutex<BTreeSet<B256>>,
    /// The seqs whose next read of the store fails.
    pub(super) fails_once: Mutex<BTreeSet<u64>>,
    /// The stored file to read as each challenge goes out, when one is named. `peeked` holds what each read found.
    pub(super) peek: Mutex<Option<PathBuf>>,
    pub(super) peeked: Mutex<Vec<String>>,
    pub(super) allowance: Mutex<U256>,
    /// Whether the chain rejects every challenge.
    pub(super) refuses: Mutex<bool>,
    /// Whether a challenge sent lands without the chain showing it, in the way that an agreed block behind its landing
    /// shows nothing.
    pub(super) ignores: Mutex<bool>,
    /// Whether every provider fails to answer a broadcast that it takes all the same. `drops` says whether no provider
    /// answers a broadcast and none takes it.
    pub(super) broadcast_fails: Mutex<bool>,
    /// Whether every read of the challenger's mined nonce fails.
    pub(super) nonce_fails: Mutex<bool>,
    pub(super) drops: Mutex<bool>,
    /// Whether the agreed block leaves out the calls sent since this flag was set, in the same way as an agreed block
    /// behind their landing does.
    pub(super) unmined: Mutex<bool>,
    /// Whether the store's next read waits until the read is dropped.
    pub(super) stalls: Mutex<bool>,
    /// The hashes of the transactions sent. `again` counts the broadcasts that sent a known transaction again.
    pub(super) known: Mutex<BTreeSet<B256>>,
    pub(super) again: Mutex<usize>,
    /// The reason with which every provider rejects a broadcast, while one is named.
    pub(super) refuses_broadcast: Mutex<Option<String>>,
    /// Each call sent, given as its target, its nonce and its input.
    pub(super) sent: Mutex<Vec<(Address, u64, Bytes)>>,
    /// The number of calls that the agreed block counts, which are those sent before the poll.
    pub(super) mined: Mutex<u64>,
    /// The account that opened each challenge, by its id.
    pub(super) challengers: Mutex<BTreeMap<u64, Address>>,
    /// The chain's gas price and priority fee. `balance` is the challenger's ether.
    pub(super) fees: Mutex<(u128, u128)>,
    pub(super) balance: Mutex<U256>,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            rules: Mutex::new((1, 15)),
            latest_rules: Mutex::new(None),
            latest_terms: Mutex::new(None),
            final_rules: Mutex::new(None),
            final_terms: Mutex::new(None),
            bond: Mutex::new(BOND),
            latest_bond: Mutex::new(None),
            next_rules: Mutex::new(None),
            next_bond: Mutex::new(None),
            window: Mutex::new(30),
            store: Mutex::new(None),
            rules_fail: Mutex::new(false),
            checkpoints: Mutex::new(BTreeMap::new()),
            roots: Mutex::new(BTreeMap::new()),
            prefixes: Mutex::new(BTreeMap::new()),
            latest_prefixes: Mutex::new(BTreeMap::new()),
            open: Mutex::new(BTreeMap::new()),
            decided: Mutex::new(BTreeSet::new()),
            ended: Mutex::new(BTreeMap::new()),
            ids: Mutex::new(0),
            receipts_fail: Mutex::new(false),
            reverts: Mutex::new(false),
            refused_on_landing: Mutex::new(BTreeSet::new()),
            fails_once: Mutex::new(BTreeSet::new()),
            peek: Mutex::new(None),
            peeked: Mutex::new(Vec::new()),
            allowance: Mutex::new(U256::ZERO),
            refuses: Mutex::new(false),
            ignores: Mutex::new(false),
            broadcast_fails: Mutex::new(false),
            nonce_fails: Mutex::new(false),
            drops: Mutex::new(false),
            unmined: Mutex::new(false),
            stalls: Mutex::new(false),
            known: Mutex::new(BTreeSet::new()),
            again: Mutex::new(0),
            refuses_broadcast: Mutex::new(None),
            sent: Mutex::new(Vec::new()),
            mined: Mutex::new(0),
            challengers: Mutex::new(BTreeMap::new()),
            fees: Mutex::new((10, 1)),
            balance: Mutex::new(U256::from(10).pow(U256::from(18))),
        }
    }
}

impl Fake {
    /// Returns a fake whose store holds a checkpoint at each of `seqs` in epoch 1. Each checkpoint stays in its window
    /// for an hour more.
    pub(super) fn holding(seqs: &[u64]) -> Self {
        let fake = Self::default();
        for seq in seqs {
            fake.checkpoints.lock().unwrap().insert(*seq, (1, NOW + 3_600));
        }
        *fake.allowance.lock().unwrap() = U256::from(BOND) * U256::from(10);
        fake
    }

    /// Mines a new agreed block that counts every call sent so far, unless the agreed block leaves them out
    /// (`unmined`).
    pub(super) fn mine(&self) {
        if !*self.unmined.lock().unwrap() {
            *self.mined.lock().unwrap() = self.sent.lock().unwrap().len() as u64;
        }
    }

    /// Returns the current rule set's version and the price bond at the latest block, where a call lands.
    fn head(&self) -> (u64, u64) {
        let rules = self.latest_rules.lock().unwrap().unwrap_or(self.rules.lock().unwrap().0);
        (rules, self.latest_bond.lock().unwrap().unwrap_or(*self.bond.lock().unwrap()))
    }

    /// Returns whether the vote accepts `call` at the latest block. It does when the call names the current rule set
    /// and pays at least the bond.
    fn guarded(&self, call: &challengeCall) -> bool {
        let (rules, bond) = self.head();
        call.expectedRules == U256::from(rules) && call.maxBond >= U256::from(bond)
    }

    /// Returns the subject of `quote` in `epoch`.
    pub(super) fn subject(epoch: u64, quote: &QuoteName) -> B256 {
        keccak256((epoch, quote.clone()).abi_encode())
    }

    /// Returns the subject of `suspect`'s quote in epoch 1.
    pub(super) fn subject_of(suspect: &Suspect) -> B256 {
        let named = suspect.named();
        let quote = QuoteName {
            seq: named.seq,
            market: named.market,
            source: named.source,
            mid: named.mid,
            ts: named.ts,
            contractCode: named.contract,
        };
        Self::subject(1, &quote)
    }

    /// Returns the challenges sent, each given by the seq of the quote that it names.
    pub(super) fn challenged(&self) -> Vec<u64> {
        let sent = self.sent.lock().unwrap();
        sent.iter()
            .filter_map(|(_, _, input)| challengeCall::abi_decode(input).ok())
            .map(|call| call.quote.seq)
            .collect()
    }

    /// Has a vote decide the open challenge of `suspect`'s quote.
    pub(super) fn decide(&self, suspect: &Suspect) {
        let subject = Self::subject_of(suspect);
        assert!(self.open.lock().unwrap().remove(&subject).is_some(), "a challenge open of the quote");
        self.decided.lock().unwrap().insert(subject);
    }

    /// Opens a challenge of `suspect`'s quote from another account. Returns the challenge's id.
    pub(super) fn open_of(&self, suspect: &Suspect) -> u64 {
        let mut ids = self.ids.lock().unwrap();
        *ids += 1;
        self.open.lock().unwrap().insert(Self::subject_of(suspect), *ids);
        self.challengers.lock().unwrap().insert(*ids, RIVAL);
        *ids
    }

    /// Ends the open challenge of `suspect`'s quote with `status`, without deciding it.
    pub(super) fn end(&self, suspect: &Suspect, status: u8) {
        let subject = Self::subject_of(suspect);
        let id = self.open.lock().unwrap().remove(&subject).expect("a challenge open of the quote");
        self.ended.lock().unwrap().insert(id, (subject, status));
    }

    /// Answers a view of the store at `at`. When `stalls` is set, the read waits until it is dropped.
    pub(super) async fn store_view(&self, at: BlockRef, data: &[u8]) -> anyhow::Result<Bytes> {
        let stalls = std::mem::replace(&mut *self.stalls.lock().unwrap(), false);
        if stalls {
            std::future::pending::<()>().await;
        }
        self.held_view(at, data)
    }

    /// Answers a view of the store at `at`, from the checkpoints that it holds.
    fn held_view(&self, at: BlockRef, data: &[u8]) -> anyhow::Result<Bytes> {
        let checkpoints = self.checkpoints.lock().unwrap();
        let out = if let Ok(call) = hasCheckpointAtCall::abi_decode(data) {
            anyhow::ensure!(!self.fails_once.lock().unwrap().remove(&call.seq), "no quorum on the store's checkpoint");
            checkpoints.contains_key(&call.seq).abi_encode()
        } else if let Ok(call) = parentOfCall::abi_decode(data) {
            let parent = checkpoints.range(..call.seq).next_back().map(|(seq, _)| *seq);
            (parent.is_some(), parent.unwrap_or(0), B256::ZERO).abi_encode_params()
        } else if let Ok(call) = payableFromCall::abi_decode(data) {
            U256::from(checkpoints[&call.seq].1).abi_encode()
        } else if let Ok(call) = checkpointAtCall::abi_decode(data) {
            let seq = call.seq;
            let root = self.roots.lock().unwrap().get(&seq).copied().unwrap_or(root(seq));
            let mut prefix = self.prefixes.lock().unwrap().get(&seq).copied().unwrap_or(prefix(seq));
            if at == LATEST {
                prefix = self.latest_prefixes.lock().unwrap().get(&seq).copied().unwrap_or(prefix);
            }
            stored(checkpoints[&seq].0, (root, prefix)).abi_encode()
        } else {
            anyhow::bail!("an unexpected view of the store")
        };
        Ok(out.into())
    }
}

impl AvailabilityChain for Fake {
    fn vault(&self) -> Address {
        VAULT
    }

    async fn view(&self, at: BlockRef, _: &'static str, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        let (version, crypto) = *self.rules.lock().unwrap();
        let out = if rulesVersionCall::abi_decode(&data).is_ok() {
            anyhow::ensure!(!*self.rules_fail.lock().unwrap(), "no quorum on the rule set");
            let latest = *self.latest_rules.lock().unwrap();
            let last = if at == FINAL { *self.final_rules.lock().unwrap() } else { latest.filter(|_| at == LATEST) };
            U256::from(last.unwrap_or(version)).abi_encode()
        } else if rulesOfCall::abi_decode(&data).is_ok() {
            let terms = (*self.window.lock().unwrap(), crypto);
            let latest = (*self.latest_terms.lock().unwrap()).filter(|_| at == LATEST);
            let last = if at == FINAL { *self.final_terms.lock().unwrap() } else { latest };
            let (window, crypto) = last.unwrap_or(terms);
            RuleSet { window, toleranceBps: [5, 10, 10, 10, 10, 10, 10, crypto] }.abi_encode()
        } else if challengeCountCall::abi_decode(&data).is_ok() {
            U256::from(*self.ids.lock().unwrap()).abi_encode()
        } else if storeCall::abi_decode(&data).is_ok() {
            self.store.lock().unwrap().unwrap_or_else(vault_store).abi_encode()
        } else if escrowCall::abi_decode(&data).is_ok() {
            ESCROW.abi_encode()
        } else if usdcCall::abi_decode(&data).is_ok() {
            USDC.abi_encode()
        } else if bondOfCall::abi_decode(&data).is_ok() {
            let bond = if at == LATEST { self.head().1 } else { *self.bond.lock().unwrap() };
            U256::from(bond).abi_encode()
        } else if allowanceCall::abi_decode(&data).is_ok() {
            self.allowance.lock().unwrap().abi_encode()
        } else if balanceOfCall::abi_decode(&data).is_ok() {
            U256::from(7).abi_encode()
        } else if let Ok(call) = subjectOfCall::abi_decode(&data) {
            Self::subject(call.epoch, &call.quote).abi_encode()
        } else if let Ok(call) = openChallengeCall::abi_decode(&data) {
            U256::from(self.open.lock().unwrap().get(&call.subject).copied().unwrap_or(0)).abi_encode()
        } else if let Ok(call) = challengeOfCall::abi_decode(&data) {
            let id = call.id.to::<u64>();
            let ended = self.ended.lock().unwrap().get(&id).copied();
            let (subject, status) = ended.unwrap_or_default();
            let challenger = self.challengers.lock().unwrap().get(&id).copied().unwrap_or_default();
            challengeOfCall::abi_encode_returns(&Challenge {
                opening: Opening { subject, status, challenger, ..Opening::default() },
                ..Challenge::default()
            })
        } else if let Ok(call) = decidedCall::abi_decode(&data) {
            self.decided.lock().unwrap().contains(&call.subject).abi_encode()
        } else {
            assert_eq!(to, vault_store(), "a view of the vault's store");
            return self.store_view(at, &data).await;
        };
        Ok(out.into())
    }

    async fn published_calls(&self, _: Address, _: u64, _: (u64, u64, u64)) -> anyhow::Result<Vec<Vec<Bytes>>> {
        unreachable!("the quote check reads no publications")
    }

    async fn estimate(&self, _: Address, to: Address, data: Bytes) -> anyhow::Result<Option<u64>> {
        let Ok(call) = challengeCall::abi_decode(&data) else { return Ok(Some(50_000)) };
        assert_eq!(to, VOTE);
        let subject = Self::subject(1, &call.quote);
        let taken = self.open.lock().unwrap().contains_key(&subject) || self.decided.lock().unwrap().contains(&subject);
        let unfunded = *self.allowance.lock().unwrap() < U256::from(self.head().1);
        let refused = *self.refuses.lock().unwrap() || taken || unfunded || !self.guarded(&call);
        Ok((!refused).then_some(300_000))
    }

    async fn nonce(&self, _: BlockRef, _: Address) -> anyhow::Result<u64> {
        anyhow::ensure!(!*self.nonce_fails.lock().unwrap(), "no quorum on the challenger's nonce");
        Ok(*self.mined.lock().unwrap())
    }

    async fn fees(&self) -> anyhow::Result<(u128, u128)> {
        Ok(*self.fees.lock().unwrap())
    }

    async fn send(&self, raw: &Bytes) -> anyhow::Result<()> {
        if let Some(reason) = self.refuses_broadcast.lock().unwrap().clone() {
            return Err(anyhow::Error::new(crate::watch::availability::chain::BroadcastRefused(reason)));
        }
        anyhow::ensure!(!*self.drops.lock().unwrap(), "no provider answered the broadcast, and none took it");
        if !self.known.lock().unwrap().insert(keccak256(raw)) {
            *self.again.lock().unwrap() += 1;
            return Ok(());
        }
        let TxEnvelope::Eip1559(signed) = TxEnvelope::decode_2718(&mut raw.as_ref())? else { anyhow::bail!("1559") };
        let (to, nonce, input) =
            (signed.tx().to.to().copied().expect("a call"), signed.tx().nonce(), signed.tx().input.clone());
        if let Ok(call) = approveCall::abi_decode(&input) {
            *self.allowance.lock().unwrap() = call.amount;
        } else if challengeCall::abi_decode(&input).is_ok()
            && let Some(file) = self.peek.lock().unwrap().as_ref()
        {
            self.peeked.lock().unwrap().push(std::fs::read_to_string(file).unwrap_or_default());
        }
        let guarded = match challengeCall::abi_decode(&input) {
            Ok(call) => {
                if let Some(rules) = self.next_rules.lock().unwrap().take() {
                    *self.latest_rules.lock().unwrap() = Some(rules);
                }
                if let Some(bond) = self.next_bond.lock().unwrap().take() {
                    *self.latest_bond.lock().unwrap() = Some(bond);
                }
                let guarded = self.guarded(&call);
                if !guarded {
                    self.refused_on_landing.lock().unwrap().insert(keccak256(raw));
                }
                guarded
            }
            Err(_) => true,
        };
        if let Ok(call) = challengeCall::abi_decode(&input)
            && guarded
            && !*self.ignores.lock().unwrap()
            && !*self.reverts.lock().unwrap()
        {
            let epoch = self.checkpoints.lock().unwrap()[&call.checkpointSeq].0;
            let mut ids = self.ids.lock().unwrap();
            *ids += 1;
            self.open.lock().unwrap().insert(Self::subject(epoch, &call.quote), *ids);
            // Every challenge the check sends is signed with `KEY`.
            let watcher = Account::from_key(SigningKey::from_slice(&KEY).unwrap(), 31_337).address;
            self.challengers.lock().unwrap().insert(*ids, watcher);
        }
        self.sent.lock().unwrap().push((to, nonce, input));
        anyhow::ensure!(!*self.broadcast_fails.lock().unwrap(), "no provider answered the broadcast in time");
        Ok(())
    }

    async fn landed(&self, hash: B256) -> anyhow::Result<Option<(bool, u64)>> {
        anyhow::ensure!(!*self.receipts_fail.lock().unwrap(), "no provider gives the receipt");
        let reverted = *self.reverts.lock().unwrap() || self.refused_on_landing.lock().unwrap().contains(&hash);
        Ok(self.known.lock().unwrap().contains(&hash).then_some((!reverted, LATEST.number)))
    }
}

impl VoteChain for Fake {
    async fn agreed(&self) -> anyhow::Result<(BlockRef, u64)> {
        Ok((LATEST, NOW))
    }

    async fn finalized(&self) -> anyhow::Result<Option<BlockRef>> {
        Ok(Some(FINAL))
    }

    async fn balance(&self, _: BlockRef, _: Address) -> anyhow::Result<U256> {
        Ok(*self.balance.lock().unwrap())
    }

    async fn committers(&self, _: Address, _: u64, _: (u64, u64, u64)) -> anyhow::Result<Committers> {
        unreachable!("the quote check reads no committers")
    }
}

/// Another account, which challenges a quote first.
pub(super) const RIVAL: Address = Address::repeat_byte(0xaa);

/// The chain's final block, behind the poll's agreed block.
pub(super) const FINAL: BlockRef = BlockRef { number: 0, hash: B256::repeat_byte(0xf) };

/// Returns the address of the vault's checkpoint store.
pub(super) fn vault_store() -> Address {
    crate::checkpoints::store::address(AccountId(VAULT.into()))
}

/// Returns a stored checkpoint of `epoch` at `root` and `prefix`.
fn stored(epoch: u64, (root, prefix): (B256, B256)) -> StoredCheckpoint {
    StoredCheckpoint {
        root,
        prefix,
        inputs: B256::ZERO,
        sealLink: B256::ZERO,
        points: B256::ZERO,
        release: B256::ZERO,
        signer: Address::ZERO,
        epoch,
        position: 0,
        stamp: 0,
        turn: 0,
        generation: 0,
        postedAt: 0,
    }
}
