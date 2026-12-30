//! An upper bound on a command's units from the engine's full state, which decides only what `apply` and
//! `Engine::step` spend: whether a command is counted before it runs, and where a step keeps the state at a restore
//! point. It reads counts the engine keeps or finds in one pass over the markets, and of the accounts only the kept
//! deposits of those the command credits.
//!
//! A command's units are its input's chunks, its phases' units, the drains of its events and the halt. Every walk
//! takes a member of the state a unit, and each member visited emits events of bounded size, so the units of one
//! pass over the state are bounded by a constant times its members. A command makes one pass for its own action and
//! the walks every command runs, one more for the walks that close a period, and one for each catch-up boundary
//! before its stamp, each staking epoch it may close and each epoch the senior notes may accrue to. In each pass a
//! level round, a price's or a reopening's, takes its candidates again, a few units each, each time a fill moves its
//! market's stress level: with a cooldown, at most once a level at one time, and with none after each fill. Its
//! candidates are the positions held and those the resting orders open in the command. An admin command may walk a
//! market's prices up to twice more in the pass its own action takes (`Advance`), as a listing it forces and as a
//! market converting at an FX market it walks, each walk at most two rounds past the moves the command shares; every
//! command makes at least three passes, whose allowance covers them. The input's entries, which a custody or carry
//! command walks, are bounded by its encoded size. The walks a command's own action runs once, outside the passes,
//! take the elections waiting behind the last, which its first phase takes one a unit; for a custody command, the
//! receipts above the finalised frontier, which its advance covers one a unit, from `V121` after the deposit ids the
//! vault's counter passes one a unit, each held by one of them at an id of its own, so no more than the ids they hold,
//! and the missing runs, recorded principals and gaps the exit terms' refresh forgets, crosses or names, by the
//! committed custody indexes' counts; and the kept deposits a credit's repayment walks, by those of the accounts the
//! command credits, and for a reorganisation's move also one for each earlier move crediting the same account, which
//! may keep its deposit there.

use std::collections::BTreeMap;

use crate::bounds::{MAX_COMMAND_BYTES, encoded_len};
use crate::command::{Command, Sequenced};
use crate::corporate::MAX_CATCH_UP_BOUNDARIES;
use crate::deposits::{DepositBeneficiary, DepositReceipt};
use crate::engine::Engine;
use crate::inputs::InputSource;
use crate::machine::{INPUT_CHUNK, changes_receipts};
use crate::merkle::MAX_EXIT_GAPS;
use crate::notes::{MAX_NOTE_EPOCHS_PER_COMMAND, MAX_PAYMENTS_PER_COMMAND};
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, Millis};
use crate::withdrawal::MAX_WITHDRAWAL_APPROVALS_PER_COMMAND;

/// The units one member of the state may take in one pass: its walk's units and the drains of its events.
const UNITS_PER_MEMBER: u64 = 16;
/// The units a level round takes for a candidate: one to take it and one to visit it, a round's only units for each;
/// a candidate's fill is its member's (`tests/trace_horizon/rounds.rs` holds the take and the visit to a unit each).
const UNITS_PER_ROUND_CANDIDATE: u64 = 2;
/// The candidates' worth of units a market's round takes of its own, to begin and to end: two. In a reopening it also
/// covers the reopening's own units outside its rounds: its start, the end of its order taking and the end of its
/// other orders.
const ROUND_CANDIDATES_PER_MARKET: u64 = 2;
/// The level rounds a pass may take past those its stress moves begin: a reopening's guaranteed stops' round, its
/// first round of closes and its round after its last order; a price takes two of them in a market holding guaranteed
/// stops, its guarantees round and its round after its resting orders, and one in any other.
const EXTRA_LEVEL_ROUNDS: u64 = 3;
/// The units of the phases, the halt and the walks a constant bounds, past the walks over the state.
const FIXED_UNITS: u64 = 1_024;
/// The least bytes of a command's encoding one entry its walks take holds.
const BYTES_PER_INPUT_ENTRY: u64 = 16;
/// A day, the shortest any weekend boundary of a market recurs at.
const DAY_MS: Millis = 86_400_000;

impl Engine {
    /// An upper bound on the units `sequenced` takes from this state, a command's first phase not yet run, for an
    /// input as large as a command's may be.
    pub fn trace_bound(&self, sequenced: &Sequenced) -> u64 {
        self.trace_bound_within(sequenced, MAX_COMMAND_BYTES as u64)
    }

    /// `trace_bound` for `sequenced`'s own input, never above it: for tests that hold the bound's part from the state
    /// to the count, which the largest input's units would hide.
    #[doc(hidden)]
    pub fn trace_bound_at_own_size(&self, sequenced: &Sequenced) -> u64 {
        self.trace_bound_within(sequenced, encoded_len(sequenced) as u64)
    }

    /// The bound for an input of `bytes` encoded.
    fn trace_bound_within(&self, sequenced: &Sequenced, bytes: u64) -> u64 {
        let input = bytes.div_ceil(INPUT_CHUNK as u64) + bytes / BYTES_PER_INPUT_ENTRY;
        let fixed = FIXED_UNITS + (MAX_WITHDRAWAL_APPROVALS_PER_COMMAND + MAX_PAYMENTS_PER_COMMAND) as u64;
        let passes = 2 + self.boundaries_by(sequenced.ts) + self.epochs_by(sequenced.ts);
        let positions = self.positions();
        let candidates = self.level_candidate_bound(positions);
        let taken = (self.markets.len() as u64).saturating_mul(ROUND_CANDIDATES_PER_MARKET).saturating_add(candidates);
        let rounds = taken.saturating_mul(self.level_rounds(candidates)).saturating_mul(UNITS_PER_ROUND_CANDIDATE);
        let pass = self.members(positions).saturating_mul(UNITS_PER_MEMBER).saturating_add(rounds);
        let once = self.walked_once(&sequenced.cmd).saturating_mul(UNITS_PER_MEMBER);
        pass.saturating_mul(passes).saturating_add(once).saturating_add(input).saturating_add(fixed)
    }

    /// The positions held, from the holders index where it is built.
    fn positions(&self) -> u64 {
        let positions: usize = match self.hot_indexes.as_ref() {
            Some(indexes) => indexes.holders.values().map(|holders| holders.len()).sum(),
            None => self.accounts.values().map(|account| account.positions.len()).sum(),
        };
        positions as u64
    }

    /// The most candidates a level round may take in the command: the `positions` held, and one for each resting
    /// order, which may open a position with levels as it fills before the round, a reopening's waiting orders, which
    /// its round of closes takes when they only reduce, among them.
    fn level_candidate_bound(&self, positions: u64) -> u64 {
        let resting: usize = self.markets.values().map(|market| market.resting.len()).sum();
        positions.saturating_add(resting as u64)
    }

    /// The level rounds over `candidates` a pass may take: one each time a fill moves a market's stress level, and
    /// `EXTRA_LEVEL_ROUNDS`. A stress level steps down only after the cooldown from its last move, so with one each
    /// market's level moves at most once down and then once a level up at one time, at most as many times as there are
    /// levels; with none it may move after each fill, a level's or an order's, and an order's fill may attach a level
    /// that fills in turn, two a candidate. An admin command's further walks of a market's prices in one pass, a
    /// forced listing's and its FX market's, take rounds past these, which the passes after the first cover.
    pub(super) fn level_rounds(&self, candidates: u64) -> u64 {
        let moves = match self.params.as_ref() {
            Some(params) if params.stress_cooldown_ms > 0 => params.stress_levels.len() as u64,
            _ => candidates.saturating_mul(2),
        };
        moves.saturating_add(EXTRA_LEVEL_ROUNDS)
    }

    /// Whether, from `V120`, a command stamped `ts` carries a catch-up past a boundary before its stamp whose bound
    /// reaches the fewest units the guard can be due at (`Engine::guard_floor`), which the guard may defer: the
    /// sequencer sequences `Tick`s for it first, each before `ts`, so the command itself walks no boundary but one at
    /// its stamp and is never deferred.
    pub(crate) fn horizon_catch_up_pending(&self, ts: Millis) -> bool {
        self.protocol_version >= ProtocolVersion::V120
            && self.boundary_before(ts)
            && self.trace_bound(&Sequenced { seq: 0, ts, cmd: Command::Tick }) >= self.guard_floor(ts)
    }

    /// Whether a catch-up boundary falls before `ts`: a rollover, a corporate action's capture or opening, or a
    /// weekend gap's start or reopening, as the corporate timeline finds them.
    pub(super) fn boundary_before(&self, ts: Millis) -> bool {
        let corporate =
            self.corporate_actions.values().any(|pending| pending.failure.is_none() && pending.boundary() < ts);
        corporate
            || self.next_rollover.is_some_and(|at| at < ts)
            || self.next_weekend_boundary().is_some_and(|at| at < ts)
    }

    /// The members of the state a pass may visit: the accounts and each one's positions, levels, resting orders and
    /// bets, the markouts, the markets, and the entries of each keyed collection a walk takes one of a unit. Records
    /// kept but walked by no unit in a pass, such as every deposit receipt, are left out.
    fn members(&self, positions: u64) -> u64 {
        let markets: usize =
            self.markets.values().map(|market| 1 + market.resting.len() + market.binary_holders.len()).sum();
        let notes = self.notes.as_ref().map_or(0, |notes| notes.holdings.len() + notes.queue.len());
        // A position carries at most a take profit and a stop loss.
        let held = positions.saturating_mul(3);
        let keyed = [
            self.accounts.len(),
            self.markouts.len(),
            self.period_results.len(),
            self.corporate_actions.len(),
            self.staked.len(),
            self.awards.len(),
            self.pending_deposits.len(),
            self.held_deposits.len(),
            notes,
        ];
        held.saturating_add((markets + keyed.iter().sum::<usize>()) as u64)
    }

    /// The members the walks of `cmd`'s first phase and own action take once: the elections waiting behind the last;
    /// for a custody command, the receipts above the finalised frontier, the missing runs, the recorded principals and
    /// the gaps the exit terms name, and for a frontier's advance while the vault is counted the deposit ids its counter
    /// passes; and the kept deposits its repayments walk (`Engine::repayment_members`).
    fn walked_once(&self, cmd: &Command) -> u64 {
        let custody = self.custody_indexes.as_ref().filter(|_| changes_receipts(cmd)).map_or(0, |custody| {
            let coverage = &custody.coverage;
            // Each id the vault's counter passes is held by one live receipt above the frontier, at an id of its own.
            let counted =
                matches!(cmd, Command::CustodyFinalised(_)) && self.input_counter(InputSource::Vault).is_some();
            let ids = if counted { coverage.by_id.len() } else { 0 };
            coverage.above.len() + ids + coverage.missing.len() + coverage.unheld.len() + MAX_EXIT_GAPS
        });
        let elections = self.operator_election.waiting.len();
        ((custody + elections) as u64).saturating_add(self.repayment_members(cmd))
    }

    /// The kept deposits `cmd`'s repayments may walk, three times each, to find, repay and move them: those the account
    /// its credit credits keeps; or for each move of a reorganisation, those the account it credits kept before the
    /// command and one for each earlier move crediting that account, which keeps its deposit there when it loses its
    /// credit (`Engine::keep_reversed_principal`) before the later move's repayment walks them.
    fn repayment_members(&self, cmd: &Command) -> u64 {
        let kept = |account: AccountId| {
            self.reversed_deposits.get(&account).map_or(0, |reversed| reversed.deposits.len() as u64)
        };
        let walked: u64 = match cmd {
            Command::CustodyReorganisation { moves } => {
                let mut earlier = BTreeMap::<AccountId, u64>::new();
                moves.iter().filter_map(|walk| trader(&walk.replacement)).fold(0, |walked, account| {
                    let before = earlier.entry(account).or_default();
                    let charged = kept(account).saturating_add(*before);
                    *before += 1;
                    walked.saturating_add(charged)
                })
            }
            _ => self.repaying_receipt(cmd).as_ref().and_then(trader).map_or(0, kept),
        };
        walked.saturating_mul(3)
    }

    /// The catch-up boundaries a command stamped `ts` may walk, the one at its stamp among them: each rollover due,
    /// as many as the `V33` bound walks, each corporate action's two, and each weekend boundary of a market whose
    /// next one is due, which recurs no more often than daily from the earliest due, which a deferral leaves before
    /// the engine's time.
    fn boundaries_by(&self, ts: Millis) -> u64 {
        let rollovers = match (self.next_rollover, self.params.as_ref()) {
            (Some(mut at), Some(params)) if at <= ts => {
                let mut due = 0;
                while at <= ts && due <= MAX_CATCH_UP_BOUNDARIES as u64 {
                    due += 1;
                    at = params.rollover.next_after(at);
                }
                due
            }
            _ => 0,
        };
        let corporate = (self.corporate_actions.values())
            .filter(|pending| pending.failure.is_none())
            .map(|pending| {
                let instruction = &pending.instruction;
                u64::from(pending.quantities.is_none() && instruction.previous_close <= ts)
                    + u64::from(instruction.ex_open <= ts)
            })
            .sum::<u64>();
        let from = self.next_weekend_boundary().map_or(self.now, |at| at.min(self.now));
        let span_days = ts.saturating_sub(from).max(0) / DAY_MS;
        let weekend =
            self.markets.values().filter(|market| market.weekend.is_some_and(|gap| gap.boundary() <= ts)).count()
                as u64;
        rollovers + corporate + weekend * 2 * (span_days as u64 + 2) + 1
    }

    /// The staking epochs a command stamped `ts` may close, and the epochs' ends the senior notes may accrue to.
    fn epochs_by(&self, ts: Millis) -> u64 {
        let staking =
            self.staking.as_ref().map_or(0, |staking| staking.config.epochs_elapsed(ts).saturating_sub(staking.epoch));
        staking + self.note_epochs_behind(ts).min(MAX_NOTE_EPOCHS_PER_COMMAND)
    }
}

/// The trader `receipt` credits; none for the house, which keeps no deposits.
fn trader(receipt: &DepositReceipt) -> Option<AccountId> {
    match receipt.beneficiary {
        DepositBeneficiary::Trader { account } => Some(account),
        DepositBeneficiary::House => None,
    }
}
