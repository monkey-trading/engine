//! The binary parameters' own notice and change rules: they move by a notice of seven days from the operator while
//! rotation is off and by a passed vote while votes govern, never at once, but for a cap or ceiling lowered, which
//! needs neither. A cap raised stays within twice the value the parameters launched with. From `V114` they name only
//! listed markets, and binary state is kept for at most `MAX_UNDERLYINGS` underlyings at once: an underlying's
//! volatility level, weekly step and listing horizon go once neither the parameters nor a listed series names it.

use std::collections::BTreeSet;

use super::{BinaryExpiry, BinaryParams, MAX_UNDERLYINGS};
use crate::engine::Engine;
use crate::merkle::Relaid;
use crate::operator_bounds::ParamsNotice;
use crate::options::spend_options_notice;
use crate::params::ProtocolParams;
use crate::protocol::ProtocolVersion;
use crate::types::MarketId;

/// The most a cap or ceiling may be raised to, in units of its launch value.
const RAISE_LIMIT: i64 = 2;

/// Whether `new` differs from `old` in no more than the caps and ceilings of its expiries, each at or below its old
/// value.
fn only_lowers_caps(new: &BinaryParams, old: &BinaryParams) -> bool {
    let masked = |expiry: &BinaryExpiry, of: &BinaryExpiry| BinaryExpiry {
        max_strike_payout_tenth_bps: of.max_strike_payout_tenth_bps,
        max_expiry_payout_tenth_bps: of.max_expiry_payout_tenth_bps,
        max_strike_payout_usdc: of.max_strike_payout_usdc,
        ..expiry.clone()
    };
    let lowered = |expiry: &BinaryExpiry, of: &BinaryExpiry| {
        expiry.max_strike_payout_tenth_bps <= of.max_strike_payout_tenth_bps
            && expiry.max_expiry_payout_tenth_bps <= of.max_expiry_payout_tenth_bps
            && expiry.max_strike_payout_usdc <= of.max_strike_payout_usdc
    };
    new.price_tick_bps == old.price_tick_bps
        && new.underlyings.len() == old.underlyings.len()
        && new.underlyings.iter().zip(&old.underlyings).all(|(new, old)| {
            new.expiries.len() == old.expiries.len()
                && new.expiries.iter().zip(&old.expiries).all(|(a, b)| lowered(a, b) && masked(a, b) == *b)
                && crate::binary::BinaryUnderlying { expiries: Vec::new(), ..new.clone() }
                    == crate::binary::BinaryUnderlying { expiries: Vec::new(), ..old.clone() }
        })
}

impl Engine {
    /// From `V114`, checks `binaries` name only listed markets and, with the underlyings of the series listed, leave no
    /// more than `MAX_UNDERLYINGS` underlyings holding binary state.
    /// Error cases:
    /// - from `V114`, an underlying that is not a listed market, or more than `MAX_UNDERLYINGS` underlyings in all
    fn check_binary_underlyings(&self, binaries: &BinaryParams) -> Result<(), String> {
        if self.protocol_version < ProtocolVersion::V114 {
            return Ok(());
        }
        if let Some(unlisted) = binaries.underlyings.iter().find(|terms| !self.markets.contains_key(&terms.market)) {
            return Err(format!("binary parameters name market {}, which is not listed", unlisted.market));
        }
        if self.binary_holders(Some(binaries)).len() > MAX_UNDERLYINGS {
            return Err(format!("binary state is kept for at most {MAX_UNDERLYINGS} underlyings"));
        }
        Ok(())
    }

    /// The underlyings holding binary state under `binaries`: those it names and those of the series listed.
    fn binary_holders(&self, binaries: Option<&BinaryParams>) -> BTreeSet<MarketId> {
        let named = binaries.into_iter().flat_map(|params| params.underlyings.iter().map(|terms| terms.market));
        let listed = self.markets.values().filter_map(|market| market.spec.binary.as_ref().map(|b| b.underlying));
        named.chain(listed).collect()
    }

    /// From `V114`, drops each underlying's volatility level, weekly step and listing horizon once neither the
    /// parameters nor a listed series names it, and its settlement windows once no listed series names it.
    pub(crate) fn prune_binary_state(&mut self) {
        if self.protocol_version < ProtocolVersion::V114 {
            return;
        }
        let holders = self.binary_holders(self.binary_params());
        self.binaries.levels.retain(|underlying, _| holders.contains(underlying));
        self.binaries.week_steps.retain(|underlying, _| holders.contains(underlying));
        self.binaries.listed_until.retain(|underlying, _| holders.contains(underlying));
        // A window of an underlying that lists no series settles none, as one a ladder that listed nothing counted
        // before `V114` does.
        let listing: BTreeSet<MarketId> = self.binary_holders(None);
        self.binaries.windows.retain(|underlying, _| listing.contains(underlying));
    }

    /// Records the parameters binaries are launched with, once they name some under `V107`, and the first terms of
    /// each underlying and expiry kind the parameters name later, which stay its baseline if it is removed and
    /// named again.
    pub(crate) fn record_launch_binaries(&mut self) {
        let Some(named) = self.params.as_ref().and_then(|params| params.binaries.clone()) else { return };
        if self.protocol_version < ProtocolVersion::V107 {
            return;
        }
        // From `V114` each underlying's terms have a leaf of their own (`merkle::relaid`).
        let markets: Vec<MarketId> = named.underlyings.iter().map(|terms| terms.market).collect();
        self.changed.relaid.extend(markets.into_iter().map(Relaid::Launch));
        let Some(launch) = self.binaries.launch.as_mut() else {
            self.binaries.launch = Some(named);
            return;
        };
        for underlying in named.underlyings {
            let at = launch.underlyings.iter().position(|held| held.market == underlying.market);
            let Some(at) = at else {
                launch.underlyings.push(underlying);
                continue;
            };
            for expiry in underlying.expiries {
                if launch.underlyings[at].expiry(expiry.kind).is_none() {
                    launch.underlyings[at].expiries.push(expiry);
                }
            }
        }
    }

    /// For an activation to `version`: records the launch parameters if `V107` is crossed over parameters naming them.
    pub(crate) fn start_binaries(&mut self, version: ProtocolVersion) {
        if self.protocol_version < ProtocolVersion::V107 && version >= ProtocolVersion::V107 {
            self.binaries.launch = self.params.as_ref().and_then(|params| params.binaries.clone());
        }
    }

    /// Checks the binary parameters a notice names, if any.
    /// Error cases:
    /// - before `V107`
    /// - parameters `BinaryParams::validate` refuses, or a cap raised past twice its launch value
    pub(crate) fn check_binaries_notice(&self, binaries: Option<&BinaryParams>) -> Result<(), String> {
        let Some(binaries) = binaries else { return Ok(()) };
        if self.protocol_version < ProtocolVersion::V107 {
            return Err(format!("a binary parameters notice needs protocol {:?}", ProtocolVersion::V107));
        }
        binaries.validate()?;
        self.check_caps_within_launch(binaries)
    }

    /// Checks no cap or ceiling of `binaries` is more than twice the launch value of the same underlying and kind.
    /// Error cases:
    /// - a payout cap or USDC ceiling above twice its launch value
    fn check_caps_within_launch(&self, binaries: &BinaryParams) -> Result<(), String> {
        let Some(launch) = &self.binaries.launch else { return Ok(()) };
        for underlying in &binaries.underlyings {
            let Some(launched) = launch.underlying(underlying.market) else { continue };
            for expiry in &underlying.expiries {
                let Some(base) = launched.expiry(expiry.kind) else { continue };
                if expiry.max_strike_payout_tenth_bps > base.max_strike_payout_tenth_bps * RAISE_LIMIT
                    || expiry.max_expiry_payout_tenth_bps > base.max_expiry_payout_tenth_bps * RAISE_LIMIT
                    || expiry.max_strike_payout_usdc > base.max_strike_payout_usdc.mul_int(RAISE_LIMIT)
                {
                    return Err("a binary payout cap is raised to at most twice its launch value".into());
                }
            }
        }
        Ok(())
    }

    /// From `V107`, checks parameters change the binary parameters, or name them where none were named, only to those a
    /// notice names whose time has come, or by lowering caps and ceilings alone. Before `V107` a ladder cannot list, so
    /// they change freely, for the activation to take up. A `voted` change's notice is its vote's.
    /// Error cases:
    /// - from `V107`, changed parameters that fail `BinaryParams::validate` or name a cap past twice its launch value
    /// - from `V107`, unless `voted` or only lowering caps, changed parameters no notice names, or whose notice takes
    ///   effect later than the sequenced time or has lapsed
    pub(crate) fn check_binaries_change(
        &self,
        binaries: &Option<BinaryParams>,
        current: &Option<BinaryParams>,
        voted: bool,
    ) -> Result<(), String> {
        if binaries == current || self.protocol_version < ProtocolVersion::V107 {
            return Ok(());
        }
        if let Some(named) = binaries {
            self.check_caps_within_launch(named)?;
            self.check_binary_underlyings(named)?;
        }
        if voted || matches!((binaries, current), (Some(new), Some(old)) if only_lowers_caps(new, old)) {
            return Ok(());
        }
        let named = binaries.as_ref();
        match self.operator_bounds.notice.as_ref().filter(|n| n.binaries.as_deref() == named && named.is_some()) {
            None => Err("a binary parameters change needs a notice of at least seven days".into()),
            Some(notice) => self.check_notice_in_force(notice.effective_at, "the binary parameters change"),
        }
    }
}

/// Spends a notice's option bounds and binary parameters once the parameters that apply them take effect.
pub(crate) fn spend_series_notices(notice: &mut ParamsNotice, before: &ProtocolParams, applied: &ProtocolParams) {
    spend_options_notice(notice, &before.options, &applied.options);
    if applied.binaries != before.binaries && notice.binaries.as_deref() == applied.binaries.as_ref() {
        notice.binaries = None;
    }
}
