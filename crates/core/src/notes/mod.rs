//! Senior notes, from `V95`: outside USDC lent to the house for a coupon, senior to the house's junior equity, the
//! MONKEY stakers' claim on NAV after the notes'.
//!
//! - **Holdings.** An account subscribes withdrawable cash by a signed, screened request; it leaves the account's
//!   balance for house cash as a claim at par, which is not margin collateral and which no trading path reads.
//! - **Coupon.** Each holding accrues `coupon_bps` a year, raised by the holder's volume tier's boost, into its
//!   claim: every holding to each staking epoch's end, before any close measures its excess, and a holding to the
//!   command's time when its holder subscribes or asks to redeem. From `V100` a command accrues at most
//!   `MAX_NOTE_EPOCHS_PER_COMMAND` epochs' ends and defers when more remain, so a long gap takes several commands and no
//!   close runs before every ended epoch has accrued. Each accrual rounds down.
//! - **Value.** A note is worth `min(1, max(0, NAV) / claims)` of its claim, rounded down: in full while the junior
//!   equity, house NAV less the notes' value, is positive, and pro rata once it is gone. A holding is worth its
//!   claim at that value, rounded down, as the vault's exit values a position at entry 0 marked there. In protocol
//!   version `V100` and later, an epoch close distributes only junior equity above the liquidity floor, because its
//!   excess subtracts exactly what the notes are owed (`staking::excess`). In protocol versions `V95` to `V99`, the
//!   excess subtracts the notes' value rounded down. A close can then distribute rounding dust while no junior equity
//!   is left. The house's exposure caps read house NAV itself, which counts the subscribed USDC as house
//!   cash and does not subtract the notes' claims.
//! - **Capacity.** A subscription is accepted only while the claims after it are at most `coverage_bps` of the
//!   junior equity, counted in full from the staking liquidity floor up and below it only as far as donated house
//!   capital covers it. In protocol version `V100` and later, a subscription is rejected while staking is not
//!   initialised, because the coupon accrues only at staking epochs' ends.
//! - **Redemption.** A request queues part or all of a holding, one at a time per account, due after the notice in
//!   force. The first command at or after it is due pays the queue in order, at the value then, into the account's
//!   balance, while house cash covers it; the claim it named, as last accrued, leaves the holding, and its coupon
//!   since then is not paid. Like a subscription, a redemption request is signed by the account and screened, but it
//!   does not need the account's eligibility declaration. Each queued redemption has a ticket, its
//!   number in the queue. A redemption is never due earlier than the redemption queued before it. A notice that a vote
//!   shortens therefore never makes a later ticket due while an earlier one waits.
//! - **Terms** move only by a passed normal vote (`terms`).
//!
//! Each holding is a position leaf at `NOTES_MARKET`, entry 0, beside a leaf of its own, and the market's leaf,
//! written at every root, is marked at the note's value with the claims as its client quantity and these terms in
//! its state hash (`merkle::notes`).

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::engine::Engine;
use crate::event::Reject;
use crate::fixed::Rounding;
use crate::protocol::ProtocolVersion;
use crate::tracked::TrackedMap;
use crate::types::{AccountId, MarketId, Millis};

mod accrual;
mod flows;
mod terms;
pub(crate) use accrual::{HolderAccrual, NoteEpochs, NotesSettle, TermsChange};
pub use terms::check_note_terms;

/// The market id a holding's position leaf and the notes' market leaf take; no market is listed there.
pub const NOTES_MARKET: MarketId = MarketId::MAX;
/// A year, the coupon's period: 365 days.
pub const YEAR_MS: Millis = 365 * DAY_MS;
/// The least a subscription buys, and a redemption names unless it takes the whole of what is not queued.
pub const MIN_NOTES: Fixed = Fixed::from_int(10);
/// The coupons a vote may set, in bps a year: 0 to 20%.
pub const COUPON_BPS: RangeInclusive<i64> = 0..=2_000;
/// The boosts a vote may set, in bps added to the coupon: 0 to doubling it.
pub const BOOST_BPS: RangeInclusive<i64> = 0..=10_000;
/// The most volume tiers the boost table names.
pub const MAX_BOOSTS: usize = 16;
/// The coverage a vote may set, in bps of the junior equity: none to five times it.
pub const COVERAGE_BPS: RangeInclusive<i64> = 0..=50_000;
/// The redemption notices a vote may set: 7 to 90 days.
pub const REDEMPTION_NOTICE_MS: RangeInclusive<Millis> = 7 * DAY_MS..=90 * DAY_MS;
/// The longest cut notice a vote may set: 180 days. It is always longer than the redemption notice.
pub const MAX_CUT_NOTICE_MS: Millis = 180 * DAY_MS;
/// The most queued redemptions one command pays.
pub const MAX_PAYMENTS_PER_COMMAND: usize = 64;
/// From `V100`, the most staking epochs' ends one command accrues every holding to: each walks every holder, so a
/// command past more of them accrues this many and is deferred, the rest waiting for the commands after it.
pub const MAX_NOTE_EPOCHS_PER_COMMAND: u64 = 4;
const DAY_MS: Millis = 24 * 60 * 60 * 1000;

/// What governs the notes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct NoteTerms {
    /// The coupon, in bps a year.
    pub coupon_bps: i64,
    /// The share each volume tier adds to the coupon, in bps, by tier; a tier past the list takes its last entry,
    /// and an empty list adds nothing.
    pub tier_boosts_bps: Vec<i64>,
    /// k, the most the claims may be, in bps of the junior equity: 30,000 is three times it, and 0 closes the notes.
    pub coverage_bps: i64,
    /// How long after its request a redemption is due.
    pub redemption_notice_ms: Millis,
    /// How long after a vote applies it a change worse for holders waits while notes are outstanding.
    pub cut_notice_ms: Millis,
}

/// A change of terms waiting out the cut notice.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WaitingTerms {
    pub terms: NoteTerms,
    pub applies_at: Millis,
}

/// The notes once initialised: their terms, totals and holdings.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SeniorNotes {
    pub terms: NoteTerms,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<WaitingTerms>,
    /// Every holding's claim, summed.
    pub claims: Fixed,
    /// House capital credited since the notes began, less capital moved out, never below zero.
    pub donated: Fixed,
    /// The next redemption's ticket.
    pub next_ticket: u64,
    /// How many staking epochs every holding has accrued to the end of: the next accrual is at that epoch's end.
    #[serde(default)]
    pub accrued_epochs: u64,
    /// Each holder's claim, by account, each in leaves of its own.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) holdings: TrackedMap<AccountId, NoteHolding>,
    /// The queued redemptions, by ticket, each in a leaf of its own.
    #[serde(default, skip_serializing_if = "TrackedMap::is_empty")]
    pub(crate) queue: TrackedMap<u64, NoteRedemption>,
}

impl SeniorNotes {
    /// The redemption queued under the ticket before `ticket`: the queue's last while `ticket` is the next, since the
    /// queue is paid from its head alone and so runs without a gap to the ticket before the next. Read by its ticket,
    /// a step's witness gives only that redemption (`witness`).
    pub(crate) fn queued_before(&self, ticket: u64) -> Option<&NoteRedemption> {
        self.queue.get(&ticket.checked_sub(1)?)
    }

    /// The ticket at the queue's head, the next to pay, while it holds any: as many tickets before the next as the queue
    /// holds, since it runs without a gap. Read by its ticket and the queue's size, a step's witness gives only it.
    pub(crate) fn queue_head(&self) -> Option<u64> {
        let held = self.queue.len() as u64;
        // Each queued ticket is one before the next.
        (held > 0).then(|| self.next_ticket.checked_sub(held).expect("a queue holds tickets before the next"))
    }
}

/// One account's notes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct NoteHolding {
    /// What the account is owed at a note's full value, its coupon to `accrued_to` included.
    pub claim: Fixed,
    pub accrued_to: Millis,
    /// The part of the claim a queued redemption names.
    #[serde(default, skip_serializing_if = "Fixed::is_zero")]
    pub redeeming: Fixed,
}

/// A queued redemption.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct NoteRedemption {
    pub account: AccountId,
    /// The claim it takes, paid at the note's value when it is paid.
    pub amount: Fixed,
    pub due: Millis,
    /// Whether it takes the whole claim, the coupon accrued while it waits included.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub whole: bool,
}

/// `NotesSubscribed`: `amount` moved from `account`'s balance into its notes, whose claim is then `claim`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct NotesSubscribed {
    pub account: AccountId,
    pub amount: Fixed,
    pub claim: Fixed,
}

/// `NotesRedemptionQueued`: `account` queued `amount` of its claim under `ticket`, due at `due`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct NotesRedemptionQueued {
    pub account: AccountId,
    pub ticket: u64,
    pub amount: Fixed,
    pub due: Millis,
}

/// The head of the redemption queue, due and unpaid because house cash does not cover it (`Engine::notes_redemption_held`):
/// `owed` is what it pays at a note's value now, `available` the house cash it can be paid from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeldRedemption {
    pub ticket: u64,
    pub account: AccountId,
    pub due: Millis,
    pub owed: Fixed,
    pub available: Fixed,
}

/// `NotesRedeemed`: the redemption under `ticket` took `amount` of `account`'s claim and credited `paid` to its
/// balance, at a note's value `value`; its claim is then `claim`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct NotesRedeemed {
    pub account: AccountId,
    pub ticket: u64,
    pub amount: Fixed,
    pub value: Fixed,
    pub paid: Fixed,
    pub claim: Fixed,
}

/// `NotesAccrued`: every holding accrued to `until`, the end of staking epoch `epoch`, adding `accrued` to the
/// claims, which are then `claims`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct NotesAccrued {
    pub epoch: u64,
    pub until: Millis,
    pub accrued: Fixed,
    pub claims: Fixed,
}

/// `NoteTermsSet`: the terms in force from `from`, or, with `applies_at`, a change that waits until then.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct NoteTermsSet {
    pub terms: NoteTerms,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applies_at: Option<Millis>,
}

impl NoteTerms {
    /// The boost tier `tier` takes, in bps.
    pub fn boost_bps(&self, tier: usize) -> i64 {
        self.tier_boosts_bps.get(tier).or(self.tier_boosts_bps.last()).copied().unwrap_or(0)
    }
}

impl SeniorNotes {
    /// Every holding, by account.
    pub fn holdings(&self) -> &BTreeMap<AccountId, NoteHolding> {
        &self.holdings
    }

    /// The queued redemptions, by ticket in the order they are paid.
    pub fn queue(&self) -> &BTreeMap<u64, NoteRedemption> {
        &self.queue
    }
}

impl Engine {
    /// The notes, once initialised.
    pub fn notes(&self) -> Option<&SeniorNotes> {
        self.notes.as_ref()
    }

    /// What a note is worth now, as a share of its claim: `min(1, max(0, NAV) / claims)` rounded down, and 1 with
    /// no claims, NAV leaving out a house deposit awaiting finality (`final_nav`).
    pub fn note_value(&self) -> Fixed {
        self.note_value_at(self.notes.as_ref().map_or(Fixed::ZERO, |notes| notes.claims))
    }

    /// What a note would be worth with the claims at `claims`.
    pub(crate) fn note_value_at(&self, claims: Fixed) -> Fixed {
        if !claims.is_positive() {
            return Fixed::ONE;
        }
        let nav = self.final_nav().max(Fixed::ZERO);
        if nav >= claims { Fixed::ONE } else { Fixed::ONE.mul_div(nav, claims, Rounding::Down) }
    }

    /// House NAV less the house's deposits awaiting finality, which a reorganisation could reverse: what a note's value,
    /// the junior equity and the notes' capacity read, as an epoch close's excess leaves them out too.
    fn final_nav(&self) -> Fixed {
        self.house_nav() - self.unfinalised_house_deposits
    }

    /// What every note is worth now: the claims at a note's value, rounded down.
    pub fn notes_value(&self) -> Fixed {
        self.notes.as_ref().map_or(Fixed::ZERO, |notes| worth(notes.claims, self.note_value()))
    }

    /// What the notes are owed out of house NAV, exactly: `min(max(NAV, 0), claims)`, NAV as the notes' value reads it
    /// (`final_nav`). The notes' value rounds each note down, which holds back less than this when the notes are
    /// written down; an epoch's excess reads this from `V100` (`staking::excess`), as the junior equity does.
    pub(crate) fn senior_reserve(&self) -> Fixed {
        let claims = self.notes.as_ref().map_or(Fixed::ZERO, |notes| notes.claims);
        self.final_nav().max(Fixed::ZERO).min(claims)
    }

    /// What `account`'s notes are worth now.
    pub fn holding_value(&self, account: AccountId) -> Fixed {
        let claim = self.notes.as_ref().and_then(|notes| notes.holdings.get(&account)).map(|held| held.claim);
        claim.map_or(Fixed::ZERO, |claim| worth(claim, self.note_value()))
    }

    /// The junior equity: house NAV less what the notes are worth, exactly (`junior_at`).
    pub fn junior_nav(&self) -> Fixed {
        self.junior_at(self.notes.as_ref().map_or(Fixed::ZERO, |notes| notes.claims))
    }

    /// The junior equity with the claims at `claims`: NAV (`final_nav`) less the claims while NAV covers them, nothing
    /// while NAV is above zero and short of them, and NAV itself at or below zero, with no rounding of a note's value.
    fn junior_at(&self, claims: Fixed) -> Fixed {
        let nav = self.final_nav();
        if nav >= claims { nav - claims } else { nav.min(Fixed::ZERO) }
    }

    /// The most the claims may be now: `coverage_bps` of the junior equity, counted in full at or above the
    /// liquidity floor (none without staking) and below it only as far as donated capital covers it; zero for
    /// notes not initialised, and from `V100` while staking is not.
    pub fn notes_capacity(&self) -> Fixed {
        self.notes_capacity_at(self.notes.as_ref().map_or(Fixed::ZERO, |notes| notes.claims))
    }

    /// `notes_capacity` with the claims at `claims`, as a coupon accrued but not yet committed would leave them. Only
    /// capital the house holds for good counts: a house deposit awaiting finality, which a reorganisation could
    /// reverse, counts neither in the junior equity nor as donated.
    pub(crate) fn notes_capacity_at(&self, claims: Fixed) -> Fixed {
        let Some(notes) = &self.notes else { return Fixed::ZERO };
        // From `V100` a subscription needs staking initialised, so no capacity is open without it.
        if self.protocol_version >= ProtocolVersion::V100 && self.staking.is_none() {
            return Fixed::ZERO;
        }
        let junior = self.junior_at(claims);
        let floor = self.staking.as_ref().map_or(Fixed::ZERO, |staking| staking.config.liquidity_floor);
        let seeded = if junior >= floor { junior } else { junior.min(notes.donated) };
        seeded.max(Fixed::ZERO).mul_bps(notes.terms.coverage_bps)
    }

    /// Adds final house capital moved in, or out for a negative `amount`, to the donations the notes' capacity counts.
    pub(crate) fn note_donation(&mut self, amount: Fixed) {
        if self.protocol_version < ProtocolVersion::V95 {
            return;
        }
        if let Some(notes) = &mut self.notes {
            notes.donated = (notes.donated + amount).max(Fixed::ZERO);
        }
    }

    /// Checks the version takes notes requests, which are then authorised before any other check, so a refused one
    /// uses its nonce.
    /// Error cases:
    /// - before `V95`
    fn notes_supported(&self) -> Result<(), Reject> {
        if self.protocol_version < ProtocolVersion::V95 {
            return Err(refused(format!("senior notes need protocol {:?}", ProtocolVersion::V95)));
        }
        Ok(())
    }

    /// Checks the notes' rules apply.
    /// Error cases:
    /// - before `V95`, or with the notes not initialised
    fn notes_open(&self) -> Result<&SeniorNotes, Reject> {
        self.notes_supported()?;
        self.notes.as_ref().ok_or_else(|| refused("the senior notes are not initialised".into()))
    }
}

/// `claim` at a note's value `value`, rounded down, as the vault's exit values a position at entry 0.
pub(crate) fn worth(claim: Fixed, value: Fixed) -> Fixed {
    claim.mul_rounded(value, Rounding::Down)
}

/// A notes request refused for `reason`.
fn refused(reason: String) -> Reject {
    Reject::NotesRefused { reason }
}

#[cfg(test)]
mod tests;
