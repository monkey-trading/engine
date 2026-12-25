//! A continuation naming a walk no unit can go on from is refused before it changes anything: each case edits an
//! honest continuation at the walk's phase in the one field it names, and the unedited walk, or one edited to a place
//! a unit can go on from, steps.

use engine_core::Fixed;
use engine_core::awards::{AwardApproval, Severity};
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::eip712::B256;
use engine_core::governance::VotedChange;
use engine_core::machine::{CommandInput, Phase, StepError};
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;
use serde_json::{Value, json};

use crate::common::Harness;
use crate::common::micro::{at_phase, copy, with_walk};
use crate::common::notes::{governed, holder, pass, voting};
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
    let epochs = |walk: Value| json!({ "epochs": walk });
    let holders = |accrual: Value| {
        epochs(json!({ "by": until, "limit": 4, "walked": 1, "epoch": { "stage": { "holders": accrual } } }))
    };
    let cases: [Case<'_>; 9] = [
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
            "a change of terms accruing while none waits",
            json!({ "terms": { "by": until, "accrual": { "until": until } } }),
        ),
        ("a change of terms due by another time than the command's", json!({ "terms": { "by": until - 1 } })),
    ];
    refused(&h, Command::Tick, until, Phase::NotesSettle, "notes", &cases, &holders(json!({ "until": until })));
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
    let cases: [Case<'_>; 11] = [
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
    ];
    let fits = close(json!({ "excess": "10" }), stakes);
    refused(&h, Command::Tick, end, Phase::StakingClose, "staking", &cases, &fits);
}

#[test]
fn a_voted_walk_no_unit_can_go_on_from_is_refused() {
    let mut h = governed(ProtocolVersion::LATEST, "90000000");
    let approval = AwardApproval {
        recipient: AccountId([0x7e; 20]),
        severity: Severity::Low,
        advisory: "GHSA-cccc-0001".into(),
        amount: Severity::Low.amount(),
    };
    let command = AdminCommand::ApproveAward(approval);
    pass(&mut h, 7, false, &command);
    h.advance(NOTICE_MS);
    while h.engine.catch_up_pending(h.ts) {
        h.cmd(Command::Tick);
    }
    let voted = Command::ApplyProposal(Box::new(VotedChange { proposal: 7, command }));
    let cases: [Case<'_>; 1] = [("a change of terms' accrual for an award", json!({ "terms": { "until": h.ts } }))];
    refused(&h, voted.clone(), h.ts, Phase::Dispatch, "voted", &cases, &json!({ "award": { "next": 5 } }));
    // The award's own walk before its dispatch, which would resume it without taking the proposal.
    let mut engine = copy(&h.engine);
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: voted }, None);
    let early = at_phase(&mut engine, &input, Phase::NotesSettle);
    let refused = engine.step(with_walk(&early, "voted", &json!({ "award": { "next": 0 } })), &input);
    assert_eq!(refused.map(|(_, report)| report), Err(StepError::Malformed), "an award's walk before its dispatch");
}

#[test]
fn a_walk_under_way_outside_its_phase_is_refused() {
    let (h, _) = held(1);
    let walks: [(&str, Value); 4] = [
        ("staking", json!({ "step": "next" })),
        ("voted", json!({ "award": {} })),
        ("note_terms", json!({ "by": h.ts })),
        ("binaries", json!({ "budget": 1 })),
    ];
    let mut engine = copy(&h.engine);
    let input = CommandInput::new(Sequenced { seq: h.log.len() as u64, ts: h.ts, cmd: Command::Tick }, None);
    let honest = at_phase(&mut engine, &input, Phase::NotesSettle);
    for (local, walk) in walks {
        let refused = engine.step(with_walk(&honest, local, &walk), &input).map(|(_, report)| report);
        assert_eq!(refused, Err(StepError::Malformed), "{local} in the notes' phase");
    }
    engine.step(honest, &input).expect("the honest unit");
}
