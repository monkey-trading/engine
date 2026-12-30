//! From `V114`, the remaining-state leaf's parts whose collections have leaves of their own (`merkle::relaid`): each
//! part as before but for those collections, of which it holds only the entries `V114`'s activation has still to
//! move, none once it has run. The bounds test reads the shape the leaf takes once they have all moved.

mod books;
mod lodged;

use std::collections::BTreeMap;

use serde::{Serialize, Serializer};

use crate::election::{Election, InstalledOperator, OperatorElection, SeatedCandidate};
use crate::engine::Engine;
use crate::governance::{Governance, GovernanceConfig, MarketBaseline, ParamsBaseline, PendingChange, Restriction};
use crate::lodged::Lodged;
use crate::merkle::{Lodging, Relaid};
use crate::operator_faults::{FaultProofConfig, OperatorFaults};
use crate::protocol::ProtocolVersion;
use crate::turns::{DailyTurns, RotationSet, TakenTurn, TurnAssignment};
use crate::types::{AccountId, MarketId, Millis};

pub(super) use books::{BinaryBookRest, OperatorBoundsRest, StakingRest};
pub(super) use lodged::{CeilingRest, Keyed, ParamsRest};

/// A part of the remaining state: whole before `V114`, its rest from it.
pub(super) struct Part<'a, Whole, Rest> {
    form: Form<'a, Whole, Rest>,
    empty: bool,
}

enum Form<'a, Whole, Rest> {
    Whole(&'a Whole),
    Rest(Rest),
}

/// The election mirror but for the waiting elections moved.
#[derive(Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub(super) struct ElectionRest<'a> {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    rotation_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    last: &'a Option<Election>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prior: &'a Option<Election>,
    #[serde(skip_serializing_if = "Option::is_none")]
    seated: &'a Option<SeatedCandidate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    installed: &'a Option<InstalledOperator>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    waiting: Vec<&'a Election>,
}

/// The schedule mirror but for the rotation sets, turn assignments and refused turns moved.
#[derive(Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub(super) struct TurnsRest<'a> {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    sets: BTreeMap<u32, &'a RotationSet>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    assigned: BTreeMap<u64, &'a TurnAssignment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    in_effect: &'a Option<TurnAssignment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    taken: &'a Option<TakenTurn>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    refused: BTreeMap<u64, u32>,
}

/// The mirrored votes but for the pending changes moved.
#[derive(Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub(super) struct GovernanceRest<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    config: &'a Option<GovernanceConfig>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    pending: Vec<&'a PendingChange>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    restrictions: Option<&'a Lodged<BTreeMap<u64, Restriction>>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    turns_drawn: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    turns_from: Option<Millis>,
    #[serde(skip_serializing_if = "Option::is_none")]
    params_baseline: &'a Option<ParamsBaseline>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    market_baselines: Option<&'a Lodged<BTreeMap<MarketId, MarketBaseline>>>,
}

/// The fault proof record but for the penalised members moved.
#[derive(Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub(super) struct FaultsRest<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    config: &'a Option<FaultProofConfig>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    haircuts: BTreeMap<AccountId, Millis>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    #[cfg_attr(feature = "bounds", schemars(skip))]
    withheld: BTreeMap<AccountId, i64>,
}

impl<Whole: Serialize, Rest: Serialize> Serialize for Part<'_, Whole, Rest> {
    /// As the whole part, or its rest.
    /// Error cases:
    /// - the serializer refuses the part
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.form {
            Form::Whole(whole) => whole.serialize(serializer),
            Form::Rest(rest) => rest.serialize(serializer),
        }
    }
}

#[cfg(feature = "bounds")]
impl<Whole, Rest: schemars::JsonSchema> schemars::JsonSchema for Part<'_, Whole, Rest> {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        Rest::schema_name()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        Rest::json_schema(generator)
    }
}

impl<Whole, Rest> Part<'_, Whole, Rest> {
    /// Whether the part holds nothing, so the remaining-state leaf leaves it out.
    pub(super) fn is_empty(&self) -> bool {
        self.empty
    }
}

impl Engine {
    /// The entries of a moved collection that `V114`'s activation has still to move, `relaid` naming each one's leaf:
    /// none once the activation has run, read with no walk of the collection.
    fn unmoved<I: Iterator>(&self, entries: I, relaid: impl Fn(&I::Item) -> Relaid) -> impl Iterator<Item = I::Item> {
        let moving = self.relayout.is_some();
        entries.take_while(move |_| moving).filter(move |entry| !self.is_relaid(relaid(entry)))
    }

    /// The election mirror's part of the remaining-state leaf.
    pub(super) fn election_part(&self) -> Part<'_, OperatorElection, ElectionRest<'_>> {
        let whole = &self.operator_election;
        if self.protocol_version < ProtocolVersion::V114 {
            return Part { form: Form::Whole(whole), empty: whole.is_default() };
        }
        let rest = ElectionRest {
            rotation_enabled: whole.rotation_enabled,
            last: &whole.last,
            prior: &whole.prior,
            seated: &whole.seated,
            installed: &whole.installed,
            waiting: self.unmoved(whole.waiting.iter(), |election| Relaid::Election(election.epoch)).collect(),
        };
        let empty = !rest.rotation_enabled
            && [rest.last.is_none(), rest.prior.is_none(), rest.seated.is_none(), rest.installed.is_none()]
                .iter()
                .all(|none| *none)
            && rest.waiting.is_empty();
        Part { form: Form::Rest(rest), empty }
    }

    /// The schedule mirror's part of the remaining-state leaf.
    pub(super) fn turns_part(&self) -> Part<'_, DailyTurns, TurnsRest<'_>> {
        let whole = &self.daily_turns;
        if self.protocol_version < ProtocolVersion::V114 {
            return Part { form: Form::Whole(whole), empty: whole.is_default() };
        }
        let rest = TurnsRest {
            sets: self
                .unmoved(whole.sets.iter(), |(id, _)| Relaid::RotationSet(**id))
                .map(|(id, set)| (*id, set))
                .collect(),
            assigned: (self.unmoved(whole.assigned.iter(), |(turn, _)| Relaid::Assignment(**turn)))
                .map(|(turn, assigned)| (*turn, assigned))
                .collect(),
            in_effect: &whole.in_effect,
            taken: &whole.taken,
            refused: (self.unmoved(whole.refused.iter(), |(turn, _)| Relaid::RefusedTurn(**turn)))
                .map(|(turn, set)| (*turn, *set))
                .collect(),
        };
        let empty = rest.sets.is_empty()
            && rest.assigned.is_empty()
            && rest.in_effect.is_none()
            && rest.taken.is_none()
            && rest.refused.is_empty();
        Part { form: Form::Rest(rest), empty }
    }

    /// The fault proof record's part of the remaining-state leaf.
    pub(super) fn faults_part(&self) -> Part<'_, OperatorFaults, FaultsRest<'_>> {
        let whole = &self.operator_faults;
        if self.protocol_version < ProtocolVersion::V114 {
            return Part { form: Form::Whole(whole), empty: whole.is_default() };
        }
        let rest = FaultsRest {
            config: &whole.config,
            haircuts: self
                .unmoved(whole.haircuts.iter(), |(id, _)| Relaid::Fault(**id))
                .map(|(id, at)| (*id, *at))
                .collect(),
            withheld: (self.unmoved(whole.withheld.iter(), |(id, _)| Relaid::Fault(**id)))
                .map(|(id, bps)| (*id, *bps))
                .collect(),
        };
        let empty = rest.config.is_none() && rest.haircuts.is_empty() && rest.withheld.is_empty();
        Part { form: Form::Rest(rest), empty }
    }

    /// The mirrored votes' part of the remaining-state leaf.
    pub(super) fn governance_part(&self) -> Part<'_, Governance, GovernanceRest<'_>> {
        let whole = &self.governance;
        if self.protocol_version < ProtocolVersion::V114 {
            return Part { form: Form::Whole(whole), empty: whole.is_default() };
        }
        let rest = GovernanceRest {
            config: &whole.config,
            pending: self.unmoved(whole.pending.iter(), |change| Relaid::Pending(change.proposal)).collect(),
            restrictions: self.unlodged(&whole.restrictions, Lodging::Restrictions, BTreeMap::is_empty),
            turns_drawn: whole.turns_drawn,
            turns_from: whole.turns_from,
            params_baseline: &whole.params_baseline,
            market_baselines: self.unlodged(&whole.market_baselines, Lodging::MarketBaselines, BTreeMap::is_empty),
        };
        let empty = rest.config.is_none()
            && rest.pending.is_empty()
            && rest.restrictions.is_none()
            && !rest.turns_drawn
            && rest.turns_from.is_none()
            && rest.params_baseline.is_none()
            && rest.market_baselines.is_none();
        Part { form: Form::Rest(rest), empty }
    }
}
