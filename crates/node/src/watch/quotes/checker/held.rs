//! This module decides what happens to the challenger's stored transactions (`nonces`) at each poll.
//!
//! A stored transaction is a challenge, a bond's approval, or a transfer of nothing. Each holds its nonce until the
//! chain passes it. The transactions whose nonce the chain has passed are released. While any is left, nothing new
//! goes out. Every `RESEND_MS`, 30 s, the checker sees to each transaction that is left:
//!
//! - A gap below the lowest stored nonce that has stood that long is filled with transfers of nothing to the
//!   challenger itself. Such a gap opens, for example, after a reorganisation undid a released transaction.
//! - A transaction that a receipt shows mined waits for the agreed block to pass it.
//! - A challenge is replaced at its nonce by a transfer of nothing once its quote would not be challenged at that
//!   time. That is the case when its suspect is let go or taken, or is not paged false. It is the case when the suspect
//!   is not covered by the challenge's checkpoint, is judged under another rule set, or is held otherwise by the copy.
//!   It is also the case when the latest block does not hold the challenge's rule set or checkpoint, or holds a bond
//!   above what the challenge pays. So is a checkpoint past its challenge window by the latest block's time
//!   (`challenge::still_holds`).
//! - A challenge that passes every other check waits while the checked copy cannot say whether its quote still stands
//!   (`Checker::copy_says`). Its wait is logged at info once, with its nonce.
//! - A transaction whose fee cap the chain's gas price has passed is signed again at its nonce, while the balance
//!   pays. The new fees are an eighth higher, or the chain's where those are higher. The call is unchanged.
//! - Any other transaction is sent again as it is.
//!
//! Each replacement is stored before it is sent. A challenge is counted once, when it goes out. After a broadcast that
//! no provider answered, it is counted once its own receipt shows it landed, or once a search finds one that the
//! watcher's account opened.
//!
//! Every rejection of a stored transaction's send is logged. Only a stored challenge whose quote no challenge has taken
//! also keeps `watch_quote_challenge_refused` raised for its suspect, with the providers' reasons, while every provider
//! rejects its sends. Once the hold has lasted `LANDING_FOR`, ten minutes, `watch_quote_challenger_held` stands until
//! the chain passes the held nonce.

use alloy::primitives::{Address, B256, Bytes, U256};
use anyhow::Context;
use tracing::{info, warn};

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

/// The least gas that a transfer of nothing is given, 21,000, as a floor under the providers' estimate.
const TRANSFER_GAS: u64 = 21_000;

/// What a stored transaction is sent again as.
enum Next {
    /// Itself, unchanged.
    Same,
    /// Nothing at this poll. Either the challenge waits for the checked copy, or it may not go out again and the
    /// balance pays for no replacement.
    Nothing,
    /// A replacement at its nonce.
    Replaced(Box<Signed>),
}

impl Checker {
    /// Returns whether a transaction that the challenger signed may still hold its nonce at the agreed block `at`,
    /// whose time is `time` in seconds. While one may, nothing new goes out at this poll. Also returns true while the
    /// nonce cannot be read. Returns false without a challenger.
    ///
    /// Releases every transaction that another challenger account signed, and each one whose nonce the chain has
    /// passed. Counts each uncounted challenge among them that a receipt shows landed. One whose receipt cannot be read
    /// stays stored until a later read or a search settles its count (`count_released`). Raises
    /// `watch_quote_challenger_held` while a transaction has held the others back for `LANDING_FOR`.
    /// Error cases:
    /// - The stored transactions cannot be saved (`nonces::Unsaved`).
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
            self.count_released(chain).await?;
            self.alerts.challenger_held(account, None);
            return Ok(false);
        }
        let mined = match chain.nonce(at, account).await {
            Ok(mined) => mined,
            Err(e) => {
                warn!("whether the challenger's transactions hold a nonce cannot be read, so it sends nothing: {e:#}");
                self.nonces.mined_unread();
                return Ok(true);
            }
        };
        let released = self.nonces.release(mined)?;
        self.nonces.saw_mined(mined, self.clock.now_ms());
        self.nonces.hold_uncounted(released)?;
        self.count_released(chain).await?;
        let kept = self.nonces.kept();
        let since = kept.iter().map(|signed| signed.kept_at).min();
        let lowest = kept.iter().map(|signed| signed.sent.nonce).min();
        let held = since.zip(lowest).map(|(since, nonce)| (nonce, time.saturating_sub(since)));
        self.alerts.challenger_held(account, held.filter(|(_, held_for)| *held_for >= LANDING_FOR));
        Ok(!kept.is_empty())
    }

    /// Sees to the stored transactions at a poll at which they hold the others back, once the poll's suspect steps are
    /// done, at the agreed block `at`. Raises each rejection of a transaction's last send again, for its suspect. Every
    /// `RESEND_MS`, fills any gap below the stored nonces, and sends each transaction again, replaced or not, as the
    /// module doc describes.
    /// Error cases:
    /// - A replacement or a filling transfer cannot be stored (`nonces::Unsaved`).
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

    /// Counts the challenge of `quote` that a search found, where the challenger's transaction for it is not counted
    /// yet. That transaction's broadcast went unanswered, and the chain shows the challenge all the same. The
    /// transaction may still be stored, or may be released with its count unsettled (`nonces::Nonces::uncounted`).
    /// Error cases:
    /// - The count cannot be stored (`nonces::Unsaved`).
    pub(super) fn count_found(&mut self, quote: &Quoted) -> anyhow::Result<()> {
        let uncounted = |signed: &&Signed| &signed.quote == quote && !signed.challenges.is_empty() && !signed.counted;
        if let Some(hash) = self.nonces.kept().iter().find(uncounted).map(|signed| signed.sent.hash) {
            self.metrics.challenges.get_or_create(&MarketLabel { market: quote.1 }).inc();
            return self.nonces.note(hash, |signed| signed.counted = true);
        }
        let Some(hash) = self.nonces.uncounted().iter().find(uncounted).map(|signed| signed.sent.hash) else {
            return Ok(());
        };
        self.metrics.challenges.get_or_create(&MarketLabel { market: quote.1 }).inc();
        self.nonces.settle_count(hash)
    }

    /// Settles the count of each released challenge whose count is not settled (`nonces::Nonces::uncounted`). Counts a
    /// challenge that a receipt shows landed. Lets go one that every receipt read shows did not land. Keeps one for
    /// which a receipt read fails, until a later poll or a search settles it (`count_found`).
    /// Error cases:
    /// - The settled counts cannot be stored (`nonces::Unsaved`).
    async fn count_released(&mut self, chain: &impl VoteChain) -> anyhow::Result<()> {
        for signed in self.nonces.uncounted().to_vec() {
            let (_, succeeded, unread) = receipts(chain, &signed.challenges).await;
            if succeeded.is_some() {
                self.metrics.challenges.get_or_create(&MarketLabel { market: signed.quote.1 }).inc();
            } else if unread {
                continue;
            }
            self.nonces.settle_count(signed.sent.hash)?;
        }
        Ok(())
    }

    /// Fills `nonce` of `account`, below every stored transaction, with a transfer of nothing to the account itself at
    /// the chain's fees. No stored transaction holds that nonce. Nothing sends again the transaction there that a
    /// reorganisation undid, so the transfer takes its place. The transfer is stored before it is sent, under the
    /// quote, checkpoint and rule set of the transaction that it unblocks. Sends nothing when the balance does not pay
    /// for the transfer. Does nothing when a stored transaction holds the nonce already. Removes the nonce from the gap
    /// once the transfer is stored.
    /// Error cases:
    /// - The fees, a transfer's estimate or the balance cannot be read.
    /// - No stored transaction lies above the nonce.
    /// - The transfer cannot be stored (`nonces::Unsaved`).
    pub(super) async fn fill(
        &mut self,
        chain: &impl VoteChain,
        (at, account): (BlockRef, Address),
        nonce: u64,
    ) -> anyhow::Result<()> {
        // A gap read before a transaction was stored at its nonce can name that nonce. Nothing more fills it.
        if self.nonces.kept().iter().any(|signed| signed.sent.nonce == nonce) {
            return Ok(());
        }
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
        self.nonces.filled(nonce);
        if let Err(e) = chain.send(&transfer.sent.raw).await {
            warn!(nonce, %hash, "the transfer that fills a nonce did not go out: {e:#}");
        }
        Ok(())
    }

    /// Marks the suspect of `quote` as refused for `why`, which is every provider's rejection of the stored transaction
    /// of `kind` for it. Marks it only when the transaction is a challenge and the chain does not show the quote taken.
    /// A transfer's or an approval's rejection, or the rejection of a taken quote's challenge, is not a refusal of the
    /// quote's challenge. The log and `watch_quote_challenger_held` report such a rejection instead.
    fn refused_as_challenge(&mut self, kind: Kind, quote: &Quoted, why: String) {
        let Self { suspects, alerts, .. } = self;
        if kind == Kind::Challenge
            && let Some(suspect) = suspects.get_mut(quote)
            && suspect.progress.taken_since.is_none()
        {
            alerts.refused(suspect, Refusal::Broadcast(why));
        }
    }

    /// Sees to the stored transaction `signed` of `account` at the agreed block `at`, as `tend` describes.
    /// Error cases:
    /// - A read fails, or the replacement cannot be stored (`nonces::Unsaved`).
    async fn tend_one(
        &mut self,
        chain: &impl VoteChain,
        (at, account): (BlockRef, Address),
        signed: Signed,
    ) -> anyhow::Result<()> {
        let hashes: Vec<B256> =
            std::iter::once(signed.sent.hash).chain(signed.sent.superseded.iter().copied()).collect();
        let (mined, succeeded, _) = receipts(chain, &hashes).await;
        if succeeded.is_some_and(|hash| signed.challenges.contains(&hash)) && !signed.counted {
            self.metrics.challenges.get_or_create(&MarketLabel { market: signed.quote.1 }).inc();
            self.nonces.note(signed.sent.hash, |kept| kept.counted = true)?;
        }
        // A transaction that a receipt shows mined holds its nonce only until the agreed block passes it.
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

    /// Returns what the stored transaction `signed` of `account` is sent again as, at the agreed block `at`. A
    /// challenge that waits for the checked copy is not sent, and its wait is logged at info once.
    /// Error cases:
    /// - The fees, the balance, a transfer's estimate or a check of the challenge cannot be read.
    async fn next(
        &mut self,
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
            if self.nonces.note_wait(signed.sent.hash) {
                info!(
                    nonce = signed.sent.nonce,
                    "the challenger's kept challenge waits for the checked copy to say whether its quote still stands"
                );
            }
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

    /// Returns whether the stored challenge `signed` may go out again. It may only while its suspect would be
    /// challenged at that time. The suspect must be stored, untaken and paged false. It must be covered by the
    /// checkpoint, and judged under the rule set, that the challenge names. The latest block must hold that rule set and
    /// checkpoint, and a price bond no higher than the most the challenge pays. The checkpoint must be inside its
    /// challenge window by the latest block's time. Otherwise, the vote would reject the challenge. The checked copy
    /// must also hold its quote under its class.
    ///
    /// Every check but the copy's runs first, so a change ends the challenge whatever the copy says. The result is
    /// `Standing::Waits` only when every other check passes and the copy alone cannot say.
    /// Error cases:
    /// - A read fails.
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
        let Some(max_bond) = challenge::max_bond_of(&signed.sent) else {
            return Ok(Standing::Gone("as it names no bond".to_owned()));
        };
        let latest = chain.agreed().await?;
        // The suspect's version is the one that the stored challenge names, by the check above.
        let named = (signed.checkpoint, suspect, max_bond);
        if let Some(unheld) = challenge::still_holds(chain, latest, self.vote, named).await? {
            return Ok(Standing::Gone(unheld.to_string()));
        }
        Ok(match self.copy_says(suspect)? {
            None => Standing::Waits,
            Some(Err(why)) => Standing::Gone(format!("as {why}")),
            Some(Ok(())) => Standing::Stands,
        })
    }
}

/// Whether a stored challenge may go out again (`Checker::standing`).
enum Standing {
    Stands,
    /// Not while the checked copy cannot say whether the quote stands.
    Waits,
    /// Never, because the quote does not qualify, for the reason given.
    Gone(String),
}

/// Returns the fees of a replacement for a transaction that paid `kept`, at gas limit `limit`, given the chain's gas
/// price and priority fee `(price, priority)`. The fees are an eighth more than the transaction paid, plus one. An
/// eighth more is the least that a provider accepts as a replacement. Where the chain's fees at that time are more,
/// the fees are the chain's. The priority fee is at most the fee cap.
fn raised(kept: Gas, (price, priority): (u128, u128), limit: u64) -> (u128, u128) {
    let bump = |fee: u128| fee.saturating_add(fee / 8).saturating_add(1);
    let max_fee = Gas::at(price, priority, limit).max_fee.max(bump(kept.max_fee));
    (max_fee, priority.max(bump(kept.priority)).min(max_fee))
}

/// Returns whether the balance of `account`, voted at `at`, pays `limit` gas at the fee cap `max_fee`.
/// Error cases:
/// - The balance cannot be read.
async fn pays(
    chain: &impl VoteChain,
    (at, account): (BlockRef, Address),
    (max_fee, limit): (u128, u64),
) -> anyhow::Result<bool> {
    let balance = chain.balance(at, account).await?;
    Ok(U256::from(max_fee).saturating_mul(U256::from(limit)) <= balance)
}

/// Returns whether a receipt that the providers agree on shows any of `hashes` mined, reverted or not. Also returns
/// the first hash that a receipt shows landed, and whether any read failed. A read that fails counts as no receipt.
async fn receipts(chain: &impl VoteChain, hashes: &[B256]) -> (bool, Option<B256>, bool) {
    let (mut mined, mut succeeded, mut unread) = (false, None, false);
    for hash in hashes {
        match chain.landed(*hash).await {
            Ok(Some((true, _))) => {
                mined = true;
                succeeded = succeeded.or(Some(*hash));
            }
            Ok(Some((false, _))) => mined = true,
            Ok(None) => {}
            Err(_) => unread = true,
        }
    }
    (mined, succeeded, unread)
}
