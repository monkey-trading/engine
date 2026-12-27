//! A resumed naming of the exit terms' gaps that no honest unit leaves is refused before it changes anything, each case
//! by one check alone (`ReceiptCoverage::admits_naming`), and the naming an honest unit leaves steps.

use engine_core::merkle::MAX_EXIT_GAPS;
use engine_core::protocol::ProtocolVersion;
use serde_json::{Value, json};

use crate::malformed::{Case, at_dispatch, refused, until_walk};
use crate::reorg::rejected;
use crate::{FRONTIER_BLOCK, credit_command, deposit, populated, reverse};

#[test]
fn an_exit_terms_naming_no_unit_can_go_on_from_is_refused() {
    // The populated receipts leave ids 1, 6 and 12 missing below the highest, 13, with no principal recorded; a
    // reversal adds id 3 with its 10 USDC, the only principal the exclusion leaves; a credit at id 120, then its
    // reversal, leave the run 14 to 120. The credit at id 100 splits it: its refresh names the gaps at 1, 3, 6 and 12
    // and the run 14 to 99 that the credit leaves below its cursor, 101, past which the run 101 to 120 lies.
    let (mut h, client) = populated(ProtocolVersion::LATEST, 10);
    reverse(&mut h, &deposit(3, FRONTIER_BLOCK + 2, &client));
    let far = deposit(120, FRONTIER_BLOCK + 30, &client);
    assert_eq!(rejected(&h.cmd(credit_command(&far))), None);
    reverse(&mut h, &far);
    let cmd = credit_command(&deposit(100, FRONTIER_BLOCK + 31, &client));
    let (mut engine, input, at_start) = at_dispatch(&h, cmd);
    let (honest, refresh) = until_walk(&mut engine, &input, at_start, "terms", |walk| walk["naming"].is_object());
    let naming = refresh["naming"].clone();
    let fields = ["base", "cursor", "next", "run_end", "gaps"].map(|field| naming[field].clone());
    let named = [json!(1), json!(101), json!(2), json!(1), json!([1])];
    assert_eq!(fields, named, "the first naming unit names the first gap, which no principal holds: {naming}");
    let edited = |changes: &[(&str, Value)]| {
        let mut walk = naming.clone();
        for (field, value) in changes {
            walk[*field] = value.clone();
        }
        json!({ "base": refresh["base"], "naming": walk })
    };
    // The most gaps the terms hold and one more, in order below the cursor, the last in the run 14 to 99.
    let full: Vec<u64> = [1, 3, 6, 12].into_iter().chain(14..).take(MAX_EXIT_GAPS + 1).collect();
    let past = full.last().expect("gaps") + 1;
    // The naming `start_naming` gives at the base, which no unit leaves: the unit that starts a naming names its first
    // gap before it yields.
    let start = json!({ "base": 1, "cursor": 101, "next": 1, "named": naming["named"] });
    // #2068's case, principal named with no gap, within what the exclusion leaves: the refusal of a naming with no gap
    // covers it.
    let principal = json!({ "base": 1, "cursor": 101, "next": 1, "named": "10" });
    let crossing = json!({ "to": 100, "after": 13, "crossed": "0" });
    let cases: [Case<'_>; 15] = [
        ("a naming from another base", edited(&[("base", json!(0))])),
        ("a naming to another cursor", edited(&[("cursor", json!(102))])),
        ("a gap below the base", edited(&[("gaps", json!([0, 1]))])),
        ("gaps out of order", edited(&[("gaps", json!([3, 1]))])),
        ("a gap at the cursor", edited(&[("gaps", json!([1, 101])), ("next", json!(102)), ("run_end", json!(120))])),
        (
            "more gaps than the terms hold",
            edited(&[("gaps", json!(full)), ("next", json!(past)), ("run_end", json!(99))]),
        ),
        ("the naming that starts, with no gap named", json!({ "base": refresh["base"], "naming": start })),
        ("gaps named with no run", edited(&[("run_end", Value::Null)])),
        ("a next id that names the last gap again", edited(&[("next", json!(1))])),
        ("a run end that is not the run's", edited(&[("run_end", json!(7))])),
        ("a gap no missing run holds", edited(&[("gaps", json!([1, 2])), ("next", json!(3))])),
        ("a negative principal named", edited(&[("named", json!("-1"))])),
        ("a principal named with no gap", json!({ "base": refresh["base"], "naming": principal })),
        ("a principal past what the exclusion leaves", edited(&[("named", json!("11"))])),
        ("a naming beside a crossing", json!({ "base": refresh["base"], "crossing": crossing, "naming": naming })),
    ];
    refused(&mut engine, &input, &honest, "terms", &cases, &refresh);
}
