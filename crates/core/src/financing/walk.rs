//! A rollover as a walk: its benchmarks' status, then from `V18` each account holding a position charged in account
//! order, one a unit, each balance written once and house cash taking each charge in turn, then from `V80` the root
//! over the charged accounts' leaves, built leaf by leaf from its frontier (`commitment::push_leaf`), then the
//! rollover recorded and the next one scheduled, and from `V6` a close-out check of every account. A micro-step reads
//! each account's own markets' terms; the live path reads every market's once and walks the accounts in one pass.

use std::collections::BTreeMap;

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::closeout::{CloseoutWalk, Site};
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::financing::{Charge, FinancingRow, Terms, frontier_root, leaf_hash, push_leaf};
use crate::machine::work::{Outcome, Step, Task};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId, Millis};

/// The rollover at `at` under way.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RolloverWalk {
    pub(crate) at: Millis,
    pub(crate) stage: RolloverStage,
    /// In the live path, the accounts holding positions, the next to charge, and every market's terms, taken once.
    #[serde(skip)]
    live: Option<(Vec<AccountId>, usize, BTreeMap<MarketId, Terms>)>,
}

/// Where a rollover is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum RolloverStage {
    /// Charging each account holding a position, from `V18`: the last charged, and from `V80` the charges and
    /// accounts charged so far, their net and the roots of the whole subtrees over the accounts' leaves, tallest first.
    Charge {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<AccountId>,
        #[serde(default)]
        positions: u64,
        #[serde(default)]
        accounts: u64,
        #[serde(default)]
        net: Fixed,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        frontier: Vec<B256>,
    },
    /// The close-out check after the charges under way.
    Closeouts,
}

impl Engine {
    /// Applies the rollover due at once, for a walk its caller does not step through.
    pub(crate) fn run_one_rollover(&mut self, events: &mut Events) {
        let walk = self.begin_rollover(events);
        self.run_task(Task::Rollover(walk), events);
    }

    /// Begins the rollover due: from `V18` each benchmark's status at its date, and before it the whole charge
    /// (`Engine::charge_before_v18`). From `V76` it charges a day's financing per day of the time since the last
    /// rollover (`Engine::rollover_span`).
    pub(crate) fn begin_rollover(&mut self, events: &mut Events) -> RolloverWalk {
        let at = self.next_rollover.expect("a rollover is due");
        if self.protocol_version >= ProtocolVersion::V18 {
            self.benchmark_status(self.benchmark_date(at), events);
        } else {
            self.charge_before_v18(self.rollover_span(at), events);
        }
        let stage =
            RolloverStage::Charge { after: None, positions: 0, accounts: 0, net: Fixed::ZERO, frontier: Vec::new() };
        RolloverWalk { at, stage, live: None }
    }

    /// One step of a rollover: from `V18` the next account holding a position charged, a unit's end; once none is
    /// left, the commitment, the rollover recorded and the next scheduled, and from `V6` the close-out check called;
    /// once it is done, nothing more.
    pub(crate) fn step_rollover(&mut self, task: &mut RolloverWalk, events: &mut Events, stepping: bool) -> Step {
        let at = task.at;
        let RolloverStage::Charge { after, positions, accounts, net, frontier } = &mut task.stage else {
            return Step::Return(Outcome::Done);
        };
        let span = self.rollover_span(at);
        if self.protocol_version >= ProtocolVersion::V18 {
            let date = self.benchmark_date(at);
            if !stepping && task.live.is_none() {
                let held = self.accounts.iter().filter(|(_, acct)| !acct.positions.is_empty()).map(|(id, _)| *id);
                task.live = Some((held.collect(), 0, self.financing_terms(date)));
            }
            loop {
                let (account, charges) = match task.live.as_mut() {
                    Some((held, next, terms)) => {
                        let Some(account) = held.get(*next).copied() else { break };
                        *next += 1;
                        (account, self.account_charges(account, at, span, |market| terms.get(&market).copied()))
                    }
                    None => {
                        let Some(account) = self.next_holder(&Site::All, *after) else { break };
                        (account, self.account_charges(account, at, span, |market| self.market_terms(market, date)))
                    }
                };
                *after = Some(account);
                if !charges.is_empty() {
                    let leaf = self.book_charges(account, &charges, events);
                    if self.protocol_version >= ProtocolVersion::V80 {
                        *net += charges.iter().fold(Fixed::ZERO, |total, charge| total + charge.amount);
                        push_leaf(frontier, *accounts, leaf);
                        (*positions, *accounts) = (*positions + charges.len() as u64, *accounts + 1);
                    }
                }
                if stepping {
                    return Step::Yield;
                }
            }
        }
        if self.protocol_version >= ProtocolVersion::V80 && *accounts > 0 {
            let root = frontier_root(frontier);
            let (positions, accounts, net) = (*positions, *accounts, *net);
            events.push(Event::FinancingApplied { at, span, positions, accounts, net, root });
        }
        self.record_rollover(at);
        if self.protocol_version >= ProtocolVersion::V18 {
            self.prune_benchmark_history(self.benchmark_date(at));
        }
        self.next_rollover = self.params.as_ref().map(|params| params.rollover.next_after(at));
        task.stage = RolloverStage::Closeouts;
        if self.protocol_version >= ProtocolVersion::V6 {
            return Step::Call(Task::Closeouts(CloseoutWalk::new(Site::All)));
        }
        Step::Return(Outcome::Done)
    }

    /// Takes `charges`, `account`'s at the rollover, from its balance at once, each into house cash in turn, before
    /// `V80` each as its `Event::Financing` and from it as a derived row, and returns the account's leaf.
    fn book_charges(&mut self, account: AccountId, charges: &[Charge], events: &mut Events) -> B256 {
        let total = charges.iter().fold(Fixed::ZERO, |total, charge| total + charge.amount);
        self.accounts.get_mut(&account).expect("a charged account holds a position").balance -= total;
        let derive = self.protocol_version >= ProtocolVersion::V80;
        for charge in charges {
            self.house_cash += charge.amount;
            let row = FinancingRow { account, market: charge.market, amount: charge.amount };
            if derive { self.derived.financing.push(row) } else { events.push(row.event()) }
        }
        if derive { leaf_hash(account, charges) } else { B256::ZERO }
    }
}
