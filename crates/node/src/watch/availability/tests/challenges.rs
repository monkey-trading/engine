//! The watcher's own challenges against the fake contract.

use super::*;

/// A watch that challenges, with the challenger's key in a scratch file.
pub(super) fn challenger_watch(name: &str) -> Watch {
    let key = scratch_dir(&format!("{name}-key"));
    std::fs::create_dir_all(&key).unwrap();
    std::fs::write(key.join("key"), format!("0x{}", hex::encode(CHALLENGER_KEY))).unwrap();
    Watch::open(&section(Some(key.join("key"))), &scratch_dir(&format!("{name}-kept")), 31_337, Ranges::default())
        .unwrap()
}

/// The subject of range `index` of `own`'s checkpoint at 2499, as `own`'s challenges name its posting.
fn at_2499(own: &OwnLog, index: u32) -> B256 {
    let challenge = own.challenge(index);
    subject_of(2499, (challenge.epoch, challenge.postedAt), B256::from(challenge.points.0), index)
}

/// The subject of range `index` of `own`'s checkpoint at 2499, as `postings` posts it, under epoch 1 at 1,000.
pub(super) fn posted_2499(own: &OwnLog, index: u32) -> B256 {
    subject_of(2499, (1, 1_000), B256::from(own.challenge(0).points.0), index)
}

/// Postings of `list`'s seqs at its times, each missing from the copy, the fake's records posted then.
pub(super) fn postings(fake: &Fake, list: &[(u64, u64)]) -> Vec<Posting> {
    let mut records = fake.records.lock().unwrap();
    let mut postings = Vec::new();
    for &(seq, posted_at) in list {
        let record = records.get_mut(&seq).expect("a held checkpoint");
        record.postedAt = posted_at;
        postings.push(Posting { seq, root: B256::from(record.root.0), missing: true });
    }
    postings
}

/// The challenges the fake was sent, as checkpoint and index.
pub(super) fn challenges_sent(fake: &Fake) -> Vec<(u64, u32)> {
    let sent = fake.sent.lock().unwrap();
    sent.iter().filter_map(|(_, input)| challengeCall::abi_decode(input).ok()).map(|c| (c.seq, c.index)).collect()
}

/// A posting the copy lacks is challenged once the grace has passed since the poll that found the copy short, at the
/// first range the copy lacks after the parent the vault records: the copy ends at 2350, past the point at 2199, with
/// no point at its last command, so it names the range after, here past the last, which the contract takes as the
/// last. It is paged once a voted read shows it, though an answer moved its index, and sent once.
#[tokio::test]
async fn a_posting_the_copy_lacks_is_challenged_once_the_grace_has_passed_since_it_fell_short() {
    let (_guard, mut alerts) = capture_alerts();
    let own = OwnLog::write("watch-challenge-grace");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-challenge-grace");
    let postings = postings(&fake, &[(1199, 0), (2499, 1_000)]);
    let lacking = copy(&own, Some(2350));
    watch.step(&fake, (AT, 1_299), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_598), &postings, Some(&lacking)).await;
    assert!(fake.sent.lock().unwrap().is_empty(), "inside the grace from the poll that found the copy short");
    watch.step(&fake, (AT, 1_600), &postings, Some(&lacking)).await;
    let sent = fake.sent.lock().unwrap().clone();
    let approval = approveCall::abi_decode(&sent[0].1).unwrap();
    assert_eq!((sent[0].0, approval.spender, approval.amount), (USDC, CONTRACT, U256::from(BOND)));
    assert_eq!(challenges_sent(&fake), [(2499, 2)]);
    assert!(alerts.try_recv().is_err(), "nothing paged before a voted read shows the challenge open");
    // The node's bound moves the index, past the last range, to the last: the challenge is still the watcher's.
    fake.challenges.lock().unwrap()[0].index = 1;
    watch.step(&fake, (AT, 1_601), &postings, Some(&lacking)).await;
    let paged = alerts.try_recv().expect("an alert raised during the step");
    assert_eq!((paged["alert"].as_str(), paged["seq"].as_str()), ("watch_range_challenged", "2499"));
    watch.step(&fake, (AT, 1_602), &postings, Some(&lacking)).await;
    assert_eq!(fake.sent.lock().unwrap().len(), 2, "one approval and one challenge, sent once");
}

/// An open challenge of a struck posting at the same seq and points names another posting: the watcher's read of the
/// posting made again finds nothing open, and it challenges the new posting.
#[tokio::test]
async fn an_open_challenge_of_a_struck_posting_does_not_stand_in_the_way_of_the_one_posted_again() {
    let own = OwnLog::write("watch-challenge-stale-struck");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-challenge-stale-struck");
    let postings = postings(&fake, &[(2499, 1_000)]);
    // The struck posting's challenge of the range the watcher will name, open under epoch 0 at 900.
    let mut stale = own.challenge(2);
    (stale.challenger, stale.epoch, stale.postedAt) = (Address::repeat_byte(7), 0, 900);
    fake.challenges.lock().unwrap().push(stale);
    let lacking = copy(&own, Some(2350));
    watch.step(&fake, (AT, 1_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_300), &postings, Some(&lacking)).await;
    assert!(!watch.is_challenged(&posted_2499(&own, 2)), "the stale challenge names another posting");
    assert_eq!(challenges_sent(&fake), [(2499, 2)], "the posting made again is challenged");
}

/// A copy that holds the checkpoint's commands, and a posting past its window, draw no challenge.
#[tokio::test]
async fn a_copy_that_holds_the_checkpoint_or_a_posting_past_its_window_draws_no_challenge() {
    let own = OwnLog::write("watch-challenge-none");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-challenge-none");
    let postings = postings(&fake, &[(2499, 1_000)]);
    watch.step(&fake, (AT, 1_000), &postings, Some(&copy(&own, Some(2509)))).await;
    watch.step(&fake, (AT, 2_000), &postings, Some(&copy(&own, Some(2509)))).await;
    watch.step(&fake, (AT, 1_000 + WINDOW), &postings, Some(&copy(&own, Some(2350)))).await;
    assert!(fake.sent.lock().unwrap().is_empty());
}

/// A copy that falls short long after a posting waits out the grace from then, so a restart or a stalled stream the
/// copy catches up from draws no challenge.
#[tokio::test]
async fn a_copy_that_falls_short_waits_out_the_grace_from_then() {
    let own = OwnLog::write("watch-challenge-late");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-challenge-late");
    let postings = postings(&fake, &[(2499, 0)]);
    let lacking = copy(&own, Some(2350));
    watch.step(&fake, (AT, 3_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 3_299), &postings, Some(&lacking)).await;
    assert!(fake.sent.lock().unwrap().is_empty());
    watch.step(&fake, (AT, 3_300), &postings, Some(&lacking)).await;
    assert_eq!(challenges_sent(&fake), [(2499, 2)]);
}

/// A copy found short late in a posting's window is challenged before the window closes, not the whole grace later. The
/// grace ends `CHALLENGE_MARGIN` before the window closes, here 3,420 seconds after a posting at 0.
#[tokio::test]
async fn a_copy_found_short_late_in_the_window_is_challenged_before_it_closes() {
    let own = OwnLog::write("watch-challenge-capped");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-challenge-capped");
    let postings = postings(&fake, &[(2499, 0)]);
    let lacking = copy(&own, Some(2350));
    watch.step(&fake, (AT, 3_300), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 3_419), &postings, Some(&lacking)).await;
    assert!(fake.sent.lock().unwrap().is_empty(), "before the grace's capped end");
    watch.step(&fake, (AT, 3_420), &postings, Some(&lacking)).await;
    assert_eq!(challenges_sent(&fake), [(2499, 2)]);
}

/// A watcher that polls every two minutes keeps two polls in hand beyond `CHALLENGE_MARGIN`, so its grace ends 3,180
/// seconds after a posting at 0. A copy found short at 3,179 seconds is not yet challenged, and one is at 3,180. One
/// kept poll would end the grace at 3,300, and the poll after would act on a chain time two minutes old, so its
/// challenge could land after the window closes.
#[tokio::test]
async fn a_watcher_with_long_polls_keeps_two_polls_in_hand_before_the_window_closes() {
    let own = OwnLog::write("watch-challenge-paced");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-challenge-paced").paced(Duration::from_secs(120));
    let postings = postings(&fake, &[(2499, 0)]);
    let lacking = copy(&own, Some(2350));
    watch.step(&fake, (AT, 3_179), &postings, Some(&lacking)).await;
    assert!(fake.sent.lock().unwrap().is_empty(), "before the grace's end, two polls before the margin");
    watch.step(&fake, (AT, 3_180), &postings, Some(&lacking)).await;
    assert_eq!(challenges_sent(&fake), [(2499, 2)]);
}

/// One challenge at a time: with two postings due, the second waits for the first. Once the first is answered, nothing
/// more is challenged until the copy moves.
#[tokio::test]
async fn one_challenge_at_a_time_and_none_after_an_answer_until_the_copy_moves() {
    let own = OwnLog::write("watch-challenge-one");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-challenge-one");
    let postings = postings(&fake, &[(1199, 1_000), (2499, 1_000)]);
    // The copy ends on the point at 999, so the range it lacks is known: range 1 of the checkpoint at 1199.
    let lacking = copy(&own, Some(999));
    watch.step(&fake, (AT, 1_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_300), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_301), &postings, Some(&lacking)).await;
    assert_eq!(challenges_sent(&fake), [(1199, 1)], "the second posting waits for the first challenge");
    fake.challenges.lock().unwrap()[0].status = PUBLISHED;
    watch.step(&fake, (AT, 1_302), &postings, Some(&lacking)).await;
    assert_eq!(watch.answered_at, Some(Some(999)), "answered with the copy at 999");
    assert_eq!(challenges_sent(&fake).len(), 1, "nothing more while the copy has not moved");
    watch.step(&fake, (AT, 1_303), &postings, Some(&copy(&own, Some(1050)))).await;
    assert_eq!(watch.answered_at, None, "the copy moved");
    assert_eq!(challenges_sent(&fake), [(1199, 1), (2499, 0)], "the next posting is challenged once it has");
}

/// A refusal no open or published challenge explains pages and leaves the range unchallenged, while one an open
/// challenge explains is taken as challenged.
#[tokio::test]
async fn a_refusal_no_open_or_published_range_explains_pages() {
    let (_guard, mut alerts) = capture_alerts();
    let own = OwnLog::write("watch-challenge-refused");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-challenge-refused");
    *fake.refuses.lock().unwrap() = true;
    let postings = postings(&fake, &[(2499, 1_000)]);
    let lacking = copy(&own, Some(2350));
    watch.step(&fake, (AT, 1_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_300), &postings, Some(&lacking)).await;
    let paged = alerts.try_recv().expect("an alert raised during the step");
    assert_eq!((paged["alert"].as_str(), paged["balance"].as_str()), ("watch_challenge_refused", "7"));
    assert!(challenges_sent(&fake).is_empty());
    assert!(!watch.is_challenged(&posted_2499(&own, 2)), "a refused range stays unchallenged");
    let mut theirs = own.challenge(2);
    theirs.postedAt = 1_000;
    fake.challenges.lock().unwrap().push(theirs);
    watch.step(&fake, (AT, 1_301), &postings, Some(&lacking)).await;
    assert!(watch.is_challenged(&posted_2499(&own, 2)), "another's open challenge of the range is taken as challenged");
    assert!(alerts.try_recv().is_err());
}

/// A lost challenge doubles the bond after the agreed block at which the watcher reads the bond. The chain then rejects
/// the watcher's challenge, whose `maxBond` is the bond that the watcher read, and the rejection pages. At the next
/// poll, the agreed block shows the doubled bond. While the challenger cannot pay the doubled bond, the rejection at
/// that bond pages once more. Once the challenger can pay, the watcher sets `maxBond` to the doubled bond.
#[tokio::test]
async fn a_bond_raised_after_the_watcher_read_it_is_read_again_and_a_rejection_at_it_pages() {
    let (_guard, mut alerts) = capture_alerts();
    let own = OwnLog::write("watch-challenge-raised");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-challenge-raised");
    let postings = postings(&fake, &[(2499, 1_000)]);
    let lacking = copy(&own, Some(2350));
    let doubled = U256::from(2 * BOND);
    *fake.head_bond.lock().unwrap() = Some(doubled);
    watch.step(&fake, (AT, 1_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_300), &postings, Some(&lacking)).await;
    assert!(challenges_sent(&fake).is_empty(), "no challenge at a bond the chain no longer asks");
    assert!(watch.own.is_none() && !watch.is_challenged(&posted_2499(&own, 2)));
    let paged = alerts.try_recv().expect("an alert raised during the step");
    assert_eq!((paged["alert"].as_str(), paged["bond"].as_str()), ("watch_challenge_refused", "5000000000"));
    // The agreed block shows the doubled bond, and the challenger cannot pay it.
    *fake.bond.lock().unwrap() = Some(doubled);
    *fake.refuses.lock().unwrap() = true;
    watch.step(&fake, (AT, 1_301), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_302), &postings, Some(&lacking)).await;
    let paged = alerts.try_recv().expect("an alert raised during the step");
    assert_eq!((paged["alert"].as_str(), paged["bond"].as_str()), ("watch_challenge_refused", "10000000000"));
    assert!(alerts.try_recv().is_err(), "a rejection at a bond paged already pages nothing more");
    *fake.refuses.lock().unwrap() = false;
    watch.step(&fake, (AT, 1_303), &postings, Some(&lacking)).await;
    let sent = fake.sent.lock().unwrap().clone();
    let approvals: Vec<U256> =
        sent.iter().filter_map(|(_, input)| approveCall::abi_decode(input).ok()).map(|a| a.amount).collect();
    assert_eq!(approvals, [U256::from(BOND), doubled], "the doubled bond is approved once it is read");
    let named: Vec<U256> =
        sent.iter().filter_map(|(_, input)| challengeCall::abi_decode(input).ok()).map(|c| c.maxBond).collect();
    assert_eq!(named, [doubled], "the challenge sets its maximum to the bond read at its own poll");
    assert_eq!(challenges_sent(&fake), [(2499, 2)]);
}

/// A challenge whose receipt one provider reported but no voted read shows open has not taken effect: after the polls
/// it is given, the watcher counts it as not sent and challenges again, never paging it as opened.
#[tokio::test]
async fn a_challenge_no_voted_read_shows_open_did_not_take_effect() {
    let (_guard, mut alerts) = capture_alerts();
    let own = OwnLog::write("watch-challenge-ignored");
    let fake = Fake::holding(&own);
    *fake.ignores.lock().unwrap() = true;
    let mut watch = challenger_watch("watch-challenge-ignored");
    let postings = postings(&fake, &[(2499, 1_000)]);
    let lacking = copy(&own, Some(2350));
    watch.step(&fake, (AT, 1_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_300), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_301), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_302), &postings, Some(&lacking)).await;
    assert!(watch.own.is_some() && challenges_sent(&fake).len() == 1, "waited on for the polls it is given");
    watch.step(&fake, (AT, 1_303), &postings, Some(&lacking)).await;
    assert!(!watch.is_challenged(&posted_2499(&own, 2)), "never counted as challenged");
    assert!(alerts.try_recv().is_err(), "never paged as challenged");
    assert_eq!(challenges_sent(&fake).len(), 2, "challenged again");
}

#[tokio::test]
async fn a_watcher_with_no_challenger_reads_but_sends_nothing() {
    let own = OwnLog::write("watch-availability-read-only");
    let fake = Fake::holding(&own);
    let mut watch =
        Watch::open(&section(None), &scratch_dir("watch-read-only-kept"), 31_337, Ranges::default()).unwrap();
    let postings = postings(&fake, &[(1199, 0), (2499, 1_000)]);
    watch.step(&fake, (AT, 1_600), &postings, Some(&copy(&own, Some(2350)))).await;
    assert!(fake.sent.lock().unwrap().is_empty());
}

/// A restart finds the watcher's own open challenge among those it reads, and challenges nothing more while it is open.
#[tokio::test]
async fn a_restart_finds_the_watchers_own_open_challenge() {
    let own = OwnLog::write("watch-challenge-restart-open");
    let fake = Fake::holding(&own);
    let mut theirs = own.challenge(2);
    (theirs.challenger, theirs.postedAt) = (challenger(), 1_000);
    fake.challenges.lock().unwrap().push(theirs);
    let mut watch = challenger_watch("watch-challenge-restart-open");
    let postings = postings(&fake, &[(1199, 1_000), (2499, 1_000)]);
    let lacking = copy(&own, Some(1100));
    watch.step(&fake, (AT, 1_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_300), &postings, Some(&lacking)).await;
    assert_eq!(watch.own.as_ref().and_then(|own| own.id), Some(1), "its own again");
    assert!(challenges_sent(&fake).is_empty(), "nothing more while it is open");
}

/// A restart keeps the stop an answer to the watcher's latest challenge set while the copy still lacks the range it
/// answered, though that posting's window has passed: nothing is challenged until the copy moves.
#[tokio::test]
async fn a_restart_keeps_the_stop_an_answer_set_until_the_copy_moves() {
    let own = OwnLog::write("watch-challenge-restart-answered");
    let fake = Fake::holding(&own);
    fake.challenges.lock().unwrap().push(answered_at_1199(1));
    fake.calls.lock().unwrap().push(Vec::new());
    let mut watch = challenger_watch("watch-challenge-restart-answered");
    let postings = postings(&fake, &[(1199, 4_000), (2499, 4_000)]);
    let lacking = copy(&own, Some(1100));
    watch.step(&fake, (AT, 5_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 5_300), &postings, Some(&lacking)).await;
    assert_eq!(watch.answered_at, Some(Some(1100)), "the copy still lacks the answered range");
    assert!(challenges_sent(&fake).is_empty(), "nothing while the copy has not moved");
    watch.step(&fake, (AT, 5_301), &postings, Some(&copy(&own, Some(1150)))).await;
    assert_eq!(challenges_sent(&fake), [(2499, 0)], "challenged once the copy moved");
}

/// A restart sets no stop once the copy has moved past the range the watcher's latest challenge answered.
#[tokio::test]
async fn a_restart_sets_no_stop_once_the_copy_is_past_the_answered_range() {
    let own = OwnLog::write("watch-challenge-restart-past");
    let fake = Fake::holding(&own);
    fake.challenges.lock().unwrap().push(answered_at_1199(1));
    fake.calls.lock().unwrap().push(Vec::new());
    let mut watch = challenger_watch("watch-challenge-restart-past");
    let postings = postings(&fake, &[(1199, 4_000), (2499, 4_000)]);
    let past = copy(&own, Some(1300));
    watch.step(&fake, (AT, 5_000), &postings, Some(&past)).await;
    watch.step(&fake, (AT, 5_300), &postings, Some(&past)).await;
    assert_eq!(watch.answered_at, None);
    assert_eq!(challenges_sent(&fake).len(), 1);
}

/// A restart after an uncertain challenge's answer, counted again from the copy, challenges the range before it.
#[tokio::test]
async fn a_restart_after_an_uncertain_answer_challenges_the_range_before_it() {
    let own = OwnLog::write("watch-challenge-restart-lower");
    let fake = Fake::holding(&own);
    fake.challenges.lock().unwrap().push(answered_at_1199(1));
    fake.calls.lock().unwrap().push(Vec::new());
    let mut watch = challenger_watch("watch-challenge-restart-lower");
    let postings = postings(&fake, &[(1199, 4_000)]);
    let lacking = copy(&own, Some(500));
    watch.step(&fake, (AT, 5_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 5_300), &postings, Some(&lacking)).await;
    assert_eq!(challenges_sent(&fake), [(1199, 0)], "the range before the answered one, which holds 501 on");
}

/// Nothing is challenged until every challenge on chain has been read, so a restart past several pages of them finds
/// its own open challenge before it could open another.
#[tokio::test]
async fn nothing_is_challenged_before_every_challenge_has_been_read() {
    let own = OwnLog::write("watch-challenge-caught-up");
    let fake = Fake::holding(&own);
    for _ in 0..139 {
        fake.challenges.lock().unwrap().push(Challenge { status: OPEN, ..challenge_of(77) });
    }
    let mut ours = own.challenge(2);
    (ours.challenger, ours.postedAt) = (challenger(), 1_000);
    fake.challenges.lock().unwrap().push(ours);
    let mut watch = challenger_watch("watch-challenge-caught-up");
    let postings = postings(&fake, &[(2499, 1_000)]);
    let lacking = copy(&own, Some(2350));
    watch.step(&fake, (AT, 1_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_300), &postings, Some(&lacking)).await;
    assert!(!watch.caught_up && challenges_sent(&fake).is_empty(), "two of three pages read: nothing sent");
    watch.step(&fake, (AT, 1_301), &postings, Some(&lacking)).await;
    assert_eq!(watch.own.as_ref().and_then(|own| own.id), Some(140), "its own, on the last page");
    assert!(challenges_sent(&fake).is_empty());
}

/// A reorganisation that undoes challenges and opens another at the same id is read again: the cursor goes back to the
/// count.
#[tokio::test]
async fn a_challenge_opened_at_an_id_a_reorganisation_undid_is_read() {
    let own = OwnLog::write("watch-challenge-rewind");
    let fake = Fake::holding(&own);
    fake.challenges.lock().unwrap().extend([own.challenge(0), own.challenge(1)]);
    let mut watch = challenger_watch("watch-challenge-rewind");
    watch.step(&fake, (AT, 1_000), &[], None).await;
    assert_eq!(watch.next, 3);
    *fake.challenges.lock().unwrap() = vec![own.challenge(2)];
    watch.step(&fake, (AT, 1_001), &[], None).await;
    assert!(watch.is_challenged(&at_2499(&own, 2)), "the challenge now at id 1 is read");
    assert!(!watch.is_challenged(&at_2499(&own, 0)) && !watch.is_challenged(&at_2499(&own, 1)), "the undone ones go");
    assert_eq!(watch.next, 2);
}

/// A posting the vault no longer holds is passed over, and a later posting due a challenge is still challenged.
#[tokio::test]
async fn a_posting_the_vault_no_longer_holds_is_passed_over() {
    let own = OwnLog::write("watch-challenge-struck");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-challenge-struck");
    let postings = postings(&fake, &[(1199, 1_000), (2499, 1_000)]);
    fake.records.lock().unwrap().remove(&1199);
    let lacking = copy(&own, Some(1100));
    watch.step(&fake, (AT, 1_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_300), &postings, Some(&lacking)).await;
    assert_eq!(challenges_sent(&fake).iter().map(|(seq, _)| *seq).collect::<Vec<_>>(), [2499]);
}

/// A posting whose commands the copy is still receiving, which the watcher's check does not hold as missing, is not
/// challenged, while a later one the check holds as missing is.
#[tokio::test]
async fn a_posting_the_copy_is_still_receiving_is_not_challenged() {
    let own = OwnLog::write("watch-challenge-receiving");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-challenge-receiving");
    let mut postings = postings(&fake, &[(1199, 1_000), (2499, 1_000)]);
    postings[0].missing = false;
    let lacking = copy(&own, Some(1100));
    watch.step(&fake, (AT, 1_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_300), &postings, Some(&lacking)).await;
    assert_eq!(challenges_sent(&fake).iter().map(|(seq, _)| *seq).collect::<Vec<_>>(), [2499]);
}

/// An uncertain challenge, of the range after the one the copy is in, is followed once answered by a challenge of the
/// range before it, the one the copy lacks the end of; one the contract moved to that range instead stops, and so does
/// one whose range starts right after the copy's head, as when a checkpoint entry the copy lacks put a point there.
#[tokio::test]
async fn an_answered_uncertain_challenge_is_followed_by_the_range_before_it() {
    let cases = [
        ((1, 1000), vec![(1199, 1), (1199, 0)], false),
        ((0, 0), vec![(1199, 1)], true),
        ((1, 501), vec![(1199, 1)], true),
    ];
    for ((index, first), expected, stops) in cases {
        let own = OwnLog::write("watch-challenge-lower");
        let fake = Fake::holding(&own);
        let mut watch = challenger_watch("watch-challenge-lower");
        let postings = postings(&fake, &[(1199, 1_000)]);
        let lacking = copy(&own, Some(500));
        watch.step(&fake, (AT, 1_000), &postings, Some(&lacking)).await;
        watch.step(&fake, (AT, 1_300), &postings, Some(&lacking)).await;
        watch.step(&fake, (AT, 1_301), &postings, Some(&lacking)).await;
        {
            let mut challenges = fake.challenges.lock().unwrap();
            let challenge = &mut challenges[0];
            (challenge.status, challenge.bounded, challenge.endSeq) = (PUBLISHED, true, 1199);
            (challenge.index, challenge.firstSeq) = (index, first);
        }
        watch.step(&fake, (AT, 1_302), &postings, Some(&lacking)).await;
        assert_eq!(challenges_sent(&fake), expected, "answered at {index}, from {first}");
        assert_eq!(watch.answered_at.is_some(), stops);
    }
}

/// The watcher strikes its own challenge once its deadline passes unanswered, which ends it and returns its bond.
#[tokio::test]
async fn the_watcher_strikes_its_own_challenge_unanswered_at_its_deadline() {
    let own = OwnLog::write("watch-challenge-strike");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-challenge-strike");
    let postings = postings(&fake, &[(2499, 1_000)]);
    let lacking = copy(&own, Some(2350));
    watch.step(&fake, (AT, 1_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_300), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_301), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_007_199), &postings, Some(&lacking)).await;
    let struck = |fake: &Fake| fake.sent.lock().unwrap().iter().any(|(_, input)| strikeCall::abi_decode(input).is_ok());
    assert!(!struck(&fake), "not before the deadline");
    watch.step(&fake, (AT, 1_007_200), &postings, Some(&lacking)).await;
    assert!(struck(&fake));
    watch.step(&fake, (AT, 1_007_201), &postings, Some(&lacking)).await;
    assert!(watch.own.is_none(), "struck, the challenge is over");
}

/// The watcher closes its own challenge once the vault no longer holds its checkpoint as challenged, as when the
/// checkpoint is posted again at its seq under the next signer epoch, at the same time and over the same points. The
/// posting under the new epoch, which its copy lacks too, it then challenges in its own right.
#[tokio::test]
async fn the_watcher_closes_its_own_challenge_of_a_checkpoint_posted_again_under_another_epoch() {
    let own = OwnLog::write("watch-challenge-reposted");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-challenge-reposted");
    let postings = postings(&fake, &[(2499, 1_000)]);
    let lacking = copy(&own, Some(2350));
    for time in [1_000, 1_300, 1_301, 1_302] {
        watch.step(&fake, (AT, time), &postings, Some(&lacking)).await;
    }
    let closed = |fake: &Fake| {
        let sent = fake.sent.lock().unwrap();
        sent.iter()
            .filter_map(|(_, input)| closeCall::abi_decode(input).ok())
            .map(|c| c.id.to::<u64>())
            .collect::<Vec<_>>()
    };
    assert!(closed(&fake).is_empty(), "not while the vault holds the checkpoint as challenged");
    fake.records.lock().unwrap().get_mut(&2499).unwrap().epoch = 2;
    watch.step(&fake, (AT, 1_303), &postings, Some(&lacking)).await;
    assert_eq!(closed(&fake), [1]);
    watch.step(&fake, (AT, 1_304), &postings, Some(&lacking)).await;
    assert_ne!(watch.own.as_ref().and_then(|own| own.id), Some(1), "closed, the challenge is over");
    assert_eq!(challenges_sent(&fake), [(2499, 2), (2499, 2)], "the posting under the new epoch is challenged");
}

/// A challenge sent is followed whatever its receipt says: reported reverted, it is still paged once a voted read shows
/// it open.
#[tokio::test]
async fn a_challenge_reported_reverted_is_followed_by_voted_reads() {
    let (_guard, mut alerts) = capture_alerts();
    let own = OwnLog::write("watch-challenge-reverted");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-challenge-reverted");
    *fake.allowance.lock().unwrap() = U256::from(BOND);
    *fake.reverts.lock().unwrap() = true;
    let postings = postings(&fake, &[(2499, 1_000)]);
    let lacking = copy(&own, Some(2350));
    watch.step(&fake, (AT, 1_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_300), &postings, Some(&lacking)).await;
    assert!(watch.own.is_some(), "followed from the send");
    watch.step(&fake, (AT, 1_301), &postings, Some(&lacking)).await;
    assert_eq!(alerts.try_recv().expect("an alert raised during the step")["alert"], "watch_range_challenged");
}

/// An index counted one past where the copy ends is not challenged while the range before it is open, as a challenge of
/// it past the last range would land there and be lost at once.
#[tokio::test]
async fn an_uncertain_index_waits_while_the_range_before_it_is_open() {
    let own = OwnLog::write("watch-challenge-uncertain");
    let fake = Fake::holding(&own);
    let mut theirs = own.challenge(1);
    theirs.postedAt = 1_000;
    fake.challenges.lock().unwrap().push(theirs);
    let mut watch = challenger_watch("watch-challenge-uncertain");
    let postings = postings(&fake, &[(2499, 1_000)]);
    let lacking = copy(&own, Some(2350));
    watch.step(&fake, (AT, 1_000), &postings, Some(&lacking)).await;
    watch.step(&fake, (AT, 1_300), &postings, Some(&lacking)).await;
    assert!(challenges_sent(&fake).is_empty(), "range 2, past the last, would land on the open range 1");
}

/// The watcher's challenge of range `index` of the checkpoint at 1199, published: the range from 1000 to 1199.
pub(super) fn answered_at_1199(index: u32) -> Challenge {
    let mut answered = challenge_of(1199);
    (answered.challenger, answered.status, answered.points) = (challenger(), PUBLISHED, FixedBytes::from([1; 32]));
    (answered.index, answered.bounded, answered.firstSeq, answered.endSeq) = (index, true, 1000, 1199);
    answered.dueAt = 1_007_200;
    // The posting the tests' `postings` name for it.
    answered.postedAt = 4_000;
    answered
}

/// The challenger times a challenge by the chain time now: the poll's chain time plus the time since its read. A poll
/// that acts 400 seconds after reading chain time 3,000 acts at 3,400. With a 60-second poll the grace ends at 3,300,
/// so the challenge goes out then, though the chain time the poll read is earlier. A poll that acts after the window
/// has closed sends nothing.
#[tokio::test]
async fn a_poll_that_acts_late_is_timed_by_the_chain_time_it_acts_at() {
    let own = OwnLog::write("watch-challenge-late-poll");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-challenge-late-poll").paced(Duration::from_secs(60));
    let postings = postings(&fake, &[(2499, 0)]);
    let lacking = copy(&own, Some(2350));
    watch.note_read(Instant::now() - Duration::from_secs(700));
    watch.step(&fake, (AT, 2_999), &postings, Some(&lacking)).await;
    assert!(fake.sent.lock().unwrap().is_empty(), "acting at 3,699, after the window closed");
    let mut watch = challenger_watch("watch-challenge-late-poll-b").paced(Duration::from_secs(60));
    watch.note_read(Instant::now() - Duration::from_secs(400));
    watch.step(&fake, (AT, 3_000), &postings, Some(&lacking)).await;
    assert_eq!(challenges_sent(&fake), [(2499, 2)]);
}

/// A poll cycle longer than the poll interval is kept in hand in place of the second poll interval. The cycle is the
/// time between two polls' chain reads, here 300 seconds. With a 60-second poll, the grace then ends 540 seconds
/// before the window closes, at 3,060, where two poll intervals would end it at 3,300.
#[tokio::test]
async fn a_measured_poll_cycle_longer_than_the_interval_is_kept_in_hand() {
    let own = OwnLog::write("watch-challenge-cycle");
    let fake = Fake::holding(&own);
    let mut watch = challenger_watch("watch-challenge-cycle").paced(Duration::from_secs(60));
    let postings = postings(&fake, &[(2499, 0)]);
    let lacking = copy(&own, Some(2350));
    let first = Instant::now();
    watch.note_read(first);
    // The second read is in the future, so no time has passed since it.
    watch.note_read(first + Duration::from_secs(300));
    watch.step(&fake, (AT, 3_059), &postings, Some(&lacking)).await;
    assert!(fake.sent.lock().unwrap().is_empty(), "before the grace's end, a cycle before the margin");
    watch.step(&fake, (AT, 3_060), &postings, Some(&lacking)).await;
    assert_eq!(challenges_sent(&fake), [(2499, 2)]);
}
