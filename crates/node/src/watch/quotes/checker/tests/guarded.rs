//! These tests cover the vote's guard on a challenge.
//!
//! Each challenge names the rule set that judged its quote. It also names the price bond, read and approved, as the
//! most that it pays. The vote rejects the challenge once another rule set is current (`RulesChanged`), or once the
//! bond has risen above that amount (`BondAboveMax`).
//!
//! The tests check that nothing is paged as a refusal, whether the estimate rejects the challenge or the challenge
//! reverts once mined. At the next poll, the checker uses the rule set and the bond that its agreed block holds. Under
//! a new rule set, it judges the quote again and challenges naming that rule set. Under a higher bond, it approves that
//! bond and challenges again.

use super::*;
use crate::test_support::capture_alerts_and_resolutions;

/// Returns the rule set and the maximum bond that each challenge sent names, in order.
fn guards(fake: &Fake) -> Vec<(u64, u64)> {
    let sent = fake.sent.lock().unwrap();
    sent.iter()
        .filter_map(|(_, _, input)| challengeCall::abi_decode(input).ok())
        .map(|call| (call.expectedRules.to::<u64>(), call.maxBond.to::<u64>()))
        .collect()
}

/// Returns the number of challenges counted for BTC.
fn counted(checker: &Checker) -> u64 {
    checker.metrics.challenges.get_or_create(&MarketLabel { market: BTC }).get()
}

/// Returns whether the suspect's challenge is neither refused nor waited for, and no alert in `alerts` pages it as
/// refused.
fn unrefused(checker: &Checker, alerts: &mut tokio::sync::mpsc::UnboundedReceiver<crate::test_support::Alert>) -> bool {
    let progress = &checker.suspects[0].progress;
    let paged = raised(alerts, "alert").iter().any(|name| name == "watch_quote_challenge_refused");
    !paged && !progress.refused && progress.landed.is_none() && progress.challenges_before.is_none()
}

#[tokio::test]
async fn a_challenge_the_estimate_refuses_under_a_new_rule_set_is_judged_again_not_paged_refused() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-guard-estimate-rules");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    // Rule set 2 is current at the latest block, past the poll's block. The vote would reject a challenge naming rule
    // set 1.
    *fake.latest_rules.lock().unwrap() = Some(2);
    poll(&mut checker, &fake, &[5]).await;
    assert!(fake.sent.lock().unwrap().is_empty(), "nothing sent");
    assert!(unrefused(&checker, &mut alerts), "no refusal paged or kept");
    // The next poll's agreed block holds rule set 2, whose window and tolerance are rule set 1's.
    *fake.rules.lock().unwrap() = (2, 15);
    *fake.latest_rules.lock().unwrap() = None;
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(checker.suspects[0].rules_version, 2, "judged again under rule set 2");
    assert_eq!(guards(&fake), [(2, BOND)], "challenged naming rule set 2");
    assert_eq!(counted(&checker), 1);
}

#[tokio::test]
async fn a_challenge_the_estimate_refuses_for_a_risen_bond_approves_the_higher_bond_and_challenges_again_unrefused() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-guard-estimate-bond");
    let fake = Fake::holding(&[5]);
    *fake.allowance.lock().unwrap() = U256::from(BOND);
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    // A lost challenge's settlement doubled the bond after the poll's block. The vote would reject a challenge that
    // pays at most the bond that the poll read.
    *fake.latest_bond.lock().unwrap() = Some(2 * BOND);
    poll(&mut checker, &fake, &[5]).await;
    assert!(fake.sent.lock().unwrap().is_empty(), "nothing sent, the allowance covering the bond read");
    assert!(unrefused(&checker, &mut alerts), "no refusal paged or kept");
    // The next poll's agreed block holds the doubled bond. The checker approves it first, and names it as the most that
    // the challenge pays.
    *fake.bond.lock().unwrap() = 2 * BOND;
    *fake.latest_bond.lock().unwrap() = None;
    poll(&mut checker, &fake, &[]).await;
    let sent: Vec<(Address, u64)> = fake.sent.lock().unwrap().iter().map(|(to, nonce, _)| (*to, *nonce)).collect();
    assert_eq!(sent, [(USDC, 0), (VOTE, 1)], "the approval of the doubled bond, then the challenge");
    let approval = approveCall::abi_decode(&fake.sent.lock().unwrap()[0].2).unwrap();
    assert_eq!(approval.amount, U256::from(2 * BOND));
    assert_eq!(guards(&fake), [(1, 2 * BOND)], "paying at most the doubled bond");
    assert_eq!(counted(&checker), 1);
}

#[tokio::test]
async fn a_challenge_that_reverts_as_a_new_rule_set_landed_first_is_judged_again_not_paged_refused() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-guard-reverted-rules");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    // Rule set 2 applies from the block before the challenge is mined. The challenge names rule set 1.
    *fake.next_rules.lock().unwrap() = Some(2);
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(guards(&fake), [(1, BOND)], "sent naming rule set 1");
    assert_eq!(counted(&checker), 0, "mined and reverted: no challenge was opened");
    assert!(unrefused(&checker, &mut alerts), "no refusal paged or kept, and nothing waited for");
    *fake.rules.lock().unwrap() = (2, 15);
    *fake.latest_rules.lock().unwrap() = None;
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(checker.suspects[0].rules_version, 2, "judged again under rule set 2");
    assert_eq!(guards(&fake), [(1, BOND), (2, BOND)], "challenged again naming rule set 2");
    assert_eq!(counted(&checker), 1);
}

#[tokio::test]
async fn a_challenge_that_reverts_as_the_bond_rose_first_approves_the_higher_bond_and_challenges_again_unrefused() {
    let (_guard, mut alerts, _) = capture_alerts_and_resolutions();
    let dir = data_dir("watch-quotes-guard-reverted-bond");
    let fake = Fake::holding(&[5]);
    *fake.allowance.lock().unwrap() = U256::from(BOND);
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    // A lost challenge's settlement doubles the bond in the block before the challenge is mined.
    *fake.next_bond.lock().unwrap() = Some(2 * BOND);
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(guards(&fake), [(1, BOND)], "sent paying at most the bond read");
    assert_eq!(counted(&checker), 0, "mined and reverted: no challenge was opened");
    assert!(unrefused(&checker, &mut alerts), "no refusal paged or kept, and nothing waited for");
    *fake.bond.lock().unwrap() = 2 * BOND;
    *fake.latest_bond.lock().unwrap() = None;
    poll(&mut checker, &fake, &[]).await;
    let sent: Vec<(Address, u64)> = fake.sent.lock().unwrap().iter().map(|(to, nonce, _)| (*to, *nonce)).collect();
    assert_eq!(sent, [(VOTE, 0), (USDC, 1), (VOTE, 2)], "the doubled bond approved, then the challenge again");
    assert_eq!(guards(&fake), [(1, BOND), (1, 2 * BOND)], "paying at most the doubled bond");
    assert_eq!(counted(&checker), 1);
}
