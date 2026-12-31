//! These tests cover the log lines that an operator reads to pick a quote to challenge by hand. Each line carries a
//! `rules` field. The field is the version of the rule set that judged the quote, which a challenge of the quote must
//! name. A quote that another rule set judges false again logs its false line again, under the new version. The lines
//! for a challenge that is not sent, or that reverts, say what the next poll does.

use super::*;
use crate::log::LogEntry;
use crate::test_support::capture_field;

/// The receiver of the lines logged with a `rules` field.
type Lines = tokio::sync::mpsc::UnboundedReceiver<crate::test_support::Alert>;

/// A case of a challenge that is not sent or that reverts. It holds the case's name, what changes on the chain, the
/// outcome that its line names, and how the line ends.
type Case = (&'static str, fn(&Fake), &'static str, &'static str);

/// Returns the suspect of the quote at `seq`, paged under rule set 1, whose false-quote line named rule set 1.
fn logged_under_one(seq: u64) -> Suspect {
    let suspect = judged(seq, true);
    Suspect { progress: Progress { logged_rules: Some(1), ..suspect.progress.clone() }, ..suspect }
}

/// Writes the checked copy in `dir` with `entries` after a listing of BTC as `class`, and marks it checked.
fn rewrite_copy(dir: &Path, class: AssetClass, entries: impl IntoIterator<Item = LogEntry>) {
    let entries: Vec<_> = std::iter::once(listing(1, BTC, class)).chain(entries).collect();
    write_segment(&dir.join("copy"), 1, &entries);
    mark_checked(&dir.join("copy"));
}

/// Returns the messages of the lines logged so far whose message starts with `start`, each with its `rules` field.
fn logged(lines: &mut Lines, start: &str) -> Vec<(String, String)> {
    std::iter::from_fn(|| lines.try_recv().ok())
        .filter(|line| line["message"].starts_with(start))
        .map(|line| (line["message"].clone(), line["rules"].clone()))
        .collect()
}

/// Returns the `rules` field of each line logged so far whose message starts with `start`.
fn versions(lines: &mut Lines, start: &str) -> Vec<String> {
    logged(lines, start).into_iter().map(|(_, rules)| rules).collect()
}

#[tokio::test]
async fn the_false_line_and_the_covering_line_name_the_rule_set_that_judged_the_quote() {
    let (_guard, mut lines) = capture_field("rules");
    let dir = data_dir("watch-quotes-rule-lines");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, false);
    checker.suspects.push(judged(3, false));
    poll(&mut checker, &fake, &[5]).await;
    let seen: Vec<_> = std::iter::from_fn(|| lines.try_recv().ok()).collect();
    let rules_of =
        |start: &str| seen.iter().find(|line| line["message"].starts_with(start)).map(|line| line["rules"].clone());
    let covering = rules_of("the checkpoint that covers a quote outside the watcher's record");
    assert_eq!(covering.as_deref(), Some("1"), "the covering line names rule set 1");
    assert_eq!(rules_of("the logged quote is false").as_deref(), Some("1"), "the false line names rule set 1");
}

#[tokio::test]
async fn a_quote_that_a_new_rule_set_with_the_same_terms_keeps_false_logs_its_false_line_again() {
    let (_guard, mut lines) = capture_field("rules");
    let dir = data_dir("watch-quotes-rule-lines-renumbered");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, false);
    checker.suspects.push(logged_under_one(3));
    poll(&mut checker, &fake, &[5]).await;
    assert!(versions(&mut lines, "the logged quote is false").is_empty(), "paged already under rule set 1");
    // Rule set 2 has rule set 1's window and tolerance, so the quote stays false and paged.
    *fake.rules.lock().unwrap() = (2, 15);
    poll(&mut checker, &fake, &[]).await;
    assert!(checker.suspects[0].progress.paged);
    assert_eq!(versions(&mut lines, "the logged quote is false"), ["2"], "logged again under rule set 2");
    poll(&mut checker, &fake, &[]).await;
    assert!(versions(&mut lines, "the logged quote is false").is_empty(), "logged once for each new rule set");
}

#[tokio::test]
async fn a_quote_that_a_new_rule_set_judges_again_logs_its_false_line_again_once_found_false() {
    let (_guard, mut lines) = capture_field("rules");
    let dir = data_dir("watch-quotes-rule-lines-moved");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, false);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    // Rule set 3 widens the window. The page is withdrawn until the published history finds the quote false again.
    (*fake.rules.lock().unwrap(), *fake.window.lock().unwrap()) = ((3, 15), 400);
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(versions(&mut lines, "rule set 3 moves the window or the tolerance"), ["3"]);
    assert!(!checker.suspects[0].progress.paged, "its page withdrawn");
    // The published history of the wider window puts the quote outside too.
    let key = crate::watch::quotes::checker::suspects::quoted(&checker.suspects[0]);
    checker.suspects.get_mut(&key).expect("kept").progress.history = Some(("100".into(), "101".into()));
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(versions(&mut lines, "the logged quote is false"), ["3"], "logged again under rule set 3");
}

#[tokio::test]
async fn a_quote_that_a_new_rule_set_puts_inside_settles_naming_that_rule_set() {
    let (_guard, mut lines) = capture_field("rules");
    let dir = data_dir("watch-quotes-rule-lines-inside");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, false);
    checker.suspects.push(judged(3, true));
    poll(&mut checker, &fake, &[5]).await;
    // Rule set 2's tolerance of 600 bps puts the quote within the watcher's record.
    *fake.rules.lock().unwrap() = (2, 600);
    poll(&mut checker, &fake, &[]).await;
    assert!(checker.suspects.is_empty(), "let go");
    assert_eq!(versions(&mut lines, "a suspect quote settles"), ["2"]);
}

#[tokio::test]
async fn the_lines_of_a_challenge_not_sent_or_reverted_say_what_the_next_poll_does() {
    let rules = "the next poll judges the quote again under the current rule set";
    let bond = "the next poll approves the higher bond where the allowance falls short, and challenges again";
    let cases: [Case; 4] = [
        ("estimate-rules", |fake| *fake.latest_rules.lock().unwrap() = Some(2), "is not sent", rules),
        ("estimate-bond", |fake| *fake.latest_bond.lock().unwrap() = Some(2 * BOND), "is not sent", bond),
        ("reverted-rules", |fake| *fake.next_rules.lock().unwrap() = Some(2), "reverted", rules),
        ("reverted-bond", |fake| *fake.next_bond.lock().unwrap() = Some(2 * BOND), "reverted", bond),
    ];
    for (name, moves, outcome, next) in cases {
        let (_guard, mut lines) = capture_field("rules");
        let dir = data_dir(&format!("watch-quotes-rule-lines-{name}"));
        let fake = Fake::holding(&[5]);
        moves(&fake);
        let mut checker = checker(&dir, true);
        checker.suspects.push(judged(3, true));
        poll(&mut checker, &fake, &[5]).await;
        let start = format!("the watcher's challenge of the false quote {outcome}");
        let found = logged(&mut lines, &start);
        assert_eq!(found.len(), 1, "{name}: one line");
        let (message, version) = &found[0];
        assert!(message.ends_with(next), "{name}: {message}");
        assert_eq!(version, "1", "{name}: naming the rule set the challenge named");
    }
}

#[tokio::test]
async fn a_false_line_under_a_new_rule_set_waits_until_the_copy_confirms_the_quote() {
    let (_guard, mut lines) = capture_field("rules");
    let dir = data_dir("watch-quotes-rule-lines-copy-waits");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, false);
    checker.suspects.push(logged_under_one(3));
    poll(&mut checker, &fake, &[5]).await;
    // Rule set 2 keeps the quote false, but the copy cannot say whether it still holds the quote.
    std::fs::remove_file(dir.join("copy").join(crate::standby::backfill::CHECKED)).unwrap();
    *fake.rules.lock().unwrap() = (2, 15);
    poll(&mut checker, &fake, &[]).await;
    assert!(versions(&mut lines, "the logged quote is false").is_empty(), "the line waits for the copy");
    assert!(checker.suspects[0].progress.paged, "the page stands");
    mark_checked(&dir.join("copy"));
    poll(&mut checker, &fake, &[]).await;
    assert_eq!(versions(&mut lines, "the logged quote is false"), ["2"], "logged once the copy confirms the quote");
}

#[tokio::test]
async fn a_quote_that_the_copy_no_longer_holds_logs_no_false_line_under_a_new_rule_set() {
    let (_guard, mut lines) = capture_field("rules");
    let dir = data_dir("watch-quotes-rule-lines-copy-gone");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, false);
    checker.suspects.push(logged_under_one(3));
    poll(&mut checker, &fake, &[5]).await;
    // A replaced copy holds another quote at seq 3.
    let quotes = QUOTES.iter().map(|(seq, mid)| {
        let mid = if *seq == 3 { "99" } else { mid };
        prices(*seq, BTC, &[("coinbase", mid, TS, None)])
    });
    rewrite_copy(&dir, AssetClass::Crypto, quotes);
    *fake.rules.lock().unwrap() = (2, 15);
    poll(&mut checker, &fake, &[]).await;
    assert!(versions(&mut lines, "the logged quote is false").is_empty(), "no false line");
    assert!(checker.suspects.is_empty(), "let go");
}

#[tokio::test]
async fn a_quote_reclassed_under_a_new_rule_set_logs_no_false_line_until_it_is_found_false_again() {
    let (_guard, mut lines) = capture_field("rules");
    let dir = data_dir("watch-quotes-rule-lines-reclassed");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, false);
    checker.suspects.push(logged_under_one(3));
    poll(&mut checker, &fake, &[5]).await;
    // A replaced copy lists BTC as a share, whose tolerance judges the quote again.
    rewrite_copy(
        &dir,
        AssetClass::Equity,
        QUOTES.iter().map(|(seq, mid)| prices(*seq, BTC, &[("coinbase", mid, TS, None)])),
    );
    *fake.rules.lock().unwrap() = (2, 15);
    poll(&mut checker, &fake, &[]).await;
    assert!(versions(&mut lines, "the logged quote is false").is_empty(), "no false line");
    assert!(!checker.suspects[0].progress.paged, "its page withdrawn until both checks find it false again");
}

#[tokio::test]
async fn other_terms_under_the_same_version_withdraw_the_page() {
    let (_guard, mut lines) = capture_field("rules");
    let dir = data_dir("watch-quotes-rule-lines-same-version");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, false);
    checker.suspects.push(logged_under_one(3));
    poll(&mut checker, &fake, &[5]).await;
    // A reorganisation puts a window of 400 s either side under rule set 1. That window's history is not out yet.
    *fake.window.lock().unwrap() = 400;
    poll(&mut checker, &fake, &[]).await;
    let progress = &checker.suspects[0].progress;
    assert_eq!((progress.paged, &progress.history), (false, &None), "its verdicts withdrawn");
    assert_eq!(checker.suspects[0].window_to, TS + 400_000, "the window that rule set 1 now gives");
    assert_eq!(versions(&mut lines, "rule set 1 moves the window or the tolerance"), ["1"]);
}

#[tokio::test]
async fn a_challenge_is_not_sent_while_the_latest_block_gives_other_terms_under_its_version() {
    let (_guard, mut lines) = capture_field("rules");
    let dir = data_dir("watch-quotes-rule-lines-latest-terms");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, true);
    checker.suspects.push(logged_under_one(3));
    // At the latest block, rule set 1 gives crypto a tolerance of 20 bps.
    *fake.latest_terms.lock().unwrap() = Some((30, 20));
    poll(&mut checker, &fake, &[5]).await;
    assert!(fake.sent.lock().unwrap().is_empty(), "nothing sent");
    assert!(!checker.suspects[0].progress.refused, "no refusal");
    let found = logged(&mut lines, "the watcher's challenge of the false quote is not sent");
    let [(message, version)] = found.as_slice() else { panic!("one line: {found:?}") };
    assert!(message.contains("rule set 1 gives the quote another window or tolerance"), "{message}");
    assert!(message.ends_with("the next poll judges the quote again under the current rule set"), "{message}");
    assert_eq!(version, "1");
}

#[tokio::test]
async fn other_terms_under_the_same_version_drop_a_stored_decision_and_the_quote_is_judged_again() {
    let (_guard, mut lines) = capture_field("rules");
    let dir = data_dir("watch-quotes-rule-lines-stored-decision");
    let fake = Fake::holding(&[5]);
    let mut checker = checker(&dir, false);
    // Under rule set 1, at 15 bps, the published history put the quote inside, while the copy could not say its class.
    let how = "the quote lies within its source's published history, 102.36 to 102.36".to_owned();
    let progress = Progress { history: None, ends: Some(Deferred { rules: 1, how }), ..Progress::default() };
    checker.suspects.push(Suspect { progress, ..judged(3, false) });
    // A reorganisation puts a tolerance of 10 bps for crypto under rule set 1. The poll comes before the quote's
    // published history is out, so a quote judged again waits for that history.
    *fake.rules.lock().unwrap() = (1, 10);
    poll_at(&mut checker, &fake, (TS as u64 + 40_000) / 1_000, &[5]).await;
    let seen = logged(&mut lines, "");
    let rules_of = |start: &str| -> Vec<&str> {
        seen.iter().filter(|(message, _)| message.starts_with(start)).map(|(_, rules)| rules.as_str()).collect()
    };
    assert!(rules_of("a suspect quote settles").is_empty(), "the stored decision is not carried out");
    assert_eq!(rules_of("the decision to let a quote go, stored under rule set 1"), ["1"]);
    let suspect = &checker.suspects[0];
    assert_eq!((suspect.tolerance_bps, &suspect.progress.ends), (10, &None), "judged again at 10 bps");
}
