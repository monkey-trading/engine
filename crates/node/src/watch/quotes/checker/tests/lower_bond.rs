//! These tests cover a price bond below the one that the watcher read. The vote rejects a challenge only when the bond
//! is above the challenge's `maxBond`. A lower bond therefore lets the challenge go out unchanged, and lets a stored
//! challenge go out again.

use super::*;
use crate::watch::nonces::RESEND_MS;
use crate::watch::quotes::nonces::Kind;

/// Returns the rule set and the maximum bond that each challenge sent names, in order.
fn guards(fake: &Fake) -> Vec<(u64, u64)> {
    let sent = fake.sent.lock().unwrap();
    sent.iter()
        .filter_map(|(_, _, input)| challengeCall::abi_decode(input).ok())
        .map(|call| (call.expectedRules.to::<u64>(), call.maxBond.to::<u64>()))
        .collect()
}

#[tokio::test]
async fn a_challenge_goes_out_unchanged_while_the_bond_is_below_the_one_read() {
    let dir = data_dir("watch-quotes-lower-bond");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, true);
    checker.suspects.push(judged(3, true));
    // The bond halved after the poll's agreed block.
    *fake.latest_bond.lock().unwrap() = Some(BOND / 2);
    poll(&mut checker, &fake, &[5]).await;
    assert_eq!(guards(&fake), [(1, BOND)], "sent paying at most the bond read");
    assert_eq!(checker.suspects[0].progress.landed, Some(NOW), "landed");
}

#[tokio::test]
async fn a_kept_challenge_goes_out_again_unchanged_while_the_bond_is_below_the_one_it_names() {
    let dir = data_dir("watch-quotes-kept-lower-bond");
    let fake = Fake::holding(&[5]);
    *fake.drops.lock().unwrap() = true;
    let clock = Arc::new(TestClock::at(TS + 40_000));
    let sources = Sources::open(&SourcesSection::default()).unwrap();
    let mut checker = checker_clocked(&dir, true, sources, clock.clone());
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    let kept = checker.nonces.kept()[0].sent.clone();
    // The broadcast went nowhere. The bond halves before the stored challenge is due to go out again.
    *fake.drops.lock().unwrap() = false;
    *fake.latest_bond.lock().unwrap() = Some(BOND / 2);
    clock.advance(std::time::Duration::from_millis(RESEND_MS as u64));
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(checker.nonces.kept()[0].kind, Kind::Challenge, "no transfer in its place");
    assert_eq!(checker.nonces.kept()[0].sent, kept, "sent again as it is");
    assert_eq!(guards(&fake), [(1, BOND)], "the kept challenge went out again, paying at most the bond it names");
}
