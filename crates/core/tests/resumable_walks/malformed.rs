//! A continuation naming a walk no unit can go on from is refused before it changes anything: each case edits an
//! honest continuation at the walk's phase in the one field it names, and the unedited walk, or one edited to a place
//! a unit can go on from, steps.

use engine_core::Fixed;
use engine_core::awards::{AwardApproval, Severity};
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::eip712::B256;
use engine_core::event::Event;
use engine_core::governance::VotedChange;
use engine_core::machine::{CommandInput, Phase, StepError};
use engine_core::notes::{NoteTerms, NoteTermsSet};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;
use serde_json::{Value, json};

use crate::common::Harness;
use crate::common::micro::{at_phase, copy, with_walk};
use crate::common::notes::{governed, holder, pass, terms, vote_in, voting};
use crate::notes::held;

/// A named change to a continuation's locals.
type Case<'a> = (&'a str, Value);

/// Steps `input`'s command on a copy of `h`'s engine to `phase`, then checks each case's walk in `local` is refused,
/// changing nothing, and `fits` steps.
fn refused(h: &Harness, cmd: Command, ts: i64, phase: Phase, local: &str, cases: &[Case<'_>], fits: &Value) {
    let mut engine = copy(&h.engine);
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts, cmd }, None);
    let honest = at_phase(&mut engine, &input, phase);
    let root = engine.state_root();
    for (case, walk) in cases {
        let refused = engine.step(with_walk(&honest, local, walk), &input).map(|(_, report)| report);
        assert_eq!(refused, Err(StepError::Malformed), "{case}");
        assert_eq!(engine.state_root(), root, "{case} changes nothing");
    }
    engine.step(with_walk(&honest, local, fits), &input).expect("a walk a unit can go on from");
}

#[test]
fn a_notes_walk_no_unit_can_go_on_from_is_refused() {
    let (h, _) = held(2);
    let notes = h.engine.notes().expect("the notes are open");
    let config = h.engine.staking().expect("staking is initialised").config;
    let until = config.epoch_end(notes.accrued_epochs);
    let past_claims = (notes.claims + Fixed::ONE).to_string();
    let claims = notes.claims.to_string();
    let epochs = |walk: Value| json!({ "epochs": walk });
    let holders = |accrual: Value| {
        epochs(json!({ "by": until, "limit": 4, "walked": 1, "epoch": { "stage": { "holders": accrual } } }))
    };
    let cases: [Case<'_>; 10] = [
        ("an epochs' walk past its limit", epochs(json!({ "by": until, "limit": 4, "walked": 5 }))),
        ("an epochs' walk under another limit", epochs(json!({ "by": until, "limit": 5 }))),
        ("an epochs' walk to another time than the command's", epochs(json!({ "by": until + 1, "limit": 4 }))),
        (
            "an epoch under way before the walk has taken one",
            epochs(json!({ "by": until, "limit": 4, "epoch": { "stage": { "holders": { "until": until } } } })),
        ),
        ("a holders' walk to another time than the epoch's end", holders(json!({ "until": until - 1 }))),
        ("a holders' walk that gained more than the claims", holders(json!({ "until": until, "gained": past_claims }))),
        (
            "an epoch that added more than the claims",
            epochs(json!({ "by": until, "limit": 4, "walked": 1, "epoch": {
                "accrued": past_claims, "stage": { "holders": { "until": until } }
            } })),
        ),
        (
            "an epoch whose holders' walk gained, with what it added, more than the claims",
            epochs(json!({ "by": until, "limit": 4, "walked": 1, "epoch": {
                "accrued": claims, "stage": { "holders": { "until": until, "gained": claims } }
            } })),
        ),
        (
            "a change of terms accruing while none waits",
            json!({ "terms": { "by": until, "accrual": { "until": until } } }),
        ),
        ("a change of terms due by another time than the command's", json!({ "terms": { "by": until - 1 } })),
    ];
    refused(&h, Command::Tick, until, Phase::NotesSettle, "notes", &cases, &holders(json!({ "until": until })));
}

#[test]
fn a_change_of_terms_whose_gain_with_its_epochs_passes_the_claims_is_refused() {
    let (mut h, _) = held(2);
    // A lower coupon is worse for holders: it waits out the cut notice.
    let worse = NoteTerms { coupon_bps: 400, ..terms(30_000) };
    let events = vote_in(&mut h, 2, &AdminCommand::SetNoteTerms(worse));
    let applies_at = events
        .iter()
        .find_map(|event| match event {
            Event::NoteTermsSet(NoteTermsSet { applies_at, .. }) => *applies_at,
            _ => None,
        })
        .expect("the change waits");
    // Every epoch's end before the change accrued, so the next epoch's accrual first takes the change.
    h.advance_to(applies_at - 1);
    while h.engine.catch_up_pending(h.ts) {
        h.cmd(Command::Tick);
    }
    h.cmd(Command::Tick);
    let notes = h.engine.notes().expect("the notes are open");
    let until = h.engine.staking().expect("staking is initialised").config.epoch_end(notes.accrued_epochs);
    assert!(until >= applies_at, "the next epoch ends at or after the change");
    let claims = notes.claims.to_string();
    h.advance_to(until);
    let epoch = |accrued: &str, gained: &str| {
        let accrual = json!({ "until": applies_at, "gained": gained });
        let stage = json!({ "terms": { "by": until, "accrual": accrual } });
        json!({ "epochs": { "by": until, "limit": 4, "walked": 1, "epoch": { "accrued": accrued, "stage": stage } } })
    };
    let cases: [Case<'_>; 1] =
        [("a change of terms whose gain, with what its epoch added, passes the claims", epoch(&claims, &claims))];
    refused(&h, Command::Tick, until, Phase::NotesSettle, "notes", &cases, &epoch("0", "0"));
}

#[test]
fn a_staking_close_no_unit_can_go_on_from_is_refused() {
    let mut h = voting(ProtocolVersion::LATEST, "90000000");
    holder(&mut h, 0x51, "1000");
    let config = h.engine.staking().expect("staking is initialised").config;
    let end = config.epoch_end(0);
    h.advance_to(end);
    let progress = Command::StakingProgress {
        block: h.log.len() as u64,
        block_hash: B256::repeat_byte(9),
        block_time: Some(end),
        named_turn: None,
    };
    h.cmd(progress);
    let close = |amounts: Value, step: Value| {
        let mut epoch = json!({ "closed": 0, "step": step });
        epoch.as_object_mut().expect("an object").extend(amounts.as_object().expect("an object").clone());
        json!({ "reserves": {}, "step": { "epoch": epoch } })
    };
    let stakes = json!({ "stakes": { "total": "0x0" } });
    let near_overflow = Fixed::from_raw(i128::MAX / 2).to_string();
    // A USDC base unit more than the house's cash, in base units.
    let beyond_cash = (h.engine.house_cash().raw() / 1_000 + 1).to_string();
    let credits = |total: &str| json!({ "credits": { "total": total, "to_stakers": "10" } });
    // A credit to the staker of 3 over a total of 2: its share of 2 is 3, which the excess of 10 still admits.
    let below_stake = {
        let stakes: Vec<(AccountId, u128)> = h.engine.staked_balances().iter().map(|(a, s)| (*a, s.0)).collect();
        let at = stakes.iter().position(|(_, staked)| *staked == 3).expect("the staker of 3");
        let after = at.checked_sub(1).map(|before| stakes[before].0);
        json!({ "credits": { "after": after, "total": "0x2", "to_stakers": "2" } })
    };
    let cases: [Case<'_>; 12] = [
        (
            "a walk of the accounts for an epoch the clocks have not ended",
            json!({ "step": { "reserves": { "closed": 1, "walk": { "sums": {} } } } }),
        ),
        (
            "a walk of the accounts whose sums are near overflow",
            json!({ "step": { "reserves": { "closed": 0, "walk": { "sums": { "reserved": near_overflow } } } } }),
        ),
        (
            "a close with no walk of the accounts",
            json!({ "step": { "epoch": { "closed": 0, "step": { "notes": { "by": end, "limit": u64::MAX } } } } }),
        ),
        (
            "an award paid before the notes accrue to the epoch's end",
            close(json!({ "awarded": "1", "allocated": "1" }), json!({ "notes": { "by": end, "limit": u64::MAX } })),
        ),
        (
            "an awards' payment short of the cap",
            close(json!({ "excess": "1000" }), json!({ "awards": { "left": "1" } })),
        ),
        ("an allocation past the excess", close(json!({ "excess": "10", "allocated": "11" }), stakes.clone())),
        ("an excess past what converts back", close(json!({ "excess": u128::MAX.to_string() }), stakes.clone())),
        (
            "an excess past the house's cash, all of it allocated, with no staker left to credit",
            close(
                json!({ "excess": beyond_cash, "allocated": beyond_cash }),
                json!({ "credits": { "after": AccountId([0xff; 20]), "total": "0x1", "to_stakers": "0" } }),
            ),
        ),
        (
            "a reserve near overflow carried to the next close",
            json!({ "reserves": { "reserved": near_overflow }, "step": "next" }),
        ),
        ("a credit over no stake", close(json!({ "excess": "10" }), credits("0x0"))),
        (
            "a credit whose next share passes what the excess leaves",
            close(json!({ "excess": "10", "allocated": "9" }), credits("0x4")),
        ),
        (
            "a credit over a total below the next stake, whose share the excess admits",
            close(json!({ "excess": "10" }), below_stake),
        ),
    ];
    let fits = close(json!({ "excess": "10" }), stakes);
    refused(&h, Command::Tick, end, Phase::StakingClose, "staking", &cases, &fits);
}

#[test]
fn a_voted_walk_no_unit_can_go_on_from_is_refused() {
    let mut h = governed(ProtocolVersion::LATEST, "90000000");
    let approval = |advisory: &str| {
        AdminCommand::ApproveAward(AwardApproval {
            recipient: AccountId([0x7e; 20]),
            severity: Severity::Low,
            advisory: advisory.into(),
            amount: Severity::Low.amount(),
        })
    };
    let (first, command) = (approval("GHSA-cccc-0001"), approval("GHSA-cccc-0002"));
    pass(&mut h, 6, false, &first);
    pass(&mut h, 7, false, &command);
    h.advance(NOTICE_MS);
    while h.engine.catch_up_pending(h.ts) {
        h.cmd(Command::Tick);
    }
    h.cmd(Command::ApplyProposal(Box::new(VotedChange { proposal: 6, command: first })));
    assert_eq!(h.engine.awards().len(), 1, "the first award is approved");
    let voted = Command::ApplyProposal(Box::new(VotedChange { proposal: 7, command }));
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: voted }, None);
    // Each walk resumed with the proposal still waiting: before the unit that takes it, or at it.
    let cases: [(&str, Phase, Value); 3] = [
        ("an award's walk before its dispatch", Phase::NotesSettle, json!({ "award": { "next": 0 } })),
        (
            "an award's walk past every award while the proposal waits",
            Phase::Dispatch,
            json!({ "award": { "next": 1 } }),
        ),
        ("a change of terms' accrual while the proposal waits", Phase::Dispatch, json!({ "terms": { "until": h.ts } })),
    ];
    for (case, phase, walk) in &cases {
        let mut engine = copy(&h.engine);
        let honest = at_phase(&mut engine, &input, *phase);
        let root = engine.state_root();
        let refused = engine.step(with_walk(&honest, "voted", walk), &input).map(|(_, report)| report);
        assert_eq!(refused, Err(StepError::Malformed), "{case}");
        assert_eq!(engine.state_root(), root, "{case} changes nothing");
    }
    let mut engine = copy(&h.engine);
    let dispatch = at_phase(&mut engine, &input, Phase::Dispatch);
    // The unit that takes the proposal begins the award's walk, which the next unit goes on from.
    let (taken, _) = engine.step(dispatch, &input).expect("the unit that takes the proposal");
    let locals: Value = serde_json::from_slice(&taken.encode()).expect("it encodes as JSON");
    assert_eq!(taken.frames()[0].phase, Phase::Dispatch, "the award's walk goes on at its dispatch");
    assert_eq!(locals["program"]["locals"]["voted"], json!({ "award": { "next": 1 } }), "past the first award");
    let refused = engine.step(with_walk(&taken, "voted", &json!({ "terms": { "until": h.ts } })), &input);
    assert_eq!(refused.map(|(_, report)| report), Err(StepError::Malformed), "a change of terms' accrual for an award");
    engine.step(with_walk(&taken, "voted", &json!({ "award": { "next": 1 } })), &input).expect("the award's walk");
}

#[test]
fn a_walk_under_way_outside_its_phase_is_refused() {
    let (h, _) = held(1);
    let walks: [(Phase, &str, Value); 6] = [
        (Phase::NotesSettle, "staking", json!({ "step": "next" })),
        (Phase::NotesSettle, "voted", json!({ "award": {} })),
        (Phase::NotesSettle, "note_terms", json!({ "by": h.ts })),
        (Phase::NotesSettle, "binaries", json!({ "budget": 1 })),
        (Phase::StakingClose, "notes", json!({ "epochs": { "by": h.ts, "limit": 4 } })),
        // A command that activates nothing closes no epoch in its early phase.
        (Phase::Early, "staking", json!({ "step": "next" })),
    ];
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: Command::Tick }, None);
    for (phase, local, walk) in walks {
        let mut engine = copy(&h.engine);
        let honest = at_phase(&mut engine, &input, phase);
        let root = engine.state_root();
        let refused = engine.step(with_walk(&honest, local, &walk), &input).map(|(_, report)| report);
        assert_eq!(refused, Err(StepError::Malformed), "{local} in {phase:?}");
        assert_eq!(engine.state_root(), root, "{local} in {phase:?} changes nothing");
        engine.step(honest, &input).expect("the honest unit");
    }
}
