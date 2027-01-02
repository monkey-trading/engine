//! From `V122`, a listing notice's and a relisting's change to a listed market's sources (`market::sources`), held to
//! a notice or a vote.
//!
//! A notice that sets sources, `ListingNotice::sources`, must set at least one. The notice's sources are checked
//! together with the contracts and price rules that the same notice sets, against the listing the notice would leave
//! (`noticed_listing`).

use crate::engine::Engine;
use crate::listing_bounds::ListingNotice;
use crate::market::MarketSpec;
use crate::protocol::ProtocolVersion;

impl Engine {
    /// Checks the sources a notice names, from `V122`: some, which `noticed`, the listing the notice leaves, takes.
    /// Error cases:
    /// - sources before `V122`, or none
    /// - a listing `noticed` that `MarketSpec::validate` refuses
    pub(super) fn check_sources_notice(&self, notice: &ListingNotice, noticed: &MarketSpec) -> Result<(), String> {
        let Some(sources) = &notice.sources else { return Ok(()) };
        if self.protocol_version < ProtocolVersion::V122 {
            return Err(format!("a sources notice needs protocol {:?}", ProtocolVersion::V122));
        }
        if sources.is_empty() {
            return Err("a sources notice names at least one source".into());
        }
        noticed.validate()
    }

    /// Checks a relisting's change to a listed market's sources, from `V122`: unless `voted`, named by a notice in
    /// force. A relisting naming none of a market that names them is refused before (`Engine::check_listing_sources`),
    /// and the listing's validation holds any it names to the market's price rules and contracts. Returns whether a
    /// notice's value is spent.
    /// Error cases:
    /// - unless `voted`, a change no notice in force names
    pub(super) fn check_sources_change(
        &self,
        spec: &MarketSpec,
        listed: &MarketSpec,
        notice: Option<&ListingNotice>,
        voted: bool,
    ) -> Result<bool, String> {
        if self.protocol_version < ProtocolVersion::V122 || spec.sources == listed.sources || voted {
            return Ok(false);
        }
        let named = notice.filter(|notice| notice.sources.as_ref() == Some(&spec.sources));
        self.check_noticed(spec.id, "source", named)?;
        Ok(true)
    }
}

/// The listing a notice's values are checked against: `listed`, or from `V122`, when the notice names sources, `listed`
/// with those sources and the contracts and price rules the notice names beside them, which the sources must map and
/// meet together.
pub(super) fn noticed_listing(listed: &MarketSpec, notice: &ListingNotice) -> MarketSpec {
    match &notice.sources {
        None => listed.clone(),
        Some(sources) => MarketSpec {
            sources: sources.clone(),
            contracts: notice.contracts.clone().unwrap_or_else(|| listed.contracts.clone()),
            price_rules: notice.price_rules.unwrap_or(listed.price_rules),
            ..listed.clone()
        },
    }
}
