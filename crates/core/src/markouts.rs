//! Markouts: each fill queued, marked against the index once its horizon has passed, and folded
//! into its account's toxicity score; from `V54` as `toxicity` scores them.
//!
//! # The queue
//!
//! In protocol version `V11` and later, a fill's markout joins the queue in due order, behind every markout due no
//! later (`Engine::record_markout`). In protocol versions up to `V10`, a markout joins the back of the queue. In
//! protocol versions `V11` to `V53`, the horizon is a parameter. After the horizon is shortened, a new markout can
//! fall due before markouts already queued. The new markout then moves each of those later markouts back one place,
//! and it moves them all in the unit that queues it. In protocol version `V54` and later, every markout falls due
//! `HORIZON_MS` after its fill, and the activation of `V54` drops every queued markout. A new markout is then due no
//! earlier than any queued one, so it joins the back.
//!
//! # The markout pass
//!
//! The markout pass is a phase of a command. It takes the markout at the front of the queue once it has fallen due, one
//! markout in each unit, and scores it or drops it (`Engine::step_markouts`). In protocol version `V11` and later, the
//! pass drops a markout unscored in these cases:
//!
//! - It fell due more than one horizon ago. In protocol versions `V11` to `V53`, the horizon is the parameters'
//!   `horizon_ms`. In protocol version `V54` and later, it is `HORIZON_MS`.
//! - In protocol version `V54` and later, none of its quantity is left unmatched by the account's opposite fills.
//! - In protocol version `V54` and later, its market has no markout spread.
//!
//! Otherwise, in protocol version `V11` and later, a markout whose market has no index to score it at waits. The pass
//! puts that markout behind the back of the queue and goes on. The pass ends at the first markout not yet due, or once
//! only the waiting markouts are left. It then puts the waiting markouts back at the front, one in each unit, in due
//! order, to be tried again at the next command.
//!
//! # The toxicity history clamp
//!
//! In protocol versions `V16` to `V53`, a `SetParams` that applies clamps each account's toxicity history to the
//! parameters' toxicity memory (`Engine::clamp_toxicity_history`). Only a lowered memory changes any history. The
//! clamp runs in a phase of its own, after the command's dispatch and before the markout pass. A micro-step clamps
//! one account in each unit, and the phase's frame cursor stores the last account visited.

use std::collections::BTreeMap;
use std::ops::Not;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::engine::Engine;
use crate::fixed::Rounding;
use crate::machine::work::{Outcome, Step, Task};
use crate::protocol::ProtocolVersion;
use crate::toxicity::MarkoutUnit;
use crate::types::{AccountId, MarketId, Millis, Side};

/// Clamp on a single markout, so one wild print cannot dominate an account's toxicity score.
pub(crate) const MAX_MARKOUT_BPS: i64 = 1_000;

/// A fill waiting to be marked against the index once its horizon has passed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub(crate) struct Markout {
    pub due: Millis,
    pub account: AccountId,
    pub market: MarketId,
    pub side: Side,
    /// What the markout measures the index's move from: the fill's price, and from `V54` the fill's
    /// index, so the spread paid does not enter it.
    pub price: Fixed,
    /// From `V11`, the fill's notional, which weighs its markout. Left out of the encoding while
    /// zero, as it is for fills booked before `V11`.
    #[serde(default, skip_serializing_if = "Fixed::is_zero")]
    pub notional: Fixed,
    /// From `V54`, the fill's quantity. Left out of the encoding while zero, as before `V54`.
    #[serde(default, skip_serializing_if = "Fixed::is_zero")]
    pub qty: Fixed,
    /// From `V54`, the quantity a round trip matched, as the closing fill or as the opening one,
    /// which scores nothing. Left out of the encoding while zero.
    #[serde(default, skip_serializing_if = "Fixed::is_zero")]
    pub matched: Fixed,
    /// From `V54`, the quantity the fill opened that is still open for a closing fill to match.
    /// Left out of the encoding while zero.
    #[serde(default, skip_serializing_if = "Fixed::is_zero")]
    pub open: Fixed,
    /// From `V54`, the quantity the fill closed that is still there for an opening fill to match.
    /// Left out of the encoding while zero.
    #[serde(default, skip_serializing_if = "Fixed::is_zero")]
    pub closed: Fixed,
}

/// The markout pass under way: how many markouts it has attempted and put behind the queue's back to wait for an
/// index, and whether it is putting them back at the front.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MarkoutPass {
    #[serde(default)]
    pub(crate) attempted: u64,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub(crate) restoring: bool,
    /// Each market's unit, from `V54`, or index, from `V11`, as the pass has worked it out: kept within one call,
    /// as the state it reads does not move during the pass.
    #[serde(skip)]
    units: BTreeMap<MarketId, MarkoutUnit>,
    #[serde(skip)]
    indexes: BTreeMap<MarketId, Option<Fixed>>,
}

impl Engine {
    /// From `V16`, while the parameters weigh markouts over a memory of notional, clamps each account's toxicity
    /// history to that memory, in account order: the account after `after` alone when `stepping`, else every one. A
    /// lowered memory reweighs old history at once: without the clamp, the account's next markout still weighs the
    /// history it built under the earlier memory, and caps it only then. Raising the memory clamps nothing, since
    /// history never exceeds the memory it built under. `SetToxicityNotional` lands only where no history exists to
    /// clamp: parameters without weighting predate every notional-weighted markout. From `V54` it walks nothing: that
    /// activation zeroes every history (`start_toxicity_score`), and only `score_markouts`, before it, writes one.
    /// Read to select first: a touched account re-encodes its leaf at the next root, so touch only what the clamp
    /// changes. The account it took when `stepping`, `None` once none is left.
    pub(crate) fn clamp_toxicity_history(&mut self, after: Option<AccountId>, stepping: bool) -> Option<AccountId> {
        if self.protocol_version < ProtocolVersion::V16 || self.protocol_version >= ProtocolVersion::V54 {
            return None;
        }
        let memory = self.params.as_ref()?.toxicity.notional?.memory;
        if stepping {
            let (account, over) = self
                .accounts
                .next_after(after.as_ref())
                .map(|(account, acct)| (*account, acct.toxicity_history > memory))?;
            if over {
                self.accounts.get_mut(&account).expect("read above").toxicity_history = memory;
            }
            return Some(account);
        }
        let over: Vec<AccountId> = self
            .accounts
            .iter()
            .filter(|(_, acct)| acct.toxicity_history > memory)
            .map(|(account, _)| *account)
            .collect();
        for account in over {
            self.accounts.get_mut(&account).expect("selected above").toxicity_history = memory;
        }
        None
    }

    /// Queues a fill's markout, with the fill's notional in USD. From `V11` the notional weighs it,
    /// and it joins the queue in due order, so a shortened horizon's markouts wait behind none;
    /// before, it carries no notional and joins the back, as it always did.
    pub(crate) fn record_markout(&mut self, mut markout: Markout) {
        if self.protocol_version >= ProtocolVersion::V11 {
            return self.insert_markout(markout);
        }
        markout.notional = Fixed::ZERO;
        self.queue_markout(markout);
    }

    /// Begins the pass that marks every fill whose horizon has passed and folds the markout into its account's
    /// score: from `V54` as `Engine::score_toxicity_markout` says, from `V11` as `score_markout` says, and before
    /// it at the market's last mark, in whole bps. `None` when no markout has fallen due.
    pub(crate) fn begin_markouts(&mut self) -> Option<Task> {
        self.markouts_seq = self.last_seq;
        self.params.as_ref()?;
        if self.markouts.front().is_none_or(|markout| markout.due > self.now) {
            return None;
        }
        Some(Task::Markouts(MarkoutPass::default()))
    }

    /// One step of the markout pass, one markout a unit: the front of the queue, once it has fallen due, scored or
    /// dropped, or, from `V11`, when its market has no index to score it at, attempted and put behind the queue's
    /// back. The pass ends at the first markout not yet due, or once only those it attempted are left, and puts each
    /// of those back at the front, one a unit, in due order, to try again at the next command; none holds back a
    /// markout behind it whose market has a price.
    pub(crate) fn step_markouts(&mut self, pass: &mut MarkoutPass) -> Step {
        if pass.restoring {
            let markout = self.pop_back_markout().expect("an attempted markout waits at the back");
            self.requeue_markout(markout);
            pass.attempted -= 1;
            if pass.attempted > 0 {
                return Step::Yield;
            }
            // The index of the markouts a fill may match names each by its place, and those put back moved: an index
            // rebuilt while they waited behind the back, as a micro-step's is, names their old places.
            self.untracked(Self::rebuild_markout_legs);
            return Step::Return(Outcome::Done);
        }
        let now = self.now;
        let due = self.markouts.front().is_some_and(|markout| markout.due <= now);
        if !due || self.markouts.len() as u64 == pass.attempted {
            if pass.attempted == 0 {
                return Step::Return(Outcome::Done);
            }
            pass.restoring = true;
            return Step::Yield;
        }
        let markout = self.pop_markout().expect("front exists");
        let waiting = if self.protocol_version >= ProtocolVersion::V54 {
            self.score_toxicity_markout(markout, &mut pass.units)
        } else if self.protocol_version >= ProtocolVersion::V11 {
            self.score_markout(markout, &mut pass.indexes)
        } else {
            self.score_by_mark(&markout);
            None
        };
        if let Some(markout) = waiting {
            self.queue_markout(markout);
            pass.attempted += 1;
        }
        Step::Yield
    }

    /// Before `V11`, marks `markout` at its market's last mark, in whole bps, and averages it into its account's
    /// score by the parameters' weight.
    fn score_by_mark(&mut self, markout: &Markout) {
        let weight = self.params.as_ref().expect("the pass has parameters").toxicity.ewma_weight_bps;
        let mark = self.markets.get(&markout.market).and_then(|market| market.mark);
        let (Some(mark), Some(acct)) = (mark, self.accounts.get_mut(&markout.account)) else {
            return;
        };
        let bps = (mark - markout.price)
            .mul_int(markout.side.sign())
            .bps_of(markout.price)
            .clamp(-MAX_MARKOUT_BPS, MAX_MARKOUT_BPS);
        acct.toxicity_bps += (bps - acct.toxicity_bps) * weight / 10_000;
    }

    /// From `V11`, scores `markout`, which has fallen due, against the index a fill in its market would take now
    /// (`tradeable_index`), and averages it into its account's score by the fill's notional
    /// (`NotionalWeighting::averaged`). A markout with no such index waits for one, and is handed back; one still
    /// waiting a horizon after it fell due is dropped unscored. `indexes` holds each market's index as the pass has
    /// worked it out.
    fn score_markout(&mut self, markout: Markout, indexes: &mut BTreeMap<MarketId, Option<Fixed>>) -> Option<Markout> {
        let now = self.now;
        let params = self.params.as_ref().expect("the pass has parameters");
        let horizon_ms = params.toxicity.horizon_ms;
        // `V11` activates, and takes parameters, only with notional weighting.
        let weighting = params.toxicity.notional.expect("V11 parameters weigh markouts by notional");
        // An index this long after the horizon no longer measures the fill's edge.
        if now - markout.due > horizon_ms {
            return None;
        }
        let index = *indexes
            .entry(markout.market)
            .or_insert_with(|| self.tradeable_index(markout.market).map(|(index, _)| index));
        let Some(index) = index else { return Some(markout) };
        if let Some(acct) = self.accounts.get_mut(&markout.account) {
            let bps = markout_bps(&markout, index);
            let history = acct.toxicity_history_under(&weighting);
            let (score, history) = weighting.averaged(acct.toxicity_score(), history, bps, markout.notional);
            acct.set_toxicity_score(score);
            acct.toxicity_history = history;
        }
        None
    }
}

impl Engine {
    /// Whether the last command applied reached its markout pass: a turn taken, an activation, a rejected
    /// benchmark batch or a deferred catch-up returns before it, and marks no fill.
    pub fn markouts_processed(&self) -> bool {
        self.markouts_seq.is_some() && self.markouts_seq == self.last_seq
    }

    /// The index a due markout in `market` is marked against at the last command's time, or `None` while the
    /// market cannot deal: closed, with no valid index, or without an FX price.
    pub fn markout_index(&self, market: MarketId) -> Option<Fixed> {
        self.tradeable_index(market).map(|(index, _)| index)
    }
}

/// A fill's markout against `index`, in bps of its price: positive when the index has moved in the
/// trader's favour. Rounds up, in the house's favour, and clamps to `MAX_MARKOUT_BPS` either way.
pub(crate) fn markout_bps(markout: &Markout, index: Fixed) -> Fixed {
    index_markout_bps(markout.side, markout.price, index)
}

/// The markout of a `side` fill whose price, or from `V54` index, was `base`, against `index`, as the
/// toxicity score takes it: bps of `base`, positive when the index moved in the trader's favour,
/// rounded up and clamped to `MAX_MARKOUT_BPS` either way. A reader of the public log marks fills the
/// same way (`engine flow-report`).
pub fn index_markout_bps(side: Side, base: Fixed, index: Fixed) -> Fixed {
    let max = Fixed::from_int(MAX_MARKOUT_BPS);
    (index - base).mul_int(side.sign()).mul_div(Fixed::from_int(10_000), base, Rounding::Up).clamp(-max, max)
}
