//! A command's phases, in the order `Engine::apply` runs them. Each runs as one unit but a walk, which takes one
//! member a unit in a micro-step and runs to its end in the live path. A phase that ends the command early (a turn
//! taken, an activation, a deferred catch-up) returns `Flow::Done`.

use std::ops::Bound;

use crate::access::CreditScreening;
use crate::admin::{admin_event, push_admin_event};
use crate::command::Command;
use crate::derived::DerivedOutput;
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::machine::{Cursor, Flow, Phase, Progress, Run};
use crate::notes::{MAX_PAYMENTS_PER_COMMAND, NotesSettle, TermsChange};
use crate::protocol::ProtocolVersion;
use crate::staking::StakingClose;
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
            Phase::TurnTaken => self.turn_taken(run),
            Phase::Early => self.early(run),
            Phase::Timeline => self.timeline(run),
            Phase::Prices => self.prices(run),
            Phase::CorporateTail => self.corporate_tail(run),
            Phase::Rollovers => self.rollovers(run),
            Phase::Dispatch => self.dispatch(run),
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
        // Each command checks the accounts its fills touched before it returns, on every path that may follow a fill.
        assert!(self.filled_accounts.is_empty(), "each command checks the accounts its fills touched");
        if is_admin(&sequenced.cmd) {
            run.events.start_hold();
        }
        self.ensure_hot_indexes();
        self.derived = DerivedOutput::default();
        self.fill_times.clear();
        self.last_seq = Some(sequenced.seq);
        let last_now = self.now;
        run.program.locals.last_now = last_now;
        self.now = sequenced.ts;
        self.command_ms = sequenced.ts;
        // From `V50` the time since the last command was served under the office it left, before
        // this command's handover moves it.
        self.accrue_time_in_office(last_now);
        // From `V35` a rotation whose notice has run hands over before the command is authorised.
        self.apply_due_rotation(sequenced.ts, &mut run.events);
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
        }
        let Some(close) = run.program.locals.emission.as_mut() else { return Flow::Next };
        if !run.stepping {
            for (account, result) in self.period_results.take_all() {
                self.weigh_emission(account, &result, close);
            }
            return Flow::Next;
        }
        let Some((account, result)) = self.period_results.pop_first() else { return Flow::Next };
        self.weigh_emission(account, &result, close);
        let frame = run.program.frame_mut();
        frame.cursor = Some(Cursor::Account(account));
        frame.left = self.period_results.len() as u64;
        if frame.left == 0 { Flow::Next } else { Flow::More }
    }

    /// Allocates the closing period's budget to each weighed account, one a unit.
    fn emission_allocate(&mut self, run: &mut Run<'_>) -> Flow {
        let Some(close) = run.program.locals.emission.as_ref() else { return Flow::Next };
        let from = run.program.frame().cursor.map_or(0, Cursor::index);
        let to = if run.stepping { (from + 1).min(close.weights.len()) } else { close.weights.len() };
        let mut allocated = 0;
        for at in from..to {
            let (account, weight) = close.weights[at];
            allocated += self.allocate_emission(account, weight, close, &mut run.events);
        }
        let close = run.program.locals.emission.as_mut().expect("read above");
        close.allocated.0 += allocated;
        let left = close.weights.len() - to;
        let frame = run.program.frame_mut();
        frame.cursor = Some(Cursor::Index(to as u64));
        frame.left = left as u64;
        if left == 0 { Flow::Next } else { Flow::More }
    }

    /// Closes the period: its outcome, the later periods the time passed with no command, and the totals.
    fn emission_close(&mut self, run: &mut Run<'_>) -> Flow {
        if let Some(close) = run.program.locals.emission.take() {
            self.close_emission(&close, &mut run.events);
        }
        Flow::Next
    }

    /// From `V95` the notes accrue to each epoch's end passed and take any terms due, before any close (`notes`), one
    /// holding a unit; from `V100` a command past more epochs than the bound accrues its share and closes nothing, and
    /// is deferred later.
    fn notes_settle(&mut self, run: &mut Run<'_>) -> Flow {
        let settle = run.program.locals.notes.get_or_insert_with(|| NotesSettle::before(self));
        let Progress::Done(behind) = self.settle_notes(settle, &mut run.events, run.stepping) else {
            return Flow::More;
        };
        let locals = &mut run.program.locals;
        locals.notes = None;
        locals.notes_behind = behind;
        locals.staking_activation = run.cmd.cmd.changes_staking_reserves(self.protocol_version);
        Flow::Next
    }

    /// Closes the staking epochs ended, unless the command changes the reserves or the notes are behind, one account,
    /// award or staker a unit.
    fn staking_close(&mut self, run: &mut Run<'_>) -> Flow {
        let locals = &mut run.program.locals;
        if locals.staking_activation || locals.notes_behind {
            return Flow::Next;
        }
        let close = locals.staking.get_or_insert_with(StakingClose::default);
        let Progress::Done(()) = self.close_epochs(close, &mut run.events, run.stepping) else { return Flow::More };
        run.program.locals.staking = None;
        Flow::Next
    }

    /// From `V51` a turn taken, and from `V112` a resumption after a rollback, apply alone (`alone`): no market,
    /// rollover or corporate catch-up runs in its command.
    fn turn_taken(&mut self, run: &mut Run<'_>) -> Flow {
        if self.apply_alone(&run.cmd.cmd, &mut run.events) { Flow::Done } else { Flow::Next }
    }

    /// From `V23`, installs authenticated dated history before catch-up, without letting today's incoming quote price
    /// any earlier rollover or corporate boundary: a benchmark batch or an activation applies here. An activation,
    /// like a rejected benchmark batch, leaves every missed rollover and due corporate boundary to the next admitted
    /// command, which the node holds until the dated snapshot is in; a command the notes are behind on is deferred.
    /// From `V114` its activation's later units move the collections that take leaves of their own (`relayout`).
    fn early(&mut self, run: &mut Run<'_>) -> Flow {
        if self.relayout.is_some() {
            return self.relayout(run);
        }
        if self.protocol_version < ProtocolVersion::V23 {
            return Flow::Next;
        }
        let cmd = &run.cmd.cmd;
        let staking_activation = run.program.locals.staking_activation;
        let activation = cmd.is_activation() || staking_activation;
        // An activation that changes the reserves applies, then closes the epochs ended under its rules, one account,
        // award or staker a unit.
        if let Some(close) = run.program.locals.staking.as_mut() {
            let Progress::Done(()) = self.close_epochs(close, &mut run.events, run.stepping) else { return Flow::More };
            run.program.locals.staking = None;
        } else if cmd.is_benchmark_batch() || activation {
            let result = match cmd {
                Command::Admin(cmd) => self.unsigned_admin(cmd, &mut run.events),
                Command::SignedAdmin(req) => self.signed_admin(req, &mut run.events),
                Command::ApplyProposal(voted) => self.apply_proposal(voted, &mut run.events),
                _ => unreachable!("benchmark batches and activations are admin commands"),
            };
            let applied = result.is_ok();
            run.program.locals.early_outcome = Some(admin_event(result));
            if staking_activation && applied {
                let close = run.program.locals.staking.insert(StakingClose::default());
                let Progress::Done(()) = self.close_epochs(close, &mut run.events, run.stepping) else {
                    return Flow::More;
                };
                run.program.locals.staking = None;
            }
        }
        let early_outcome = &mut run.program.locals.early_outcome;
        if activation || matches!(early_outcome, Some(Event::AdminRejected { .. })) {
            self.check_filled_accounts(None, &mut run.events);
            run.events.extend(early_outcome.take());
            // From `V114` its activation moves the collections that take leaves of their own next, one a unit.
            return if self.relayout.is_some() { Flow::More } else { Flow::Done };
        }
        if run.program.locals.notes_behind {
            self.defer_notes_catch_up(&mut run.events, early_outcome.take());
            return Flow::Done;
        }
        Flow::Next
    }

    /// From `V114`'s activation, in the units of its phase after the one that activates it, moves each entry of the
    /// collections that take leaves of their own into its leaf, one a unit, and ends the command once the last has
    /// moved (`merkle::relayout`). The last moved is the engine's, which the root commits, so the frame holds no cursor.
    fn relayout(&mut self, run: &mut Run<'_>) -> Flow {
        while let Some(more) = self.relayout_next() {
            if !more {
                return Flow::Done;
            }
            if run.stepping {
                return Flow::More;
            }
        }
        unreachable!("a relayout under way moves an entry")
    }

    /// From `V33` a gap of more than `MAX_CATCH_UP_BOUNDARIES` boundaries defers the command, reporting the outcome of
    /// a benchmark batch already applied. The boundaries it walked may have filled triggered orders and levels, whose
    /// accounts it checks first.
    fn timeline(&mut self, run: &mut Run<'_>) -> Flow {
        if self.protocol_version < ProtocolVersion::V23 {
            return Flow::Next;
        }
        let (last_now, ts) = (run.program.locals.last_now, run.cmd.ts);
        let Some(margin) = self.run_corporate_timeline(last_now, ts, &mut run.events) else {
            self.check_filled_accounts(None, &mut run.events);
            run.events.extend(run.program.locals.early_outcome.take());
            return Flow::Done;
        };
        run.program.locals.corporate_margin = margin;
        Flow::Next
    }

    /// From `V12`, a price command's quotes are stored first, then every market is brought to the sequenced time, so
    /// no fill or check, a rollover's included, acts on an index the market does not have at that time, or before it
    /// is processed.
    fn prices(&mut self, run: &mut Run<'_>) -> Flow {
        if self.protocol_version >= ProtocolVersion::V12 {
            let priced = match &run.cmd.cmd {
                Command::Prices { market, quotes } => self.store_family_quotes(*market, quotes, &mut run.events),
                _ => Vec::new(),
            };
            self.advance_markets(&priced, &mut run.events);
        }
        Flow::Next
    }

    /// From `V23`, the close-outs a corporate boundary's margin calls for, then a rollover due at the sequenced time.
    fn corporate_tail(&mut self, run: &mut Run<'_>) -> Flow {
        if self.protocol_version >= ProtocolVersion::V23 {
            if run.program.locals.corporate_margin {
                self.check_all_closeouts(&mut run.events);
            }
            if self.next_rollover == Some(self.now) {
                self.run_one_rollover(&mut run.events);
            }
        }
        Flow::Next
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

    /// The command's own action: a passed change's walk one member a unit (`Engine::apply_voted`).
    fn dispatch(&mut self, run: &mut Run<'_>) -> Flow {
        let events = &mut run.events;
        let early_outcome = &mut run.program.locals.early_outcome;
        let v12 = self.protocol_version >= ProtocolVersion::V12;
        // From `V114` a command carrying a string past its cap is refused before it acts (`bounds`).
        if self.protocol_version >= ProtocolVersion::V114
            && let Some(reason) = run.cmd.cmd.input_breach()
        {
            events.push(Event::InputRefused { reason });
            return Flow::Next;
        }
        if self.access_dispatch(&run.cmd.cmd, events) {
            // The access-screened commands and the V24 raw-funding wraps are handled.
            return Flow::Next;
        }
        match &run.cmd.cmd {
            _ if early_outcome.is_some() => events.extend(early_outcome.take()),
            Command::ApplyProposal(voted) => {
                let walk = &mut run.program.locals.voted;
                let Progress::Done(result) = self.apply_voted(voted, walk, events, run.stepping) else {
                    return Flow::More;
                };
                *walk = None;
                push_admin_event(result, events);
            }
            // From `V12` the quotes are stored and processed above.
            Command::Prices { .. } if v12 => {}
            Command::Prices { market, quotes } => self.on_prices(*market, quotes, events),
            Command::Tick => self.refresh_all_sessions(events),
            Command::Deposit { account, amount, chain_ref } => self.deposit(*account, *amount, chain_ref, events),
            Command::CustodyFinalised(checkpoint) => self.advance_custody_checkpoint(*checkpoint, events),
            Command::CustodyDeposit(update) => self.update_deposit(update, CreditScreening::default(), events),
            Command::CustodyReorganisation { moves } => self.reorganise_deposits(moves, events),
            Command::Withdraw { account, amount, auth } => {
                self.withdraw(*account, *amount, auth.as_ref(), None, events)
            }
            Command::HouseCapital { amount, chain_ref } => self.house_capital(*amount, chain_ref, events),
            Command::PlaceOrder(req) => self.place_order(req, None, events),
            Command::CancelOrder { account, order_id, auth } => {
                self.cancel_order(*account, *order_id, auth.as_ref(), events)
            }
            Command::CancelAll { account, auth } => self.cancel_all(*account, auth.as_ref(), events),
            Command::Admin(cmd) => push_admin_event(self.unsigned_admin(cmd, events), events),
            Command::SignedAdmin(req) => push_admin_event(self.signed_admin(req, events), events),
            Command::PassProposal(passed) => self.pass_proposal(passed, events),
            Command::ProveFault(fault) => self.prove_fault(fault, events),
            Command::Stake { account, amount, block, chain_ref } => {
                self.stake(*account, *amount, *block, chain_ref, events)
            }
            Command::StakingProgress { block, block_hash, block_time, named_turn } => {
                self.staking_progress(*block, *block_hash, *block_time, *named_turn, events)
            }
            Command::Unstake { account, amount, block, chain_ref } => {
                self.unstake(*account, *amount, *block, chain_ref, events)
            }
            Command::Slash(slash) => self.slash_stake(slash, events),
            Command::SwitchRotation { enabled, election_cancelled, block, chain_ref } => {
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
            // The access variants always dispatch to `access_dispatch` first.
            _ => unreachable!("access command dispatched above"),
        }
        Flow::Next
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

    /// The accounts the command's fills touched, checked for close-out once its fills are done.
    fn filled_check(&mut self, run: &mut Run<'_>) -> Flow {
        self.check_filled_accounts(Some(&run.cmd.cmd), &mut run.events);
        Flow::Next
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

    /// After the command, so a price arriving at the horizon is the one marked against.
    fn markouts(&mut self, _run: &mut Run<'_>) -> Flow {
        self.process_markouts();
        Flow::Next
    }

    /// From `V22`, approves the FIFO queue's head withdrawals the physical cash can pay, one a unit, at most
    /// `MAX_WITHDRAWAL_APPROVALS_PER_COMMAND` a command.
    fn withdrawals(&mut self, run: &mut Run<'_>) -> Flow {
        if self.protocol_version < ProtocolVersion::V22 {
            return Flow::Next;
        }
        self.bounded_walk(run, MAX_WITHDRAWAL_APPROVALS_PER_COMMAND, Engine::approve_withdrawal_head)
    }

    /// From `V95`, the senior notes' terms whose wait has run, once every holding has accrued to their time, one a unit.
    fn note_terms(&mut self, run: &mut Run<'_>) -> Flow {
        if self.protocol_version < ProtocolVersion::V95 || self.notes.is_none() {
            return Flow::Next;
        }
        let change = run.program.locals.note_terms.get_or_insert_with(|| TermsChange::by(self.now));
        let Progress::Done(_) = self.change_waiting_terms(change, &mut run.events, run.stepping) else {
            return Flow::More;
        };
        run.program.locals.note_terms = None;
        Flow::Next
    }

    /// From `V95`, pays the redemption queue's due head while house cash covers it, one a unit, at most
    /// `MAX_PAYMENTS_PER_COMMAND` a command.
    fn note_payments(&mut self, run: &mut Run<'_>) -> Flow {
        if self.protocol_version < ProtocolVersion::V95 || self.notes.is_none() {
            return Flow::Next;
        }
        self.bounded_walk(run, MAX_PAYMENTS_PER_COMMAND, Engine::pay_note_head)
    }

    /// From `V107` the binaries past their expiry settle, from `V109` in `Tick`s only, one holder a unit, then the next
    /// ladders list.
    fn binaries(&mut self, run: &mut Run<'_>) -> Flow {
        let locals = &mut run.program.locals;
        if locals.binaries.is_none() {
            locals.binaries = self.open_binary_settlement(&run.cmd.cmd);
        }
        if let Some(settlement) = locals.binaries.as_mut() {
            let Progress::Done(()) = self.settle_binaries(settlement, &mut run.events, run.stepping) else {
                return Flow::More;
            };
            run.program.locals.binaries = None;
        }
        self.list_binaries(&mut run.events);
        Flow::Next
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
