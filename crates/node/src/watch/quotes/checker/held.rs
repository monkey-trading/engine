//! What becomes of the challenger's kept transactions (`nonces`) at each poll. Those whose nonce the chain has passed
//! are let go, and while any is left nothing new goes out. Every `RESEND_MS` each left is seen to: a gap below the
//! lowest kept nonce that has stood that long, as after a reorganisation undid a transaction let go, is filled with
//! transfers of nothing to the challenger itself; one a receipt shows mined waits for the agreed block to pass it; a
//! challenge waits while the checked copy cannot say whether its quote still stands, and is replaced at its nonce by a
//! transfer of nothing once the quote would not be challenged now: its suspect let go, taken, no longer paged false or
//! covered by its checkpoint, judged under another rule set, held otherwise by the copy, or its rule set or checkpoint
//! no longer held by the latest block or the bond there above what it pays (`challenge::still_holds`); one whose fee
//! cap the chain's gas price has passed is signed again at its nonce at fees an eighth higher, or the chain's where
//! those are higher, while the balance pays, its call unchanged; and the rest are sent again as they are. Each
//! replacement is kept before it goes out. A challenge is counted once, as it went out or, after a broadcast no
//! provider answered, once its own receipt shows it landed or a search finds one the watcher's account opened. While
//! every provider refuses a kept challenge's sends, `watch_quote_challenge_refused` stands for its suspect, untaken,
//! with their reasons; another kept transaction's refusals are logged. Once the hold has lasted `LANDING_FOR`,
//! `watch_quote_challenger_held` stands until the chain passes its nonce.

use alloy::primitives::{Address, B256, Bytes, U256};
use anyhow::Context;
use tracing::{debug, info, warn};

use crate::custody::BlockRef;
use crate::metrics::MarketLabel;
use crate::vote::chain::VoteChain;
use crate::watch::availability::chain::BroadcastRefused;
use crate::watch::prove::account::{Account, Gas};
use crate::watch::quotes::alerts::Refusal;
use crate::watch::quotes::challenge;
use crate::watch::quotes::checker::Checker;
use crate::watch::quotes::checker::Quoted;
use crate::watch::quotes::checker::settle::LANDING_FOR;
use crate::watch::quotes::nonces::{Kind, Signed, Unsaved};

/// The least gas a transfer of nothing is given, a floor under the providers' estimate.
const TRANSFER_GAS: u64 = 21_000;

/// What a kept transaction is sent again as.
enum Next {
    /// Itself, unchanged.
    Same,
    /// Nothing: it may not go out again, and no replacement can be paid for.
    Nothing,
    /// A replacement at its nonce.
    Replaced(Box<Signed>),
}

impl Checker {
    /// Whether a transaction the challenger signed may still hold its nonce at the agreed block `at`, whose time is
    /// `time` in seconds, so nothing new goes out this poll; so too while that cannot be read. Those whose nonce the
    /// chain has passed are let go, each uncounted challenge among them a receipt shows landed counted, and
    /// `watch_quote_challenger_held` is raised while one has held the others back for `LANDING_FOR`.
    /// Error cases:
    /// - the kept transactions cannot be saved (`nonces::Unsaved`)
    pub(super) async fn nonce_held(
        &mut self,
        chain: &impl VoteChain,
        (at, time): (BlockRef, u64),
    ) -> anyhow::Result<bool> {
        let Some(account) = self.challenger.as_ref().map(|account| account.address) else { return Ok(false) };
        if self.nonces.account().is_some_and(|signer| signer != account) && !self.nonces.kept().is_empty() {
            info!(
                signer = ?self.nonces.account(),
                challenger = %account,
                "the transactions another challenger account signed hold back none of this one's"
            );
            self.nonces.release(u64::MAX)?;
        }
        if self.nonces.kept().is_empty() {
            self.alerts.challenger_held(account, None);
            return Ok(false);
        }
        let mined = match chain.nonce(at, account).await {
            Ok(mined) => mined,
            Err(e) => {
                warn!("whether the challenger's transactions hold a nonce cannot be read, so it sends nothing: {e:#}");
                return Ok(true);
            }
        };
        let released = self.nonces.release(mined)?;
        self.nonces.saw_mined(mined, self.clock.now_ms());
        for released in released {
            if !released.counted && receipts(chain, &released.challenges).await.1.is_some() {
                self.metrics.challenges.get_or_create(&MarketLabel { market: released.quote.1 }).inc();
            }
        }
        let kept = self.nonces.kept();
        let since = kept.iter().map(|signed| signed.kept_at).min();
        let lowest = kept.iter().map(|signed| signed.sent.nonce).min();
        let held = since.zip(lowest).map(|(since, nonce)| (nonce, time.saturating_sub(since)));
        self.alerts.challenger_held(account, held.filter(|(_, held_for)| *held_for >= LANDING_FOR));
        Ok(!kept.is_empty())
    }

    /// Sees to the kept transactions at a poll they hold the others back, once its suspects' steps are done, at the
    /// agreed block `at`: each refusal of one's last send raised again for its suspect, and every `RESEND_MS` each sent
    /// again, replaced or not, as the module says.
    /// Error cases:
    /// - a replacement cannot be kept (`nonces::Unsaved`)
    pub(super) async fn tend(&mut self, chain: &impl VoteChain, at: BlockRef) -> anyhow::Result<()> {
        let Some(account) = self.challenger.as_ref().map(|account| account.address) else { return Ok(()) };
        let refusals: Vec<(Kind, Quoted, String)> = self
            .nonces
            .kept()
            .iter()
            .filter_map(|signed| signed.refused.clone().map(|why| (signed.kind, signed.quote.clone(), why)))
            .collect();
        for (kind, quote, why) in refusals {
            self.refused_as_challenge(kind, &quote, why);
        }
        let now_ms = self.clock.now_ms();
        if !self.nonces.due(now_ms) {
            return Ok(());
        }
        for nonce in self.nonces.gap(now_ms).into_iter().flatten() {
            match self.fill(chain, (at, account), nonce).await {
                Err(e) if e.is::<Unsaved>() => return Err(e),
                Err(e) => warn!(nonce, "the challenger's nonce below its kept transactions is not filled: {e:#}"),
                Ok(()) => {}
            }
        }
        for signed in self.nonces.kept().to_vec() {
            match self.tend_one(chain, (at, account), signed).await {
                Err(e) if e.is::<Unsaved>() => return Err(e),
                Err(e) => warn!("the challenger's kept transaction is not seen to this poll: {e:#}"),
                Ok(()) => {}
            }
        }
        Ok(())
    }

    /// Counts the challenge of `quote` a search found, where the challenger's kept transaction for it is not counted
    /// yet: its broadcast went unanswered, and the chain shows it all the same.
    /// Error cases:
    /// - the count cannot be kept (`nonces::Unsaved`)
    pub(super) fn count_found(&mut self, quote: &Quoted) -> anyhow::Result<()> {
        let uncounted = |signed: &&Signed| &signed.quote == quote && !signed.challenges.is_empty() && !signed.counted;
        let Some(hash) = self.nonces.kept().iter().find(uncounted).map(|signed| signed.sent.hash) else {
            return Ok(());
        };
        self.metrics.challenges.get_or_create(&MarketLabel { market: quote.1 }).inc();
        self.nonces.note(hash, |signed| signed.counted = true)
    }

    /// Fills `nonce` of `account`, below every kept transaction, which nothing kept holds, with a transfer of nothing
    /// to the account itself at the chain's fees, kept before it goes out, as the transaction there that a
    /// reorganisation undid is sent by nothing again; the transfer is kept for the transaction it unblocks.
    /// Error cases:
    /// - the fees, a transfer's estimate or the balance cannot be read, or the transfer cannot be kept
    ///   (`nonces::Unsaved`)
    async fn fill(
        &mut self,
        chain: &impl VoteChain,
        (at, account): (BlockRef, Address),
        nonce: u64,
    ) -> anyhow::Result<()> {
        let challenger = self.challenger.as_ref().context("the challenger's account")?;
        let blocked = self.nonces.kept().iter().min_by_key(|signed| signed.sent.nonce).cloned();
        let blocked = blocked.context("no kept transaction above the nonce")?;
        let (price, priority) = chain.fees().await?;
        let estimate = chain.estimate(account, account, Bytes::new()).await?.context("a transfer the chain refuses")?;
        let gas = Gas::at(price, priority, TRANSFER_GAS.max(estimate.saturating_add(estimate / 4)));
        if !pays(chain, (at, account), (gas.max_fee, gas.limit)).await? {
            warn!(nonce, "the challenger's balance pays for no transfer to fill a nonce below its kept transactions");
            return Ok(());
        }
        let sent = challenger.sign(nonce, gas, account, Bytes::new());
        let hash = sent.hash;
        let transfer =
            Signed { sent, kind: Kind::Transfer, challenges: Vec::new(), counted: false, refused: None, ..blocked };
        warn!(
            nonce,
            %hash,
            "a nonce below the challenger's kept transactions that nothing holds is filled with a transfer of nothing"
        );
        self.nonces.keep(account, transfer.clone())?;
        if let Err(e) = chain.send(&transfer.sent.raw).await {
            warn!(nonce, %hash, "the transfer that fills a nonce did not go out: {e:#}");
        }
        Ok(())
    }

    /// Marks the suspect of `quote` refused for `why`, every provider's refusal of the kept transaction of `kind` for
    /// it, where that is a challenge the chain does not show taken: a transfer's or an approval's refusal, or one of a
    /// quote taken, is no refusal of the quote's challenge, and is left to the log and `watch_quote_challenger_held`.
    fn refused_as_challenge(&mut self, kind: Kind, quote: &Quoted, why: String) {
        let Self { suspects, alerts, .. } = self;
        if kind == Kind::Challenge
            && let Some(suspect) = suspects.get_mut(quote)
            && suspect.progress.taken_since.is_none()
        {
            alerts.refused(suspect, Refusal::Broadcast(why));
        }
    }

    /// Sees to the kept transaction `signed` of `account` at the agreed block `at`, as `tend` says.
    /// Error cases:
    /// - a read fails, or the replacement cannot be kept (`nonces::Unsaved`)
    async fn tend_one(
        &mut self,
        chain: &impl VoteChain,
        (at, account): (BlockRef, Address),
        signed: Signed,
    ) -> anyhow::Result<()> {
        let hashes: Vec<B256> =
            std::iter::once(signed.sent.hash).chain(signed.sent.superseded.iter().copied()).collect();
        let (mined, succeeded) = receipts(chain, &hashes).await;
        if succeeded.is_some_and(|hash| signed.challenges.contains(&hash)) && !signed.counted {
            self.metrics.challenges.get_or_create(&MarketLabel { market: signed.quote.1 }).inc();
            self.nonces.note(signed.sent.hash, |kept| kept.counted = true)?;
        }
        // One a receipt shows mined holds its nonce only until the agreed block passes it.
        if mined {
            return Ok(());
        }
        let out = match self.next(chain, (at, account), &signed).await? {
            Next::Nothing => return Ok(()),
            Next::Same => signed.clone(),
            Next::Replaced(replacement) => {
                self.nonces.replace(signed.sent.hash, (*replacement).clone())?;
                *replacement
            }
        };
        let (nonce, hash) = (out.sent.nonce, out.sent.hash);
        info!(nonce, %hash, "the challenger's kept transaction is not mined yet: it is sent again");
        match chain.send(&out.sent.raw).await {
            Ok(()) if out.refused.is_some() => self.nonces.note(hash, |kept| kept.refused = None)?,
            Ok(()) => {}
            Err(e) if e.is::<BroadcastRefused>() => {
                let why = format!("{e:#}");
                warn!(nonce, %hash, "every provider refuses the challenger's kept transaction: {why}");
                self.nonces.note(hash, |kept| kept.refused = Some(why.clone()))?;
                self.refused_as_challenge(out.kind, &out.quote, why);
            }
            Err(e) => warn!(nonce, %hash, "the challenger's kept transaction did not go out again: {e:#}"),
        }
        Ok(())
    }

    /// What the kept transaction `signed` of `account` is sent again as, at the agreed block `at`.
    /// Error cases:
    /// - the fees, the balance, a transfer's estimate or a check of the challenge cannot be read
    async fn next(
        &self,
        chain: &impl VoteChain,
        (at, account): (BlockRef, Address),
        signed: &Signed,
    ) -> anyhow::Result<Next> {
        let challenger = self.challenger.as_ref().context("the challenger's account")?;
        let kept = Account::gas_of(&signed.sent)?;
        let fees = chain.fees().await?;
        let standing = match signed.kind {
            Kind::Challenge => self.standing(chain, signed).await?,
            Kind::Approval | Kind::Transfer => Standing::Stands,
        };
        if matches!(standing, Standing::Waits) {
            debug!(
                nonce = signed.sent.nonce,
                "the challenger's kept challenge waits for the checked copy to say its quote still stands"
            );
            return Ok(Next::Nothing);
        }
        if let Standing::Gone(why) = standing {
            let estimate =
                chain.estimate(account, account, Bytes::new()).await?.context("a transfer the chain refuses")?;
            let limit = TRANSFER_GAS.max(estimate.saturating_add(estimate / 4));
            let (max_fee, priority) = raised(kept, fees, limit);
            if !pays(chain, (at, account), (max_fee, limit)).await? {
                warn!(
                    nonce = signed.sent.nonce,
                    "the challenger's kept challenge no longer stands, {why}, and its balance pays for no transfer in \
                     its place: it is not sent again"
                );
                return Ok(Next::Nothing);
            }
            let mut transfer =
                challenger.sign(signed.sent.nonce, Gas { max_fee, priority, limit }, account, Bytes::new());
            transfer.superseded = signed.sent.superseded.iter().copied().chain([signed.sent.hash]).collect();
            warn!(
                nonce = signed.sent.nonce,
                "the challenger's kept challenge no longer stands, {why}: a transfer of nothing takes its nonce"
            );
            let replaced = Signed { sent: transfer, kind: Kind::Transfer, refused: None, ..signed.clone() };
            return Ok(Next::Replaced(Box::new(replaced)));
        }
        if kept.max_fee >= fees.0 {
            return Ok(Next::Same);
        }
        let (max_fee, priority) = raised(kept, fees, kept.limit);
        if !pays(chain, (at, account), (max_fee, kept.limit)).await? {
            warn!(
                nonce = signed.sent.nonce,
                "the chain's gas price has passed the challenger's kept transaction's fee cap, and its balance pays \
                 for no more: it is sent again as it is"
            );
            return Ok(Next::Same);
        }
        let resigned = challenger.resign(&signed.sent, (max_fee, priority))?;
        let mut challenges = signed.challenges.clone();
        if signed.kind == Kind::Challenge {
            challenges.push(resigned.hash);
        }
        info!(
            nonce = signed.sent.nonce,
            max_fee,
            "the chain's gas price has passed the challenger's kept transaction's fee cap: it is signed again at \
             higher fees"
        );
        Ok(Next::Replaced(Box::new(Signed { sent: resigned, challenges, refused: None, ..signed.clone() })))
    }

    /// Whether the kept challenge `signed` may go out again: only while its suspect would be challenged now, kept,
    /// untaken and paged false, covered by the checkpoint and judged under the rule set that the challenge names, the
    /// checked copy holding its quote under its class, and the latest block holding that rule set and checkpoint and a
    /// price bond no higher than the most the challenge pays, which the vote would refuse it otherwise.
    /// Error cases:
    /// - a read fails
    async fn standing(&self, chain: &impl VoteChain, signed: &Signed) -> anyhow::Result<Standing> {
        let Some(suspect) = self.suspects.get(&signed.quote) else {
            return Ok(Standing::Gone("as its quote is let go".to_owned()));
        };
        let progress = &suspect.progress;
        let gone = if progress.taken_since.is_some() {
            Some("as the chain shows the quote challenged or decided".to_owned())
        } else if !progress.paged {
            Some("as the quote is no longer paged false".to_owned())
        } else if progress.covered != Some(signed.checkpoint) {
            Some(format!("as the checkpoint at {} no longer covers the quote", signed.checkpoint.seq))
        } else if suspect.rules_version != signed.rules {
            Some(format!("as rule set {} judges the quote now", suspect.rules_version))
        } else {
            None
        };
        if let Some(why) = gone {
            return Ok(Standing::Gone(why));
        }
        match self.copy_says(suspect)? {
            None => return Ok(Standing::Waits),
            Some(Err(why)) => return Ok(Standing::Gone(format!("as {why}"))),
            Some(Ok(())) => {}
        }
        let Some(max_bond) = challenge::max_bond_of(&signed.sent) else {
            return Ok(Standing::Gone("as it names no bond".to_owned()));
        };
        let (latest, _) = chain.agreed().await?;
        let named = (signed.checkpoint, signed.rules, max_bond);
        let unheld = challenge::still_holds(chain, latest, self.vote, named).await?;
        Ok(unheld.map_or(Standing::Stands, |unheld| Standing::Gone(unheld.to_string())))
    }
}

/// Whether a kept challenge may go out again (`Checker::standing`).
enum Standing {
    Stands,
    /// Not while the checked copy cannot say.
    Waits,
    /// Never: its quote no longer qualifies, as said.
    Gone(String),
}

/// The fees a replacement of a transaction that paid `kept` gives at gas limit `limit`, given the chain's gas price
/// and priority fee `(price, priority)`: an eighth more than it paid, the least a provider takes as a replacement, or
/// what the chain's take now where that is more.
fn raised(kept: Gas, (price, priority): (u128, u128), limit: u64) -> (u128, u128) {
    let bump = |fee: u128| fee.saturating_add(fee / 8).saturating_add(1);
    let max_fee = Gas::at(price, priority, limit).max_fee.max(bump(kept.max_fee));
    (max_fee, priority.max(bump(kept.priority)).min(max_fee))
}

/// Whether the balance of `account`, voted at `at`, pays `limit` gas at the fee cap `max_fee`.
/// Error cases:
/// - the balance cannot be read
async fn pays(
    chain: &impl VoteChain,
    (at, account): (BlockRef, Address),
    (max_fee, limit): (u128, u64),
) -> anyhow::Result<bool> {
    let balance = chain.balance(at, account).await?;
    Ok(U256::from(max_fee).saturating_mul(U256::from(limit)) <= balance)
}

/// Whether a receipt the providers agree on shows any of `hashes` mined, reverted or not, and the first it shows
/// landed.
async fn receipts(chain: &impl VoteChain, hashes: &[B256]) -> (bool, Option<B256>) {
    let (mut mined, mut succeeded) = (false, None);
    for hash in hashes {
        match chain.landed(*hash).await {
            Ok(Some((true, _))) => {
                mined = true;
                succeeded = succeeded.or(Some(*hash));
            }
            Ok(Some((false, _))) => mined = true,
            Ok(None) | Err(_) => {}
        }
    }
    (mined, succeeded)
}
