//! A carried part's entries, each checked against the source root before any is added, so a refused part changes
//! nothing. A micro-step checks one entry a unit, then adds one a unit (`machine`).

use serde::{Deserialize, Serialize};

use crate::awards::Award;
use crate::carry::{CarryPart, CarryStage, MAX_CARRY_ENTRIES};
use crate::command::AdminCommand;
use crate::emissions::TokenUnits;
use crate::engine::Engine;
use crate::machine::Progress;
use crate::merkle::{
    award_key, entitlement_hash, entitlement_key, json_hash, staked_hash, staked_key, verify, verify_absent,
};
use crate::protocol::ProtocolVersion;
use crate::staking::UsdcUnits;
use crate::types::AccountId;

/// A part's entries under way: the next entry, and once each is checked the next to add; for balances the last
/// account and the running sum, for awards the next id.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CarryWalk {
    at: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    checked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last: Option<AccountId>,
    #[serde(default)]
    total: TokenUnits,
    #[serde(default)]
    next_award: u64,
}

impl Engine {
    /// Applies an entitlements, stakes or awards part, the entries kept in `walk`: one checked, then one added, a
    /// unit when `stepping`. Done with the part's outcome; `None` for a part with no entries to walk.
    /// Error cases:
    /// - before `V90`, or a part a vote carries
    /// - from `V93`, a stakes part; a zero stake
    /// - any error case of `carry_at`
    /// - entitlements or stakes: no entries, or more than `MAX_CARRY_ENTRIES`; an account not after the last this stage
    ///   carried; an entry whose leaf does not prove against the source root; a running sum past the source's total
    /// - awards: more than `MAX_CARRY_ENTRIES` awards, or none without `next`; an id other than the next in order; an
    ///   award, or the absence at the next id, that does not prove against the source root
    pub(crate) fn carry_entries(
        &mut self,
        part: &CarryPart,
        voted: bool,
        walk: &mut Option<CarryWalk>,
        stepping: bool,
    ) -> Option<Progress<Result<(), String>>> {
        let stage = part_stage(part)?;
        if walk.is_none() {
            match self.start_carry(part, stage, voted) {
                Ok(started) => *walk = Some(started),
                Err(reason) => return Some(Progress::Done(Err(reason))),
            }
        }
        let walk = walk.as_mut().expect("set above");
        loop {
            match self.carry_one(part, stage, walk) {
                Err(reason) => return Some(Progress::Done(Err(reason))),
                Ok(true) => return Some(Progress::Done(Ok(()))),
                Ok(false) if stepping => return Some(Progress::More),
                Ok(false) => {}
            }
        }
    }

    /// What a part's entries start from, once the part passes the checks before its entries.
    /// Error cases:
    /// - as `carry_entries`, but those of an entry
    fn start_carry(&self, part: &CarryPart, stage: CarryStage, voted: bool) -> Result<CarryWalk, String> {
        if self.protocol_version < ProtocolVersion::V90 {
            return Err(format!("a carried genesis needs protocol {:?}", ProtocolVersion::V90));
        }
        if voted {
            return Err("only the node carries state into a genesis".into());
        }
        match part {
            CarryPart::Stakes { entries } => {
                if self.protocol_version >= ProtocolVersion::V93 {
                    return Err("from V93 a carried genesis carries no stakes: they are mirrored again".into());
                }
                if let Some(entry) = entries.iter().find(|entry| entry.amount.0 == 0) {
                    return Err(format!("a carried stake is positive, and {}'s is zero", entry.account));
                }
            }
            CarryPart::Awards { awards, next } => {
                let progress = self.carry_at(CarryStage::Awards)?;
                if awards.len() > MAX_CARRY_ENTRIES || (awards.is_empty() && next.is_none()) {
                    return Err(format!(
                        "an awards part holds up to {MAX_CARRY_ENTRIES} awards, or none with the next id's proof"
                    ));
                }
                return Ok(CarryWalk { next_award: progress.next_award, ..CarryWalk::default() });
            }
            _ => {}
        }
        let (CarryPart::Entitlements { entries } | CarryPart::Stakes { entries }) = part else {
            unreachable!("awards returned above")
        };
        let progress = self.carry_at(stage)?;
        if entries.is_empty() || entries.len() > MAX_CARRY_ENTRIES {
            return Err(format!("a carried part holds 1 to {MAX_CARRY_ENTRIES} entries, not {}", entries.len()));
        }
        let last = if progress.stage == stage { progress.last_account } else { None };
        let total = if stage == CarryStage::Entitlements { progress.entitled } else { progress.staked };
        Ok(CarryWalk { last, total, ..CarryWalk::default() })
    }

    /// One step of a part's entries: true once the part is applied.
    /// Error cases:
    /// - as `carry_entries`, those of an entry
    fn carry_one(&mut self, part: &CarryPart, stage: CarryStage, walk: &mut CarryWalk) -> Result<bool, String> {
        let progress = self.carry_at(stage)?;
        let root = progress.source.root;
        let at = walk.at as usize;
        match part {
            CarryPart::Entitlements { entries } | CarryPart::Stakes { entries } if !walk.checked => {
                let Some(entry) = entries.get(at) else {
                    (walk.at, walk.checked) = (0, true);
                    return Ok(false);
                };
                let (what, key, hash, limit): (&str, fn(AccountId) -> _, _, TokenUnits) = match stage {
                    CarryStage::Entitlements => {
                        ("entitlement", entitlement_key, entitlement_hash(entry.amount), progress.emissions.entitled)
                    }
                    _ => ("stake", staked_key, staked_hash(entry.amount), progress.staked_total),
                };
                if walk.last.is_some_and(|last| entry.account <= last) {
                    return Err(format!(
                        "carried {what}s are in strictly increasing account order, and {} is not",
                        entry.account
                    ));
                }
                walk.last = Some(entry.account);
                // Entitlement and staked-balance leaves hash their amount alike.
                if !verify(root, key(entry.account), hash, &entry.siblings) {
                    return Err(format!(
                        "the source root does not hold {} as {}'s {what}",
                        entry.amount, entry.account
                    ));
                }
                walk.total = walk
                    .total
                    .0
                    .checked_add(entry.amount.0)
                    .filter(|total| *total <= limit.0)
                    .map(TokenUnits)
                    .ok_or_else(|| format!("the carried {what}s pass the source's total of {limit}"))?;
            }
            CarryPart::Entitlements { entries } | CarryPart::Stakes { entries } => {
                let Some(entry) = entries.get(at) else {
                    let next = self.carry.as_mut().expect("checked above");
                    let total = walk.total;
                    match stage {
                        CarryStage::Entitlements => next.entitled = total,
                        _ => {
                            next.staked = total;
                            let staking = self.staking.as_mut().expect("Begin checked staking");
                            // `Begin` found it at zero, and the stakes' sum is checked below the source's total.
                            staking.staked_total = Some(total);
                        }
                    }
                    let next = self.carry.as_mut().expect("checked above");
                    (next.stage, next.last_account, next.seq) = (stage, walk.last, next.seq + 1);
                    return Ok(true);
                };
                match stage {
                    CarryStage::Entitlements => self.entitlements.insert(entry.account, entry.amount),
                    _ => self.staked.insert(entry.account, entry.amount),
                };
            }
            CarryPart::Awards { awards, next } if !walk.checked => {
                let Some(carried) = awards.get(at) else {
                    let id = walk.next_award;
                    if let Some(absence) = next
                        && !verify_absent(root, award_key(id), absence.other, &absence.siblings)
                    {
                        return Err(format!("the proof does not show the source root holds no award at id {id}"));
                    }
                    (walk.at, walk.checked) = (0, true);
                    return Ok(false);
                };
                let id = walk.next_award;
                if carried.id != id {
                    return Err(format!("carried awards run from id 0 in order: {} where {id} is next", carried.id));
                }
                if !verify(root, award_key(id), json_hash(&carried.award), &carried.siblings) {
                    return Err(format!("the source root does not hold the carried award {id}"));
                }
                walk.next_award = id + 1;
            }
            CarryPart::Awards { awards, next } => {
                let Some(carried) = awards.get(at) else {
                    let progress = self.carry.as_mut().expect("checked above");
                    progress.stage = if next.is_some() { CarryStage::AwardsClosed } else { CarryStage::Awards };
                    (progress.next_award, progress.last_account, progress.seq) =
                        (walk.next_award, None, progress.seq + 1);
                    return Ok(true);
                };
                let unpaid = Award { paid: UsdcUnits(0), ..carried.award.clone() };
                self.awards.insert(carried.id, unpaid);
            }
            CarryPart::Begin { .. } | CarryPart::End => unreachable!("only parts with entries walk them"),
        }
        walk.at += 1;
        Ok(false)
    }

    /// Whether a part's entries under way can go on here, as `cmd`, the command the node sequences: one the checks
    /// before its entries pass (`unsigned_admin_refusal`, the size caps and `start_carry`), the walk where an honest
    /// one is after its entries before `at` (`walked`), and once each is checked, the entry it adds next, and for
    /// awards the next id's absence, proven against the source root.
    pub(crate) fn admits_carry_walk(&self, cmd: &AdminCommand, part: &CarryPart, walk: &CarryWalk) -> bool {
        let bounded = self.protocol_version < ProtocolVersion::V114 || cmd.check_bounds().is_ok();
        if self.unsigned_admin_refusal(cmd).is_err() || !bounded {
            return false;
        }
        let Some(stage) = part_stage(part) else { return false };
        let (Ok(start), Ok(progress)) = (self.start_carry(part, stage, false), self.carry_at(stage)) else {
            return false;
        };
        let root = progress.source.root;
        let len = match part {
            CarryPart::Entitlements { entries } | CarryPart::Stakes { entries } => entries.len(),
            CarryPart::Awards { awards, .. } => awards.len(),
            CarryPart::Begin { .. } | CarryPart::End => return false,
        };
        let at = walk.at as usize;
        let upto = if walk.checked { len } else { at };
        let walked = self.walked(part, stage, start, upto.min(len));
        let honest = walked.is_some_and(|walked| {
            (walked.last, walked.total, walked.next_award) == (walk.last, walk.total, walk.next_award)
        });
        if at > len || !honest {
            return false;
        }
        if !walk.checked {
            return true;
        }
        match part {
            CarryPart::Entitlements { entries } | CarryPart::Stakes { entries } => {
                entries.get(at).is_none_or(|entry| {
                    let (key, hash) = match stage {
                        CarryStage::Entitlements => (entitlement_key(entry.account), entitlement_hash(entry.amount)),
                        _ => (staked_key(entry.account), staked_hash(entry.amount)),
                    };
                    verify(root, key, hash, &entry.siblings)
                })
            }
            CarryPart::Awards { awards, next } => {
                let added = awards.get(at).is_none_or(|carried| {
                    verify(root, award_key(carried.id), json_hash(&carried.award), &carried.siblings)
                });
                let id = walk.next_award;
                added
                    && next
                        .as_ref()
                        .is_none_or(|absence| verify_absent(root, award_key(id), absence.other, &absence.siblings))
            }
            CarryPart::Begin { .. } | CarryPart::End => false,
        }
    }

    /// The walk an honest one holds after the part's entries before `upto`, from `start`, with `at` and `checked`
    /// left as the caller's: for balances each account after the last and the running sum within the source's total,
    /// for awards each id the next. `None` where the entries break their order or the total.
    fn walked(&self, part: &CarryPart, stage: CarryStage, start: CarryWalk, upto: usize) -> Option<CarryWalk> {
        let progress = self.carry_at(stage).ok()?;
        let mut walk = start;
        match part {
            CarryPart::Entitlements { entries } | CarryPart::Stakes { entries } => {
                let limit =
                    if stage == CarryStage::Entitlements { progress.emissions.entitled } else { progress.staked_total };
                for entry in entries.get(..upto)? {
                    if walk.last.is_some_and(|last| entry.account <= last) {
                        return None;
                    }
                    walk.last = Some(entry.account);
                    walk.total =
                        TokenUnits(walk.total.0.checked_add(entry.amount.0).filter(|total| *total <= limit.0)?);
                }
            }
            CarryPart::Awards { awards, .. } => {
                for carried in awards.get(..upto)? {
                    if carried.id != walk.next_award {
                        return None;
                    }
                    walk.next_award += 1;
                }
            }
            CarryPart::Begin { .. } | CarryPart::End => return None,
        }
        Some(walk)
    }
}

/// The stage a part with entries carries.
fn part_stage(part: &CarryPart) -> Option<CarryStage> {
    match part {
        CarryPart::Entitlements { .. } => Some(CarryStage::Entitlements),
        CarryPart::Stakes { .. } => Some(CarryStage::Stakes),
        CarryPart::Awards { .. } => Some(CarryStage::Awards),
        CarryPart::Begin { .. } | CarryPart::End => None,
    }
}
