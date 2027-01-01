//! A pending action's capture at its previous close, as a walk: the event naming how many hold its market, then from
//! `V118` each holder's quantity into the holder's own leaf (`holdings`), one a unit in account order, the count in
//! the action's leaf first. Before `V118` the snapshot is the action's own, written at once.

use std::collections::BTreeMap;
use std::ops::Not;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::closeout::Site;
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::machine::work::{Outcome, Step};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId};

/// The capture of action `id`, on `market`, under way.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CaptureWalk {
    pub(crate) id: String,
    pub(crate) market: MarketId,
    /// Whether its event is out and its count in the action's leaf.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub(crate) begun: bool,
    /// The last holder it captured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) after: Option<AccountId>,
}

impl CaptureWalk {
    /// The capture of action `id` on `market`, not begun.
    pub(crate) fn new(id: String, market: MarketId) -> Self {
        Self { id, market, begun: false, after: None }
    }
}

impl Engine {
    /// One step of a capture: first its event, with how many hold the market, and from `V118` the count in the
    /// action's leaf; then the next holder's quantity into its leaf, a unit's end; once none is left, nothing more.
    /// Before `V118` the first step writes the whole snapshot into the action.
    pub(crate) fn step_capture(&mut self, task: &mut CaptureWalk, events: &mut Events, stepping: bool) -> Step {
        self.ensure_hot_indexes();
        if !task.begun {
            task.begun = true;
            // Before `V118` the snapshot is the market's holders index, which must hold every holder given.
            if self.protocol_version < ProtocolVersion::V118 {
                self.require_decided(task.market);
            }
            let holders = self.hot_indexes.as_ref().expect("built above").holders.get(&task.market);
            // From `V116` the market's leaf counts its holders, so a step counts them without reading their accounts.
            let accounts = match self.markets.get(&task.market) {
                Some(state) if self.protocol_version >= ProtocolVersion::V116 => state.holders as usize,
                _ => holders.map_or(0, |holders| holders.len()),
            };
            let (id, market, at) = (task.id.clone(), task.market, self.now);
            events.push(Event::CorporateEntitlementsCaptured { id, market, at, accounts });
            let relaid = self.protocol_version >= ProtocolVersion::V118;
            let snapshot: Option<BTreeMap<AccountId, _>> = (!relaid).then(|| {
                let held = holders.into_iter().flatten();
                held.filter_map(|account| Some((*account, self.held_quantity(*account, task.market)?))).collect()
            });
            let Some(pending) = self.corporate_actions.get_mut(&task.id) else { return Step::Return(Outcome::Done) };
            match snapshot {
                Some(snapshot) => {
                    pending.quantities = Some(snapshot);
                    return Step::Return(Outcome::Done);
                }
                None => pending.holders = Some(accounts as u64),
            }
        }
        loop {
            let Some(account) = self.next_holder(&Site::Market(task.market), task.after) else {
                return Step::Return(Outcome::Done);
            };
            task.after = Some(account);
            if let Some(quantity) = self.held_quantity(account, task.market) {
                self.corporate_holdings.insert((task.id.clone(), account), quantity);
            }
            if stepping {
                return Step::Yield;
            }
        }
    }

    /// The quantity `account` holds in `market`, if it holds a position there.
    fn held_quantity(&self, account: AccountId, market: MarketId) -> Option<Fixed> {
        Some(self.accounts.get(&account)?.positions.get(&market)?.qty)
    }
}
