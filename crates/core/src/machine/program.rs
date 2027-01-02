//! A command's phases, in the order `Engine::apply` runs them. Each runs as one unit but a walk, which takes one
//! member a unit in a micro-step and runs to its end in the live path. A phase that ends the command early (a turn
//! taken, an activation, a deferred catch-up) returns `Flow::Done`.
//!
//! A phase that is not a walk does all its work in its one unit, however many accounts or markets that work covers.
//! In protocol versions up to `V22`, the rollovers due run this way. `Phase::Rollovers` runs the rollovers due in a
//! single unit (`Engine::run_rollovers`). It runs none for a benchmark batch in protocol version `V18` and later, and
//! none for an activation to `V18` or later. For a benchmark batch that applied, `Phase::LateRollovers` runs the
//! rollovers due in the same way. A rejected benchmark batch runs no rollover.

use std::ops::Bound;

use crate::access::CreditScreening;
use crate::closeout::{CloseoutWalk, Site};
use crate::command::Command;
use crate::derived::DerivedOutput;
use crate::emissions::Weighed;
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::machine::work::Task;
use crate::machine::{Cursor, Flow, Phase, Progress, Run};
use crate::notes::MAX_PAYMENTS_PER_COMMAND;
use crate::protocol::ProtocolVersion;
use crate::types::{AccountId, MarketId};
use crate::withdrawal::MAX_WITHDRAWAL_APPROVALS_PER_COMMAND;

impl Engine {
    /// Runs the phase the command is at, one unit of it when stepping.
    pub(crate) fn run_phase(&mut self, run: &mut Run<'_>) -> Flow {
        match run.program.phase() {
            Phase::Begin => self.begin(run),
            Phase::EmissionWeigh => self.emission_weigh(run),
            Phase::EmissionAllocate => self.emission_allocate(run),
            Phase::EmissionClose => self.emission_close(run),
            Phase::NotesSettle => self.notes_settle(run),
            Phase::StakingClose => self.staking_close(run),
            Phase::Alone => self.alone(run),
            Phase::Early => self.early(run),
            Phase::Timeline => self.timeline(run),
            Phase::Prices => self.prices(run),
            Phase::CorporateTail => self.corporate_tail(run),
            Phase::Rollovers => self.rollovers(run),
            Phase::Dispatch => self.dispatch(run),
            Phase::ToxicityClamp => self.toxicity_clamp(run),
            Phase::LateRollovers => self.late_rollovers(run),
            Phase::FilledCheck => self.filled_check(run),
            Phase::StressBegin => self.stress_begin(run),
            Phase::StressMarkets => self.stress_markets(run),
            Phase::StressEnd => self.stress_end(run),
            Phase::Markouts => self.markouts(run),
            Phase::Withdrawals => self.withdrawals(run),
            Phase::NoteTerms => self.note_terms(run),
            Phase::NotePayments => self.note_payments(run),
            Phase::Binaries => self.binaries(run),
            Phase::Input | Phase::Finish => unreachable!("the input and the halt are the driver's units"),
        }
    }

    /// Brings the engine to the command's seq and time and runs what precedes everything else: the handovers due,
    /// the ceiling due, the markout samples and binary windows since the last command and the quotes a closure
    /// drops.
    fn begin(&mut self, run: &mut Run<'_>) -> Flow {
        let sequenced = run.cmd;
        if run.program.locals.elections.is_none() {
            // Each command checks the accounts its fills touched before it returns, on every path that may follow a
            // fill. A tree an earlier command's units kept goes, so a command run whole keeps none.
            let filled = &mut self.filled_accounts;
            assert!(filled.noted.is_empty() && filled.checking.is_empty(), "each command checks its fills' accounts");
            filled.clear();
            if is_admin(&sequenced.cmd) {
                run.events.start_hold();
            }
            self.ensure_hot_indexes();
            self.derived = DerivedOutput::default();
            self.fill_times.clear();
            self.last_seq = Some(sequenced.seq);
            run.program.locals.last_now = self.now;
            self.now = sequenced.ts;
            self.command_ms = sequenced.ts;
            // From `V50` the time since the last command was served under the office it left, before
            // this command's handover moves it.
            self.accrue_time_in_office(run.program.locals.last_now);
        }
        // From `V35` a rotation whose notice has run hands over before the command is authorised, and from `V88` the
        // elections waiting behind the last whose time has come, one a unit (`Engine::take_due_handover`).
        let walk = &mut run.program.locals.elections;
        let Progress::Done(()) = self.take_due_handover(sequenced.ts, walk, &mut run.events, run.stepping) else {
            return Flow::More;
        };
        run.program.locals.elections = None;
        let last_now = run.program.locals.last_now;
        // From `V51` a turn whose time has come hands over after any rotation, before authorisation.
        self.apply_due_turn(sequenced.ts, &mut run.events);
        // From `V47` the candidate seated moves with the key, before any distribution closes.
        self.settle_operator_candidate();
        // From `V40` a ceiling adoption whose notice has run applies before the command acts.
        self.apply_due_ceiling(sequenced.ts);
        // From `V54` each market's index is sampled at the grid points since the last command.
        self.sample_markout_spreads(last_now);
        self.count_binary_windows(last_now);
        // From `V21`, a quote held across a closure could never count under the hours rules, so it
        // drops before anything this command does: catch-up at an intermediate boundary, a close-out
        // check, or an early outcome for a rejected batch or activation must never act on it.
        if self.protocol_version >= ProtocolVersion::V21 {
            self.drop_quotes_across_closures(last_now);
        }
        Flow::Next
    }

    /// From `V19`, opens the close of a period the sequenced time has passed, before anything this command does, so
    /// every effect of the command belongs to the next period, then weighs each account with a result in it, one a
    /// unit.
    fn emission_weigh(&mut self, run: &mut Run<'_>) -> Flow {
        if run.program.frame().left == 0 && run.program.frame().cursor.is_none() {
            run.program.locals.emission = self.open_emission_close();
            // No weight an earlier close left, as one a step that stopped mid-close did, stands in this one.
            self.emission_weights = Weighed::default();
        }
        let Some(close) = run.program.locals.emission.as_mut() else { return Flow::Next };
        if !run.stepping {
            for (account, result) in self.period_results.take_all() {
                self.weigh_emission(account, &result, close, false);
            }
            return Flow::Next;
        }
        let Some((account, result)) = self.period_results.pop_first() else { return Flow::Next };
        self.weigh_emission(account, &result, close, true);
        let frame = run.program.frame_mut();
        frame.cursor = Some(Cursor::Account(account));
        frame.left = self.period_results.len() as u64;
        if frame.left == 0 { Flow::Next } else { Flow::More }
    }

    /// Allocates the closing period's budget to each weighed account, one a unit.
    fn emission_allocate(&mut self, run: &mut Run<'_>) -> Flow {
        let Some(close) = run.program.locals.emission.as_ref() else { return Flow::Next };
        // A close run whole weighed into the engine alone (`EmissionClose::weights`).
        let weighed = if run.stepping { close.weights.len() } else { self.emission_weights.end() };
        let from = run.program.frame().cursor.map_or(0, Cursor::index) as u64;
        let to = if run.stepping { (from + 1).min(weighed) } else { weighed };
        let mut allocated = 0;
        for at in from..to {
            // The engine that weighed the period holds every weight; a micro-step's holds the one its witness gives,
            // which a unit checks before it runs (`Engine::holds_next_weight`).
            let &(account, weight) = self.emission_weights.get(at).expect("the engine holds the weight");
            allocated += self.allocate_emission(account, weight, close, &mut run.events);
        }
        let close = run.program.locals.emission.as_mut().expect("read above");
        close.allocated.0 += allocated;
        let left = weighed - to;
        let frame = run.program.frame_mut();
        frame.cursor = Some(Cursor::Index(to));
        frame.left = left;
        if left == 0 { Flow::Next } else { Flow::More }
    }

    /// Closes the period: its outcome, the later periods the time passed with no command, and the totals.
    fn emission_close(&mut self, run: &mut Run<'_>) -> Flow {
        if let Some(close) = run.program.locals.emission.take() {
            self.close_emission(&close, &mut run.events);
        }
        Flow::Next
    }

    /// From `V51` a turn taken, and from `V112` a resumption after a rollback, apply alone (`alone`): no market,
    /// rollover or corporate catch-up runs in its command.
    fn alone(&mut self, run: &mut Run<'_>) -> Flow {
        if self.apply_alone(&run.cmd.cmd, &mut run.events) { Flow::Done } else { Flow::Next }
    }

    /// From `V23` the corporate timeline to the command's stamp, one boundary a task (`corporate::Timeline`). From
    /// `V33` a gap of more than `MAX_CATCH_UP_BOUNDARIES` boundaries defers the command, and from `V120` so does the
    /// horizon guard at the latest boundary's restore point kept (`machine::horizon`), reporting the outcome of a
    /// benchmark batch already applied, once the timeline has checked the accounts its boundaries' fills touched. A
    /// timeline that walked boundaries leaves how many and when the first was, which the guard reads after it.
    fn timeline(&mut self, run: &mut Run<'_>) -> Flow {
        if self.protocol_version < ProtocolVersion::V23 {
            return Flow::Next;
        }
        if run.program.work.is_empty() {
            let mut timeline = self.begin_timeline(run.program.locals.last_now, run.cmd.ts);
            timeline.defer_at = run.program.locals.defer_at.take();
            run.program.work.tasks.push(Task::Timeline(timeline));
        }
        let Some(outcome) = self.finish_work(&mut run.program.work, &mut run.events, run.stepping) else {
            return Flow::More;
        };
        let (margin, walked) = outcome.caught_up();
        run.program.locals.timeline = walked;
        let Some(margin) = margin else {
            run.events.extend(run.program.locals.early_outcome.take());
            return Flow::Done;
        };
        run.program.locals.corporate_margin = margin;
        Flow::Next
    }

    /// From `V12`, a price command's quotes are stored first, then every market is brought to the sequenced time, so
    /// no fill or check, a rollover's included, acts on an index the market does not have at that time, or before it
    /// is processed. What the marks set off runs as a walk (`marks::Indices`).
    fn prices(&mut self, run: &mut Run<'_>) -> Flow {
        if self.protocol_version < ProtocolVersion::V12 {
            return Flow::Next;
        }
        self.walk_phase(run, |engine, run| {
            let priced = match &run.cmd.cmd {
                Command::Prices { market, quotes } => engine.store_family_quotes(*market, quotes, &mut run.events),
                _ => Vec::new(),
            };
            Some(Task::Indices(engine.begin_advance(&priced, &mut run.events)))
        })
    }

    /// From `V23`, the close-outs a corporate boundary's margin calls for, then a rollover due at the sequenced time,
    /// each a walk.
    fn corporate_tail(&mut self, run: &mut Run<'_>) -> Flow {
        if self.protocol_version < ProtocolVersion::V23 {
            return Flow::Next;
        }
        let margin = run.program.locals.corporate_margin;
        let flow = self.walk_phase(run, |_, _| margin.then(|| Task::Closeouts(CloseoutWalk::new(Site::All))));
        if matches!(flow, Flow::More) || self.next_rollover != Some(self.now) {
            return flow;
        }
        // The rollover is due at the stamp once the check is done: its walk runs from the unit that ends the check,
        // and once it has run the next rollover is later.
        self.walk_phase(run, |engine, run| Some(Task::Rollover(engine.begin_rollover(&mut run.events))))
    }

    /// Before `V23`, the rollovers due, but for a benchmark batch's or a dated-rate activation's command.
    fn rollovers(&mut self, run: &mut Run<'_>) -> Flow {
        let cmd = &run.cmd.cmd;
        let benchmark_batch = self.protocol_version >= ProtocolVersion::V18 && cmd.is_benchmark_batch();
        if self.protocol_version < ProtocolVersion::V23 && !benchmark_batch && !cmd.is_dated_rate_activation() {
            self.run_rollovers(&mut run.events);
        }
        Flow::Next
    }

    /// The command's own action: at once, or for an order, a fill, an admin command or a price before `V12` as a
    /// walk; a passed change's own walk one member a unit before its action's (`Engine::apply_voted`), and a custody
    /// command's or a carried part's instead of any (`Engine::custody_dispatch`); then the exit terms' refresh and a
    /// credit's repayment (`Engine::custody_tail`); and an activation that applies here, its migration's steps from the
    /// unit that starts it, then its outcome.
    fn dispatch(&mut self, run: &mut Run<'_>) -> Flow {
        // A refresh or a repayment under way is the last thing its command does.
        if run.program.locals.terms.is_some() || run.program.locals.repayment.is_some() {
            return self.custody_tail(run);
        }
        if self.migration.is_none() {
            if let Some(flow) = self.voted_dispatch(run) {
                return flow;
            }
            let flow = match self.custody_dispatch(run) {
                Some(flow) => flow,
                None => self.walk_phase(run, |engine, run| engine.dispatch_command(run)),
            };
            if self.migration.is_none() {
                let Flow::Next = flow else { return flow };
                return self.custody_tail(run);
            }
        }
        self.dispatch_activation(run)
    }

    /// The command's own action, handing back the walk it sets off.
    fn dispatch_command(&mut self, run: &mut Run<'_>) -> Option<Task> {
        let events = &mut run.events;
        let early_outcome = &mut run.program.locals.early_outcome;
        let v12 = self.protocol_version >= ProtocolVersion::V12;
        // From `V114` a command carrying a string past its cap is refused before it acts (`bounds`). In protocol
        // version `V124` and later, so is a command carrying a custody reference of exactly eight bytes.
        if self.protocol_version >= ProtocolVersion::V114
            && let Some(reason) = run.cmd.cmd.input_breach(self.protocol_version)
        {
            events.push(Event::InputRefused { reason });
            return None;
        }
        if let Some(task) = self.access_dispatch(&run.cmd.cmd, events) {
            // The access-screened commands and the V24 raw-funding wraps are handled.
            return task;
        }
        // From `V121` a mirrored command of a counted source moves its counter first, or is refused (`inputs`).
        if !self.count_mirrored_input(&run.cmd.cmd, events) {
            return None;
        }
        match &run.cmd.cmd {
            _ if early_outcome.is_some() => events.extend(early_outcome.take()),
            // Its own walk runs first, from `dispatch` (`Engine::voted_dispatch`).
            Command::ApplyProposal(_) => {}
            // From `V12` the quotes are stored and processed above.
            Command::Prices { .. } if v12 => {}
            Command::Prices { market, quotes } => return self.on_prices(*market, quotes, events),
            Command::Tick => self.refresh_all_sessions(events),
            Command::Deposit { account, amount, chain_ref } => self.deposit(*account, *amount, chain_ref, events),
            // Their walks run first, from `dispatch` (`Engine::custody_dispatch`).
            Command::CustodyFinalised(_) | Command::CustodyReorganisation { .. } => {}
            Command::CustodyDeposit(update) => self.update_deposit(update, CreditScreening::default(), events),
            Command::Withdraw { account, amount, auth } => {
                self.withdraw(*account, *amount, auth.as_ref(), None, events)
            }
            Command::HouseCapital { amount, chain_ref } => self.house_capital(*amount, chain_ref, events),
            Command::PlaceOrder(req) => return self.place_order(req, None, events),
            Command::CancelOrder { account, order_id, auth } => {
                self.cancel_order(*account, *order_id, auth.as_ref(), events)
            }
            Command::CancelAll { account, auth } => self.cancel_all(*account, auth.as_ref(), events),
            Command::Admin(_) | Command::SignedAdmin(_) => {
                let (result, walks) = self.collecting_walks(|engine| engine.sequenced_admin(&run.cmd.cmd, events));
                // An activation's outcome follows its migration's steps, which `dispatch` runs.
                if self.migration.is_some() {
                    return None;
                }
                return self.admin_outcome(result, walks, true, events);
            }
            Command::PassProposal(passed) => {
                let pass = |engine: &mut Self, events: &mut Events| {
                    engine.pass_proposal(passed, events);
                    Ok(())
                };
                return self.admin_dispatch(pass, false, events);
            }
            Command::ProveFault(fault) => self.prove_fault(fault, events),
            Command::Stake { account, amount, block, chain_ref, .. } => {
                self.stake(*account, *amount, *block, chain_ref, events)
            }
            Command::StakingProgress { block, block_hash, block_time, named_turn } => {
                self.staking_progress(*block, *block_hash, *block_time, *named_turn, events)
            }
            Command::Unstake { account, amount, block, chain_ref, .. } => {
                self.unstake(*account, *amount, *block, chain_ref, events)
            }
            Command::Slash(slash) => self.slash_stake(slash, events),
            Command::SwitchRotation { enabled, election_cancelled, block, chain_ref, .. } => {
                self.switch_rotation(*enabled, *election_cancelled, *block, chain_ref, events)
            }
            Command::ElectOperator(election) => self.elect_operator(election, events),
            Command::InstallOperator(installation) => {
                self.install_operator(installation, events);
                self.note_turns_drawn(events.recalled());
            }
            Command::AdoptRotationSet(adoption) => self.adopt_rotation_set(adoption, events),
            Command::AssignTurn(assignment) => {
                self.assign_turn(assignment, events);
                self.note_turns_drawn(events.recalled());
            }
            Command::TurnTaken { turn, release } => self.take_turn(*turn, *release, events),
            Command::RegisterSessionKey { account, session_key, expires_at, auth } => {
                self.register_session_key(*account, *session_key, *expires_at, auth.as_ref(), events)
            }
            Command::RevokeSessionKey { account, session_key, auth } => {
                self.revoke_session_key(*account, *session_key, auth.as_ref(), events)
            }
            Command::RefusedRequest(request) => self.refuse_request(request, events),
            // The access variants always dispatch to `access_dispatch` first.
            _ => unreachable!("access command dispatched above"),
        }
        None
    }

    /// From `V16`, once a `SetParams` applied, each account's toxicity history clamped to its memory, one account a
    /// unit (`Engine::clamp_toxicity_history`), before the markouts, which alone read it, are scored.
    fn toxicity_clamp(&mut self, run: &mut Run<'_>) -> Flow {
        let applied = run.cmd.cmd.sets_params() && run.events.recalled().any(|event| *event == Event::AdminApplied);
        let after = run.program.frame().cursor.map(Cursor::account);
        let Some(account) = applied.then(|| self.clamp_toxicity_history(after, run.stepping)).flatten() else {
            return Flow::Next;
        };
        run.program.frame_mut().cursor = Some(Cursor::Account(account));
        Flow::More
    }

    /// Before `V23`, an applied benchmark batch's rollovers, which wait for its rates.
    fn late_rollovers(&mut self, run: &mut Run<'_>) -> Flow {
        let benchmark_batch = self.protocol_version >= ProtocolVersion::V18 && run.cmd.cmd.is_benchmark_batch();
        if self.protocol_version < ProtocolVersion::V23
            && benchmark_batch
            && run.events.recalled().any(|event| *event == Event::AdminApplied)
        {
            self.run_rollovers(&mut run.events);
        }
        Flow::Next
    }

    /// The accounts the command's fills touched, checked for close-out once its fills are done, one a walk's unit.
    fn filled_check(&mut self, run: &mut Run<'_>) -> Flow {
        self.walk_phase(run, |engine, run| engine.begin_filled_check(Some(&run.cmd.cmd), &mut run.events))
    }

    /// From `V13`, opens the refresh of every market's stress level at one house NAV, taking back an admin command's
    /// outcome to re-append after it, and records the house's trading result at that NAV from `V62`.
    fn stress_begin(&mut self, run: &mut Run<'_>) -> Flow {
        run.program.locals.stress = self.open_stress_refresh(&run.cmd.cmd, &mut run.events);
        run.events.release_hold();
        Flow::Next
    }

    /// Refreshes each market's stress level, in market order, one a unit.
    fn stress_markets(&mut self, run: &mut Run<'_>) -> Flow {
        let Some(nav) = run.program.locals.stress.as_ref().map(|refresh| refresh.nav) else { return Flow::Next };
        let mut cursor = run.program.frame().cursor.map(Cursor::market);
        if run.stepping && cursor.is_none() {
            run.program.frame_mut().left = self.markets.len() as u64;
        }
        loop {
            let after = cursor.map_or(Bound::Unbounded, Bound::Excluded);
            let Some(market) = self.markets.range((after, Bound::Unbounded)).next().map(|(id, _)| *id) else {
                return Flow::Next;
            };
            self.refresh_stress(market, nav, &mut run.events);
            cursor = Some(market);
            if run.stepping {
                let frame = run.program.frame_mut();
                frame.cursor = Some(Cursor::Market(market));
                // The refresh lists and removes no market, so the count taken at the first is what is left.
                frame.left -= 1;
                return if frame.left == 0 { Flow::Next } else { Flow::More };
            }
        }
    }

    /// Re-appends the admin outcome the refresh took back, so it stays the command's last event so far.
    fn stress_end(&mut self, run: &mut Run<'_>) -> Flow {
        if let Some(refresh) = run.program.locals.stress.take() {
            run.events.extend(refresh.outcome);
        }
        Flow::Next
    }

    /// After the command, so a price arriving at the horizon is the one marked against, one markout a unit.
    fn markouts(&mut self, run: &mut Run<'_>) -> Flow {
        self.walk_phase(run, |engine, _| engine.begin_markouts())
    }

    /// From `V22`, approves the FIFO queue's head withdrawals the physical cash can pay, one a unit, at most
    /// `MAX_WITHDRAWAL_APPROVALS_PER_COMMAND` a command.
    fn withdrawals(&mut self, run: &mut Run<'_>) -> Flow {
        if self.protocol_version < ProtocolVersion::V22 {
            return Flow::Next;
        }
        self.bounded_walk(run, MAX_WITHDRAWAL_APPROVALS_PER_COMMAND, Engine::approve_withdrawal_head)
    }

    /// From `V95`, pays the redemption queue's due head while house cash covers it, one a unit, at most
    /// `MAX_PAYMENTS_PER_COMMAND` a command.
    fn note_payments(&mut self, run: &mut Run<'_>) -> Flow {
        if self.protocol_version < ProtocolVersion::V95 || self.notes.is_none() {
            return Flow::Next;
        }
        self.bounded_walk(run, MAX_PAYMENTS_PER_COMMAND, Engine::pay_note_head)
    }

    /// Runs `take`, which acts on a queue's head and says whether it took one, up to `bound` times a command, one a
    /// unit when stepping. The frame's `left` counts the takes the bound leaves.
    fn bounded_walk(&mut self, run: &mut Run<'_>, bound: usize, take: fn(&mut Engine, &mut Events) -> bool) -> Flow {
        let frame = run.program.frame_mut();
        if frame.cursor.is_none() {
            frame.left = bound as u64;
        }
        loop {
            let frame = run.program.frame_mut();
            if frame.left == 0 || !take(self, &mut run.events) {
                return Flow::Next;
            }
            let frame = run.program.frame_mut();
            frame.left -= 1;
            frame.cursor = Some(Cursor::Index(bound as u64 - frame.left));
            if run.stepping {
                return if frame.left == 0 { Flow::Next } else { Flow::More };
            }
        }
    }
}

/// Whether `cmd` is an admin command, whose outcome stays its last event through the checks after its dispatch.
pub(crate) fn is_admin(cmd: &Command) -> bool {
    matches!(cmd, Command::Admin(_) | Command::SignedAdmin(_) | Command::ApplyProposal(_))
}

impl Cursor {
    /// The position a list walk has reached.
    fn index(self) -> usize {
        let Cursor::Index(at) = self else { panic!("a list walk's cursor is an index") };
        usize::try_from(at).expect("a position in a list held in memory")
    }

    /// The account an account walk last took.
    fn account(self) -> AccountId {
        let Cursor::Account(account) = self else { panic!("an account walk's cursor is an account") };
        account
    }

    /// The market a market walk last took.
    fn market(self) -> MarketId {
        let Cursor::Market(market) = self else { panic!("a market walk's cursor is a market") };
        market
    }
}
