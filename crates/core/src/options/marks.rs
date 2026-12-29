//! Marking option series, and listing them.

use crate::Fixed;
use crate::engine::Engine;
use crate::market::MarketSpec;
use crate::options::{MAX_HORIZON_MS, price, vol_at};
use crate::protocol::ProtocolVersion;
use crate::types::{AssetClass, MarketId, Millis};

impl Engine {
    /// From `V104`, marks every series on `underlying` at its price from `spot`, the underlying's new
    /// mark, the surface of its expiry and the sequenced time; with `only` an expiry, only that one's.
    /// A series at or past its expiry takes its intrinsic value, which needs no surface; before it, one whose
    /// surface is missing or older than the bounds' lifetime keeps its mark. A series whose mark is unchanged
    /// is not written, so its leaf is not rehashed. The surfaces of passed expiries are dropped. Called whenever the underlying is marked, so a mark follows
    /// time at the pace the underlying's prices arrive.
    pub(crate) fn mark_options(&mut self, underlying: MarketId, spot: Fixed, only: Option<Millis>) {
        let Some(config) = self.option_config().copied() else { return };
        let now = self.now;
        let marks: Vec<(MarketId, Fixed)> = self
            .markets
            .values()
            .filter_map(|market| {
                let option = market.spec.option.as_ref().filter(|o| o.underlying == underlying)?;
                let expiry = option.expiry_ms();
                if only.is_some_and(|only| only != expiry) {
                    return None;
                }
                let mark = if expiry <= now {
                    price(option.kind, spot, option.strike, Fixed::ZERO, 0)?
                } else {
                    let surface =
                        self.options.get(underlying, expiry).filter(|s| now - s.set_at_ms <= config.surface_ttl_ms)?;
                    let vol = vol_at(&config, surface, spot, option.strike)?;
                    price(option.kind, spot, option.strike, vol, expiry - now)?
                };
                (market.mark != Some(mark)).then_some((market.spec.id, mark))
            })
            .collect();
        for (id, mark) in marks {
            self.markets.get_mut(&id).expect("found above").mark = Some(mark);
        }
        // A passed expiry's surface is never read again: its series are priced at intrinsic value.
        self.options.prune(underlying, now);
    }

    /// Checks a listing's option part: a series is listed only from `V104` under option bounds, quoted in USD with
    /// no futures contracts or weekend margin, on a listed USD underlying that is neither an option series nor a knock-out market
    /// and takes no corporate action, expiring within two years, once per underlying, kind, strike and expiry, within the series
    /// cap, and never changes what it is.
    /// Error cases:
    /// - an option field before `V104`, or while the parameters name no option bounds
    /// - a series quoted outside USD, or naming futures contracts or a weekend margin, on every listing and
    ///   relisting (`MarketSpec::validate` checks the series by itself)
    /// - a relisting that adds, removes or changes the option part, or of an underlying that stops being a USD market
    ///   taking no dividend or split
    /// - a new series naming itself, an unlisted, option, knock-out, non-USD, equity or index underlying, an expiry that has
    ///   passed or is over two years off, the same underlying, kind, strike and expiry as another market, or one
    ///   past `max_series`
    pub(crate) fn check_option_listing(&self, spec: &MarketSpec) -> Result<(), String> {
        let listed = self.markets.get(&spec.id);
        let Some(option) = &spec.option else {
            return match listed {
                Some(market) if market.spec.option.is_some() => Err("an option series stays an option series".into()),
                // An underlying stays what its series were priced on.
                Some(_) if !self.underlies_ok(spec) => Err(format!(
                    "market {} has option series, so it stays a USD market that takes no dividend or split",
                    spec.id
                )),
                _ => Ok(()),
            };
        };
        if self.protocol_version < ProtocolVersion::V104 {
            return Err(format!("an option series needs protocol {:?}", ProtocolVersion::V104));
        }
        let config = self.option_config().ok_or("the parameters name no option bounds")?;
        if !spec.quote_currency.is_usd() || !spec.contracts.is_empty() || spec.weekend_margin_bps != 0 {
            return Err("an option series is quoted in USD, with no futures contracts and no weekend margin".into());
        }
        if let Some(market) = listed {
            return if market.spec.option.as_ref() == Some(option) {
                Ok(())
            } else {
                Err("a relisting keeps an option series' underlying, kind, strike and expiry".into())
            };
        }
        let underlying = self.markets.get(&option.underlying).filter(|_| option.underlying != spec.id);
        let underlying = underlying
            .ok_or_else(|| format!("option underlying {} is not another listed market", option.underlying))?;
        if underlying.spec.option.is_some()
            || underlying.spec.knock_out().is_some()
            || !underlying.spec.quote_currency().is_usd()
        {
            return Err("an option is on a USD market that is neither an option series nor a knock-out market".into());
        }
        if underlying.spec.binary.is_some() {
            return Err("an option is not on a binary".into());
        }
        if matches!(underlying.spec.asset_class, AssetClass::Equity | AssetClass::Index) {
            return Err("an option's underlying takes no dividend or split, which would move its strike".into());
        }
        let expiry = option.expiry_ms();
        if expiry <= self.now || expiry - self.now > MAX_HORIZON_MS {
            return Err("an option expires in the future, within two years".into());
        }
        let mut series = 0u32;
        for market in self.markets.values() {
            let Some(other) = &market.spec.option else { continue };
            series += 1;
            let same = (other.underlying, other.kind, other.strike, other.expiry_ms())
                == (option.underlying, option.kind, option.strike, expiry);
            if same {
                return Err(format!("market {} already lists this option", market.spec.id));
            }
        }
        if series >= config.max_series {
            return Err(format!("{series} option series are listed, the most the bounds allow"));
        }
        Ok(())
    }

    /// Whether `spec`, a listing of a market that may underlie series, leaves it a USD market that takes no
    /// dividend or split when any series is on it.
    fn underlies_ok(&self, spec: &MarketSpec) -> bool {
        let has_series = self.markets.values().any(|m| m.spec.option.as_ref().is_some_and(|o| o.underlying == spec.id));
        !has_series
            || (spec.quote_currency.is_usd() && !matches!(spec.asset_class, AssetClass::Equity | AssetClass::Index))
    }
}
