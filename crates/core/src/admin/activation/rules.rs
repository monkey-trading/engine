//! The steps that start the rule sets of the versions from `V52` on, each when the activation crosses its version,
//! in the order replay depends on. Each that walks the markets, the listings ceiling adoptions bind, the accounts, the
//! markout spreads or the sub-accounts takes one a unit.

use std::ops::Bound;

use crate::admin::activation::{Member, Migration, MigrationStep, StepFlow};
use crate::engine::Engine;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId};

impl Engine {
    /// Runs one unit of a rule-set step.
    pub(super) fn rule_step(&mut self, migration: &mut Migration) -> StepFlow {
        use MigrationStep as S;
        let (from, to) = (migration.from, migration.to);
        let crossed = move |version| from < version && to >= version;
        let params = self.params.is_some();
        match migration.step {
            S::SizeMultipliers if crossed(ProtocolVersion::V52) => self.raise_launch_multipliers(),
            S::LaunchBands if crossed(ProtocolVersion::V52) => {
                return self.each_market(migration, Engine::start_launch_bands);
            }
            S::KeptNotices => self.carry_kept_notices(to),
            S::ScoreMarkouts if crossed(ProtocolVersion::V54) => {
                return if self.pop_markout().is_some() { StepFlow::More } else { StepFlow::Next };
            }
            S::MarkoutFloors if crossed(ProtocolVersion::V54) => {
                return self.each_market(migration, Engine::floor_markouts);
            }
            S::ToxicityScores if crossed(ProtocolVersion::V54) => {
                return self.each_account(migration, Engine::clear_toxicity);
            }
            S::ScoreTiers if crossed(ProtocolVersion::V54) => self.start_score_tiers(),
            S::BoundListings if crossed(ProtocolVersion::V58) => {
                return self.each_bound_listing(migration, Engine::floor_bound_listing, Engine::floor_pending_listing);
            }
            S::MarkoutIntervals if crossed(ProtocolVersion::V63) => {
                let Some((id, _)) = self.markout_spreads.next_after(migration.market()) else { return StepFlow::Next };
                let id = *id;
                migration.member = Some(Member::Market(id));
                self.end_open_markout_interval(id);
                return StepFlow::More;
            }
            S::HoldCurve if crossed(ProtocolVersion::V55) => self.start_hold_curve(),
            S::HoldClocks if crossed(ProtocolVersion::V55) && params => {
                return self.each_account(migration, Engine::start_hold_clock);
            }
            S::TierTable if crossed(ProtocolVersion::V59) => self.start_tier_table(to),
            S::OpeningLots if crossed(ProtocolVersion::V59) && params => {
                return self.each_account(migration, Engine::hold_held_positions);
            }
            S::TierRules => self.start_tier_rules(to),
            S::WeekendCloses if crossed(ProtocolVersion::V60) => {
                return self.each_market(migration, Engine::start_weekend_close);
            }
            S::LossAndTurns => {
                self.start_house_loss(to);
                self.start_turns_from(to);
            }
            S::PriceRuleBounds if crossed(ProtocolVersion::V76) => {
                return self.each_market(migration, Engine::start_price_rule_bound);
            }
            S::CorporateBounds => {
                self.start_corporate_bounds(to);
                self.start_rollover_spans(to);
            }
            S::LevelDistances if crossed(ProtocolVersion::V79) => {
                return self.each_market(migration, Engine::start_level_distance);
            }
            S::LevelListings if crossed(ProtocolVersion::V79) => {
                let (start, last) = (Engine::start_bound_level_distance, Engine::start_pending_level_distance);
                return self.each_bound_listing(migration, start, last);
            }
            S::GridAndFrontier => {
                self.start_portfolio_margin(to);
                self.start_carried_frontier(to);
            }
            S::GuaranteedStops if crossed(ProtocolVersion::V97) => {
                return self.each_market(migration, Engine::start_guaranteed_stop);
            }
            S::OwnerStanding if crossed(ProtocolVersion::V98) => {
                let Some((sub, link)) = self.sub_accounts.next_after(migration.account()) else {
                    return StepFlow::Next;
                };
                let (sub, owner) = (*sub, link.owner);
                migration.member = Some(Member::Account(sub));
                self.start_owner_standing(sub, owner);
                return StepFlow::More;
            }
            S::KnockOuts if crossed(ProtocolVersion::V103) => {
                return self.each_market(migration, Engine::start_knock_out);
            }
            S::Binaries => self.start_binaries(to),
            S::SessionsRefresh => self.start_sessions_refresh(to),
            _ => {}
        }
        StepFlow::Next
    }

    /// Runs `start` on the market after a market walk's cursor, as its member; none once every market is taken.
    fn each_market(&mut self, migration: &mut Migration, start: fn(&mut Engine, MarketId)) -> StepFlow {
        let Some(id) = self.walk_market(migration) else { return StepFlow::Next };
        start(self, id);
        StepFlow::More
    }

    /// Runs `start` on the listing a ceiling adoption binds after the walk's cursor, as its member, and once every such
    /// listing is taken, `last` on the pending adoption's.
    fn each_bound_listing(
        &mut self,
        migration: &mut Migration,
        start: fn(&mut Engine, MarketId),
        last: fn(&mut Engine),
    ) -> StepFlow {
        let after = migration.market().map_or(Bound::Unbounded, Bound::Excluded);
        let Some(id) =
            self.operator_bounds.proposed_listings.range((after, Bound::Unbounded)).next().map(|(id, _)| *id)
        else {
            last(self);
            return StepFlow::Next;
        };
        migration.member = Some(Member::Market(id));
        start(self, id);
        StepFlow::More
    }

    /// Runs `start` on the account after an account walk's cursor, as its member; none once every account is taken.
    fn each_account(&mut self, migration: &mut Migration, start: fn(&mut Engine, AccountId)) -> StepFlow {
        let Some((account, _)) = self.accounts.next_after(migration.account()) else { return StepFlow::Next };
        let account = *account;
        migration.member = Some(Member::Account(account));
        start(self, account);
        StepFlow::More
    }
}
