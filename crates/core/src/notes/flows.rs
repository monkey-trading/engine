//! What moves the notes: subscriptions, redemptions, and the coupon's accrual.

use crate::Fixed;
use crate::access::AccessEvidence;
use crate::auth::RequestScope;
use crate::command::NotesRequest;
use crate::eip712::{B256, Eip712Domain, notes_redemption_hash, notes_subscription_hash};
use crate::engine::Engine;
use crate::event::{Event, Reject};
use crate::fixed::Rounding;
use crate::notes::{
    HeldRedemption, MAX_NOTE_EPOCHS_PER_COMMAND, MAX_PAYMENTS_PER_COMMAND, MIN_NOTES, NoteHolding, NoteRedemption,
    NotesAccrued, NotesRedeemed, NotesRedemptionQueued, NotesSubscribed, YEAR_MS, refused, worth,
};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MAX_STAMP_MS, Millis};

/// Basis points in a whole.
const BPS: i128 = 10_000;

/// The queue's head once due: what `Engine::due_head` reads.
struct DueHead {
    ticket: u64,
    queued: NoteRedemption,
    amount: Fixed,
    value: Fixed,
    paid: Fixed,
}

impl Engine {
    /// Authorises and screens the request, then moves `amount` of the account's withdrawable cash into its notes at
    /// par, emitting `NotesSubscribed`, or `NotesRejected`.
    /// Error cases:
    /// - before `V95`
    /// - the signature, nonce or expiry fails (`Engine::authorise`), or screening refuses the account, which must have
    ///   declared its eligibility
    /// - the notes not initialised, a request for the whole claim, or an amount out of range or below `MIN_NOTES`
    /// - from `V100`, staking not initialised, since the coupon accrues only at its epochs' ends
    /// - more than the account's withdrawable cash (`Engine::withdrawable`)
    /// - a redemption of the account's queued, which would otherwise take the subscription without its notice
    /// - claims, with the coupon the account's holding has accrued, past the capacity (`Engine::notes_capacity`),
    ///   which is none while k is zero
    pub(crate) fn subscribe_notes(&mut self, req: &NotesRequest, evidence: &AccessEvidence, events: &mut Vec<Event>) {
        let NotesRequest { account, amount, whole, .. } = *req;
        if let Err(reason) = self
            .notes_supported()
            .and_then(|()| self.authorise_notes(req, evidence, true, notes_subscription_hash))
            .and_then(|()| self.check_subscription(account, amount, whole))
        {
            events.push(Event::NotesRejected { account, amount, reason });
            return;
        }
        let now = self.now;
        self.accrue_holding(account, now);
        let notes = self.notes.as_mut().expect("checked open above");
        let holding = notes.holdings.entry(account).or_insert(NoteHolding {
            claim: Fixed::ZERO,
            accrued_to: now,
            redeeming: Fixed::ZERO,
        });
        holding.claim += amount;
        let claim = holding.claim;
        notes.claims += amount;
        self.accounts.get_mut(&account).expect("withdrawable cash has an account").balance -= amount;
        self.house_cash += amount;
        self.note_house_capital(amount);
        events.push(Event::NotesSubscribed(NotesSubscribed { account, amount, claim }));
    }

    /// Authorises and screens the request, then queues `amount` of the account's claim, due after the redemption
    /// notice in force and no earlier than the ticket queued before it, emitting `NotesRedemptionQueued`, or
    /// `NotesRejected`. A request with `whole`, or for at least the claim as last accrued, takes the whole claim, the
    /// coupon it accrues while it waits included.
    /// Error cases:
    /// - before `V95`
    /// - the signature, nonce or expiry fails (`Engine::authorise`), or screening refuses the account
    /// - the notes not initialised, no holding, or a redemption of the account's already queued
    /// - an amount out of range, or below `MIN_NOTES` and below the claim as last accrued
    pub(crate) fn redeem_notes(&mut self, req: &NotesRequest, evidence: &AccessEvidence, events: &mut Vec<Event>) {
        let NotesRequest { account, amount, whole, .. } = *req;
        let checked = self
            .notes_supported()
            .and_then(|()| self.authorise_notes(req, evidence, false, notes_redemption_hash))
            .and_then(|()| self.check_redemption(account, amount, whole));
        let whole = match checked {
            Ok(whole) => whole,
            Err(reason) => return events.push(Event::NotesRejected { account, amount, reason }),
        };
        let now = self.now;
        self.accrue_holding(account, now);
        let notes = self.notes.as_mut().expect("checked open above");
        let ticket = notes.next_ticket;
        notes.next_ticket = ticket.checked_add(1).expect("redemption tickets cannot exhaust before seqs");
        // No earlier than the ticket before it, which is paid first: a notice a vote shortened never puts a later
        // ticket due while an earlier one waits.
        let after = notes.queue.last_key_value().map_or(0, |(_, last)| last.due);
        let due = now.saturating_add(notes.terms.redemption_notice_ms).min(MAX_STAMP_MS).max(after);
        let holding = notes.holdings.get_mut(&account).expect("checked above");
        // A whole redemption names the claim now, and takes whatever the claim is when it is paid.
        let amount = if whole { holding.claim } else { amount };
        holding.redeeming = amount;
        notes.queue.insert(ticket, NoteRedemption { account, amount, due, whole });
        events.push(Event::NotesRedemptionQueued(NotesRedemptionQueued { account, ticket, amount, due }));
    }

    /// From `V95`, after every command: puts a waiting change of terms in force once its time has come, then pays the
    /// due redemptions in ticket order, at most `MAX_PAYMENTS_PER_COMMAND`, each at a note's value then, stopping at
    /// the first not yet due or that house cash does not cover. A payment takes the claim as last accrued, as every
    /// other claim stands in a note's value, and accrues nothing: so holders redeeming together are paid pro rata, and
    /// an attempt that stops changes nothing.
    pub(crate) fn process_notes(&mut self, events: &mut Vec<Event>) {
        if self.protocol_version < ProtocolVersion::V95 || self.notes.is_none() {
            return;
        }
        self.apply_waiting_terms(self.now, events);
        for _ in 0..MAX_PAYMENTS_PER_COMMAND {
            let Some(head) = self.due_head() else { break };
            let DueHead { ticket, queued, amount, value, paid } = head;
            if paid > self.payable_cash() {
                break;
            }
            let notes = self.notes.as_mut().expect("checked above");
            notes.queue.remove(&ticket);
            notes.claims -= amount;
            let holding = notes.holdings.get_mut(&queued.account).expect("read above");
            holding.claim -= amount;
            holding.redeeming = Fixed::ZERO;
            let left = holding.claim;
            if left.is_zero() {
                notes.holdings.remove(&queued.account);
            }
            self.house_cash -= paid;
            self.accounts.get_mut(&queued.account).expect("a holder has an account").balance += paid;
            self.note_house_capital(-paid);
            let redeemed = NotesRedeemed { account: queued.account, ticket, amount, value, paid, claim: left };
            events.push(Event::NotesRedeemed(redeemed));
        }
    }

    /// The head of the queue if it is due: its ticket and redemption, the claim it takes, a note's value now and what
    /// it pays, none for an empty queue or a head not yet due.
    fn due_head(&self) -> Option<DueHead> {
        let notes = self.notes.as_ref()?;
        let (&ticket, &queued) = notes.queue.first_key_value()?;
        if queued.due > self.now {
            return None;
        }
        let claim = notes.holdings.get(&queued.account).expect("a queued redemption's holding").claim;
        let amount = if queued.whole { claim } else { queued.amount };
        let value = self.note_value();
        Some(DueHead { ticket, queued, amount, value, paid: worth(amount, value) })
    }

    /// The house cash a redemption can be paid from: not the house's deposits awaiting finality.
    fn payable_cash(&self) -> Fixed {
        self.house_cash - self.unfinalised_house_deposits
    }

    /// The head of the redemption queue while it is due and house cash cannot pay it, which holds every ticket behind
    /// it: what `process_notes` stops at.
    pub fn notes_redemption_held(&self) -> Option<HeldRedemption> {
        if self.protocol_version < ProtocolVersion::V95 {
            return None;
        }
        let DueHead { ticket, queued, paid, .. } = self.due_head()?;
        let available = self.payable_cash();
        (paid > available).then_some(HeldRedemption {
            ticket,
            account: queued.account,
            due: queued.due,
            owed: paid,
            available,
        })
    }

    /// From `V95`, before every command acts: accrues every holding to each staking epoch's end the sequenced time has
    /// passed (`accrue_note_epochs`), then puts in force a change of terms whose time has come (`apply_waiting_terms`).
    /// From `V100` it accrues at most `MAX_NOTE_EPOCHS_PER_COMMAND` epochs, and returns whether more remain: the terms
    /// then wait, as each remaining epoch accrues under those in force at its end, and `Engine::apply` closes nothing
    /// and defers the command (`Event::CatchUpDeferred`), though a turn taken, an activation or a refused benchmark
    /// batch still applies, as they do ahead of a rollover catch-up.
    pub(crate) fn settle_notes(&mut self, events: &mut Vec<Event>) -> bool {
        let now = self.now;
        let limit = if self.protocol_version >= ProtocolVersion::V100 { MAX_NOTE_EPOCHS_PER_COMMAND } else { u64::MAX };
        let behind = self.accrue_note_epochs_within(now, limit, events);
        if !behind {
            self.apply_waiting_terms(now, events);
        }
        behind
    }

    /// From `V95`, before every epoch close (`by` the epoch's end): accrues every holding to the end of each staking
    /// epoch that ended by `by` and that the notes have not accrued to, in turn, putting a waiting change of terms in
    /// force at its time on the way, and emits `NotesAccrued` for each that gained anything. So the coupon compounds at
    /// every epoch's end however late the staking mirror lets the epoch close, a close measures its excess after it,
    /// and each accrual reads its tier before a later command can settle the holder's volume past it.
    pub(crate) fn accrue_note_epochs(&mut self, by: Millis, events: &mut Vec<Event>) {
        self.accrue_note_epochs_within(by, u64::MAX, events);
    }

    /// `accrue_note_epochs` for at most `limit` epochs; whether epochs that ended by `by` remain unaccrued.
    fn accrue_note_epochs_within(&mut self, by: Millis, limit: u64, events: &mut Vec<Event>) -> bool {
        if self.protocol_version < ProtocolVersion::V95 {
            return false;
        }
        let Some(config) = self.staking.as_ref().map(|staking| staking.config) else { return false };
        let mut walked = 0;
        while let Some(epoch) = self.notes.as_ref().map(|notes| notes.accrued_epochs) {
            let until = config.epoch_end(epoch);
            if until > by {
                break;
            }
            if walked == limit {
                return true;
            }
            walked += 1;
            let accrued = self.apply_waiting_terms(until, events) + self.accrue_every_holding(until);
            let notes = self.notes.as_mut().expect("read above");
            notes.accrued_epochs = epoch + 1;
            if accrued.is_positive() {
                events.push(Event::NotesAccrued(NotesAccrued { epoch, until, accrued, claims: notes.claims }));
            }
        }
        false
    }

    /// From `V100`, the events of a command deferred because the notes have epochs left to accrue to: those it made so
    /// far, `Event::CatchUpDeferred` naming the next epoch's end, and the outcome of a benchmark batch it had applied.
    pub(crate) fn defer_notes_catch_up(&self, mut events: Vec<Event>, early_outcome: Option<Event>) -> Vec<Event> {
        let due = self.next_note_epoch_end().expect("epochs remain only with staking and notes");
        events.push(Event::CatchUpDeferred { due });
        events.extend(early_outcome);
        events
    }

    /// How many staking epochs' ends by `by` the notes have yet to accrue to.
    pub(crate) fn note_epochs_behind(&self, by: Millis) -> u64 {
        let (Some(notes), Some(staking)) = (self.notes.as_ref(), self.staking.as_ref()) else { return 0 };
        staking.config.epochs_elapsed(by).saturating_sub(notes.accrued_epochs)
    }

    /// The end of the next staking epoch the notes have yet to accrue to, if staking and the notes are initialised.
    pub(crate) fn next_note_epoch_end(&self) -> Option<Millis> {
        Some(self.staking.as_ref()?.config.epoch_end(self.notes.as_ref()?.accrued_epochs))
    }

    /// Accrues every holding to `until`, returning what the claims gained.
    pub(crate) fn accrue_every_holding(&mut self, until: Millis) -> Fixed {
        let holders: Vec<AccountId> =
            self.notes.as_ref().map(|notes| notes.holdings.keys().copied().collect()).unwrap_or_default();
        holders.into_iter().map(|account| self.accrue_holding(account, until)).sum()
    }

    /// Accrues `account`'s holding, if any, from where it was accrued to `until`, at the coupon and its volume tier's
    /// boost at `until`, rounded down; returns what its claim gained. A holding accrued past `until` gains nothing.
    fn accrue_holding(&mut self, account: AccountId, until: Millis) -> Fixed {
        let Some(gained) = self.accrual(account, until) else { return Fixed::ZERO };
        let notes = self.notes.as_mut().expect("an accrual has notes");
        let holding = notes.holdings.get_mut(&account).expect("an accrual has a holding");
        holding.claim += gained;
        holding.accrued_to = until;
        notes.claims += gained;
        gained
    }

    /// What `account`'s holding would gain accrued to `until`, or `None` without a holding accrued before `until`.
    fn accrual(&self, account: AccountId, until: Millis) -> Option<Fixed> {
        let notes = self.notes.as_ref()?;
        let holding = notes.holdings.get(&account).filter(|holding| holding.accrued_to < until)?;
        let boost = notes.terms.boost_bps(self.volume_tier_at(account, until));
        let elapsed = i128::from(until - holding.accrued_to);
        // `claim × coupon × (1 + boost) × elapsed / year`, from the exact product, rounded down once.
        let rate = i128::from(notes.terms.coupon_bps) * (BPS + i128::from(boost)) * elapsed;
        let year = BPS * BPS * i128::from(YEAR_MS);
        Some(holding.claim.mul_div(Fixed::from_raw(rate), Fixed::from_raw(year), Rounding::Down))
    }

    /// Authorises a notes request with the account key and screens it, with the account's declaration where
    /// `declared`.
    /// Error cases:
    /// - the signature, nonce or expiry fails (`Engine::authorise`), or screening refuses the account
    fn authorise_notes(
        &mut self,
        req: &NotesRequest,
        evidence: &AccessEvidence,
        declared: bool,
        hash: fn(&Eip712Domain, &NotesRequest, u64, Millis) -> B256,
    ) -> Result<(), Reject> {
        self.authorise(req.account, req.auth.as_ref(), RequestScope::Funds, |domain, auth| {
            hash(domain, req, auth.nonce, auth.expires_at)
        })?;
        let request_hash = self
            .access_domain()
            .zip(req.auth.as_ref())
            .map(|(domain, auth)| hash(&domain, req, auth.nonce, auth.expires_at))
            .unwrap_or_default();
        self.check_access(Some(req.account), None, request_hash, Some(evidence), false, declared)
            .map_err(|reason| Reject::Access { reason })
    }

    /// Checks `account` may subscribe `amount`.
    /// Error cases:
    /// - as `Engine::subscribe_notes` after screening
    fn check_subscription(&self, account: AccountId, amount: Fixed, whole: bool) -> Result<(), Reject> {
        let notes = self.notes_open()?;
        if whole {
            return Err(refused("a subscription names its amount, not the whole claim".into()));
        }
        // The coupon accrues only at staking epochs' ends.
        if self.protocol_version >= ProtocolVersion::V100 && self.staking.is_none() {
            return Err(refused("the senior notes are closed until staking is initialised".into()));
        }
        if !amount.is_valid_input() || amount < MIN_NOTES {
            return Err(refused(format!("a subscription is at least {MIN_NOTES} USD")));
        }
        let available = self.withdrawable(account);
        if amount > available {
            return Err(Reject::InsufficientFunds { available });
        }
        if notes.terms.coverage_bps == 0 {
            return Err(refused("the senior notes are closed".into()));
        }
        // A queued whole redemption would otherwise take this subscription without its notice.
        if notes.holdings.get(&account).is_some_and(|holding| holding.redeeming.is_positive()) {
            return Err(refused("a redemption of the account's notes is queued".into()));
        }
        // The capacity with the coupon the subscriber's holding has accrued, which the subscription commits.
        let claims = notes.claims + self.accrual(account, self.now).unwrap_or(Fixed::ZERO);
        let capacity = self.notes_capacity_at(claims);
        if claims + amount > capacity {
            return Err(refused(format!("the notes' claims would pass their capacity, {capacity} USD")));
        }
        Ok(())
    }

    /// Checks `account` may queue `amount` of its claim, or with `whole` all of it, returning whether it is the whole
    /// claim: `whole`, or an amount of at least the claim as last accrued, the coupon since included. A client that
    /// means the whole claim sets `whole`, since an epoch's end can accrue the claim between its read and the request.
    /// Error cases:
    /// - as `Engine::redeem_notes` after screening
    fn check_redemption(&self, account: AccountId, amount: Fixed, whole: bool) -> Result<bool, Reject> {
        let notes = self.notes_open()?;
        let holding = notes.holdings.get(&account).ok_or_else(|| refused("the account holds no notes".into()))?;
        if holding.redeeming.is_positive() {
            return Err(refused("a redemption of the account's notes is already queued".into()));
        }
        if !amount.is_valid_input() {
            return Err(refused("a redemption names an amount above nothing and in range".into()));
        }
        let whole = whole || amount >= holding.claim;
        if !whole && amount < MIN_NOTES {
            return Err(refused(format!("a redemption is at least {MIN_NOTES} USD, or the whole claim")));
        }
        Ok(whole)
    }
}
