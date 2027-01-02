//! Per-market state: the listing, venue quotes, marks, client position totals, resting orders,
//! stress, and a futures market's roll position; and each market's session and live FX index.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::engine::Engine;
use crate::event::{Event, Events, Reject};
use crate::fixed::Rounding;
use crate::futures::FuturesState;
use crate::lazy::Lazy;
use crate::levels::TrailPeaks;
use crate::market::{LazySpec, MarketSpec};
use crate::pre_open::PreOpen;
use crate::price::{Index, SourceQuote};
use crate::protocol::ProtocolVersion;
use crate::stress::StressState;
use crate::types::{AccountId, MarketId, Millis, OrderId};
use crate::weekend::WeekendGap;

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct MarketState {
    /// The listing, which a micro-step's witness gives encoded until a unit reads it (`LazySpec`).
    #[cfg_attr(feature = "bounds", schemars(with = "MarketSpec"))]
    pub spec: LazySpec,
    /// The venue quotes, which a micro-step's witness gives encoded until a unit reads them (`Lazy`).
    #[cfg_attr(feature = "bounds", schemars(with = "BTreeMap<String, SourceQuote>"))]
    pub quotes: Lazy<BTreeMap<String, SourceQuote>>,
    pub open: bool,
    pub reduce_only: bool,
    /// Last index mid marked while the market and its FX market had a price. Positions are marked
    /// here, including while the market is closed or its FX market has no price.
    pub mark: Option<Fixed>,
    /// Last index of the FX market that could convert this market's quote currency: what its
    /// positions are valued at in USD. `None` for a USD market, and left out of the encoding then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_mark: Option<Fixed>,
    /// Sum of client position qty; the house holds the opposite.
    pub client_qty: Fixed,
    /// Sum of client `entry * qty`, so unrealised PnL is O(1) per market.
    pub client_cost: Fixed,
    pub stress: StressState,
    /// Resting orders in time priority.
    pub resting: BTreeMap<OrderId, AccountId>,
    /// From `V12`, the index the mark, stress, resting orders, and close-outs were last processed
    /// at, or `None` once the market cannot deal: closed, with no valid index, or with no FX price.
    /// Left out of the encoding while `None`, so roots before `V12` do not change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processed_index: Option<Index>,
    /// From `V21`, where a market priced from futures stands in its roll order. `None` for any other
    /// market, and left out of the encoding then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub futures: Option<FuturesState>,
    /// A failed action prevents dealing on books that need operator intervention.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub corporate_action_blocked: bool,
    /// Quotes stamped before the most recent split are in the previous share units.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_split_at: Option<Millis>,
    /// From `V60`, the next or current weekend gap of a market with a weekend margin (`weekend`), or,
    /// when none starts within a search, its frontier. `None` for any other market, and left out of
    /// the encoding then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekend: Option<WeekendGap>,
    /// From `V96`, the record highs and lows the market's trailing stops follow (`levels::peaks`). Left out
    /// of the encoding while the market holds none.
    #[serde(default, skip_serializing_if = "TrailPeaks::is_empty")]
    pub trail_peaks: TrailPeaks,
    /// From `V97`, the sum over the market's guaranteed stops of the position's units times the stop's level, in
    /// the market's quote currency (`guaranteed_stop`): what the caps on their worst-case shortfall read. Left
    /// out of the encoding while zero.
    #[serde(default, skip_serializing_if = "Fixed::is_zero")]
    pub guaranteed_notional: Fixed,
    /// From `V107`, what the holders of yes contracts in a binary market have paid in for the contracts they hold,
    /// less what has come back, and the same for no contracts: the premiums the house keeps against its payout.
    /// Left out of the encoding while zero.
    #[serde(default, skip_serializing_if = "Fixed::is_zero")]
    pub binary_yes_paid: Fixed,
    #[serde(default, skip_serializing_if = "Fixed::is_zero")]
    pub binary_no_paid: Fixed,
    /// From `V107`, the accounts holding contracts of a binary market, so that its settlement reads only them: an
    /// index the account leaves hold, which `Engine::rebuild_resting` rebuilds from the accounts' holdings, as it does
    /// the resting orders. Left out of the encoding while empty.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub binary_holders: std::collections::BTreeSet<crate::types::AccountId>,
    /// From `V112`, the market's pre-open window, until its reopening (`pre_open`). Left out of the encoding while
    /// it is in none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_open: Option<PreOpen>,
    /// From `V116`, the accounts holding a position in the market or, in a binary market, its contracts, which its leaf
    /// commits so a step tests the market for positions, and counts a strike's holders left, without reading the
    /// accounts (`witness`). Left out of the encoding while zero.
    #[serde(default, skip_serializing_if = "is_zero_count")]
    pub holders: u32,
}

/// Whether a count is zero, for the encoding to leave it out.
fn is_zero_count(count: &u32) -> bool {
    *count == 0
}

impl Clone for MarketState {
    /// A copy whose spec and quotes stay encoded while this one's are (`Lazy::duplicate`).
    fn clone(&self) -> Self {
        // Every field is named, so a field added to the state fails to compile until it is copied.
        let MarketState {
            spec,
            quotes,
            open,
            reduce_only,
            mark,
            fx_mark,
            client_qty,
            client_cost,
            stress,
            resting,
            processed_index,
            futures,
            corporate_action_blocked,
            last_split_at,
            weekend,
            trail_peaks,
            guaranteed_notional,
            binary_yes_paid,
            binary_no_paid,
            binary_holders,
            pre_open,
            holders,
        } = self;
        MarketState {
            spec: spec.duplicate(),
            quotes: quotes.duplicate(),
            open: *open,
            reduce_only: *reduce_only,
            mark: *mark,
            fx_mark: *fx_mark,
            client_qty: *client_qty,
            client_cost: *client_cost,
            stress: stress.clone(),
            resting: resting.clone(),
            processed_index: *processed_index,
            futures: futures.clone(),
            corporate_action_blocked: *corporate_action_blocked,
            last_split_at: *last_split_at,
            weekend: *weekend,
            trail_peaks: trail_peaks.clone(),
            guaranteed_notional: *guaranteed_notional,
            binary_yes_paid: *binary_yes_paid,
            binary_no_paid: *binary_no_paid,
            binary_holders: binary_holders.clone(),
            pre_open: *pre_open,
            holders: *holders,
        }
    }
}

impl MarketState {
    /// Counts `moved` more holders, as `holders` keeps them from `V116`.
    pub(crate) fn count_holders(&mut self, moved: i64) {
        self.holders = u32::try_from(i64::from(self.holders) + moved).expect("a market's holders are counted");
    }

    /// A newly listed market: closed until its first session check, with no price or positions.
    pub(crate) fn new(spec: MarketSpec) -> Self {
        MarketState {
            spec: LazySpec::new(spec),
            quotes: Lazy::new(BTreeMap::new()),
            open: false,
            reduce_only: false,
            mark: None,
            fx_mark: None,
            client_qty: Fixed::ZERO,
            client_cost: Fixed::ZERO,
            stress: StressState::default(),
            resting: BTreeMap::new(),
            processed_index: None,
            futures: None,
            corporate_action_blocked: false,
            last_split_at: None,
            weekend: None,
            trail_peaks: TrailPeaks::default(),
            guaranteed_notional: Fixed::ZERO,
            binary_yes_paid: Fixed::ZERO,
            binary_no_paid: Fixed::ZERO,
            binary_holders: std::collections::BTreeSet::new(),
            pre_open: None,
            holders: 0,
        }
    }

    /// `amount` in this market's quote currency, in USD at its FX mark, rounded as `rounding` says.
    pub fn usd_at_mark(&self, amount: Fixed, rounding: Rounding) -> Fixed {
        self.spec.quote_currency().to_usd(amount, self.fx_mark, rounding)
    }

    /// Clients' unrealised PnL at the mark on `client_qty` held at `client_cost`, in USD, as `Engine::house_nav`
    /// counts this market's: the mark times the quantity, truncated, less the cost, whose conversion to USD rounds
    /// up. `None` before its first mark.
    pub(crate) fn clients_upnl_at_mark(&self, client_qty: Fixed, client_cost: Fixed) -> Option<Fixed> {
        self.mark.map(|mark| self.usd_at_mark(mark.mul(client_qty) - client_cost, Rounding::Up))
    }
}

impl Engine {
    /// Refreshes every market's session, so opens and closes fire even without price traffic.
    /// From `V112` a closure since every session was last brought up reads as shut first, so the market reopens
    /// through a window (`Engine::enter_crossed_closures`), and the time is kept (`Engine::sessions_at`).
    pub(crate) fn refresh_all_sessions(&mut self, events: &mut Events) {
        self.enter_crossed_closures(events);
        let ids: Vec<MarketId> = self.markets.keys().copied().collect();
        for market_id in ids {
            self.refresh_session(market_id, events);
        }
        if self.protocol_version >= ProtocolVersion::V112 {
            self.sessions_at = Some(self.now);
        }
    }

    /// Rebuilds each market's index of resting orders, `MarketState::resting`, from its accounts' orders, and its
    /// holders of binary contracts from their holdings,
    /// which the state root holds as order leaves while the market leaf leaves the index out. A state the
    /// root alone vouches for, such as a daily snapshot's, takes its index from here, so a source that
    /// dropped an order from the index, or added one, cannot change what the state does. Call it before
    /// `restore_indexes`, whose trigger index reads it.
    pub fn rebuild_resting(&mut self) {
        let mut rebuilt = self.orders_by_market();
        let mut holders: BTreeMap<MarketId, std::collections::BTreeSet<AccountId>> = BTreeMap::new();
        for (account, held) in self.accounts.iter() {
            for (market, _) in held.binaries.given() {
                holders.entry(*market).or_default().insert(*account);
            }
        }
        // Over the markets that a step's witness gives. Each market's index holds the orders that the witness gives,
        // which may be only some of a market's orders. A read of a market's book therefore ends the step while any
        // account's orders are left out (`HotIndexes::refuse_orders_left_out`).
        for (id, market) in self.markets.given_mut() {
            market.resting = rebuilt.remove(id).unwrap_or_default();
            market.binary_holders = holders.remove(id).unwrap_or_default();
        }
    }

    /// Whether each market's index of resting orders is the one `rebuild_resting` gives it, order by order
    /// and market by market: a check for tests.
    #[doc(hidden)]
    pub fn resting_matches_orders(&self) -> bool {
        let rebuilt = self.orders_by_market();
        self.markets
            .iter()
            .all(|(id, market)| rebuilt.get(id).map_or(market.resting.is_empty(), |held| *held == market.resting))
    }

    /// The accounts' orders, each under its market and order id.
    fn orders_by_market(&self) -> BTreeMap<MarketId, BTreeMap<OrderId, AccountId>> {
        let mut by_market: BTreeMap<MarketId, BTreeMap<OrderId, AccountId>> = BTreeMap::new();
        for (account, held) in self.accounts.iter() {
            // Over the orders a step's witness gives (`account::Held`).
            for (order_id, order) in held.orders.given() {
                by_market.entry(order.market).or_default().insert(*order_id, *account);
            }
        }
        by_market
    }
}

impl Engine {
    /// Whether a market takes no new risk: its own flag, every market's, or from `V56` a restriction; from `V103` a
    /// knock-out market also takes none while its underlying takes none, since its fills open the underlying's risk.
    pub fn is_reduce_only(&self, market: &MarketState) -> bool {
        let own = market.reduce_only || self.global_reduce_only || self.governance.reduce_only(market.spec.id());
        own || self.knock_out_spec(market.spec.id()).is_some_and(|knock_out| {
            let root = &self.markets[&knock_out.underlying];
            root.reduce_only || self.governance.reduce_only(root.spec.id())
        })
    }

    /// Updates a market's open flag from its schedule, emitting the transition. Before `V17` an
    /// open cleared the market's move window; from `V17` the window survives the halt, so prices
    /// observed within it before the halt still count after the reopening. From `V112` a market reads
    /// as shut while its pre-open window runs (`Engine::refresh_pre_open`).
    pub(crate) fn refresh_session(&mut self, market_id: MarketId, events: &mut Events) {
        let now = self.now;
        let Some(market) = self.markets.get(&market_id) else { return };
        let scheduled =
            !market.spec.derived_mark() && market.spec.schedule().is_open(now) && !market.corporate_action_blocked;
        let open = match self.protocol_version >= ProtocolVersion::V112 {
            true => self.refresh_pre_open(market_id, scheduled, events),
            false => scheduled,
        };
        let market = &self.markets[&market_id];
        if open == market.open {
            return;
        }
        let market = self.markets.get_mut(&market_id).expect("found above");
        market.open = open;
        if open {
            if self.protocol_version < ProtocolVersion::V17 {
                market.stress.move_ref = None;
                market.stress.move_window.clear();
            }
            events.push(Event::MarketOpened { market: market_id });
        } else {
            events.push(Event::MarketClosed { market: market_id });
        }
    }

    /// From `V21`, drops the quotes each market holds from before `last_now`, the previous command's
    /// time, wherever the market was not open throughout since: a close between two commands,
    /// observed or not, leaves no quote from before it, so the first index after an open comes from
    /// quotes stamped after it. Quotes stored by this command passed `MarketState::in_session`, so
    /// none of them predates the closure. From `V33`, a gap longer than the market's freshness window
    /// checks for a closure only within that window after `last_now` and at `now`: later, every quote
    /// held from before the gap is stale and cannot price, at `now` or at a catch-up boundary between.
    pub(crate) fn drop_quotes_across_closures(&mut self, last_now: Millis) {
        let now = self.now;
        let bounded = self.protocol_version >= ProtocolVersion::V33;
        let ids: Vec<MarketId> = self
            .markets
            .iter()
            // A market holding no quote that old reads nothing of its spec.
            .filter(|(_, market)| {
                market.holds_quotes_to(last_now) && {
                    let schedule = market.spec.schedule();
                    let window = market.spec.price_rules().max_age_ms;
                    if bounded && now - last_now > window {
                        !(schedule.open_throughout(last_now, last_now + window) && schedule.is_open(now))
                    } else {
                        !schedule.open_throughout(last_now, now)
                    }
                }
            })
            .map(|(id, _)| *id)
            .collect();
        for market_id in ids {
            self.markets.get_mut(&market_id).expect("listed").drop_quotes_to(last_now);
        }
    }
}

impl Engine {
    /// The FX index a fill in `market_id` converts at now: its FX market's live index, or `None` for
    /// a USD market.
    /// Error cases:
    /// - the FX market's schedule is closed at the sequenced time, or it has no valid index, or one
    ///   that cannot convert the currency
    /// - the market has no FX mark yet, so a position in it could not be valued
    pub fn live_fx(&self, market_id: MarketId) -> Result<Option<Fixed>, Reject> {
        let market = &self.markets[&market_id];
        let currency = market.spec.quote_currency();
        let Some(fx_market) = currency.fx_market() else { return Ok(None) };
        // Listing checks the FX market is listed, and no market is ever removed.
        let fx = self.markets.get(&fx_market).expect("an FX market is listed before markets that use it");
        let no_price = Reject::NoFxPrice { fx_market };
        // The schedule, not the stored flag, which only the FX market's own commands refresh.
        if !fx.spec.schedule().is_open(self.now) || market.fx_mark.is_none() {
            return Err(no_price);
        }
        match fx.index(self.now) {
            Ok(index) if currency.converts_at(index.mid) => Ok(Some(index.mid)),
            _ => Err(no_price),
        }
    }
}
