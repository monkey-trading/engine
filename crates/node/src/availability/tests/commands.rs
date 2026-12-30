//! A replay dispute game's request of one command: paged as unanswered past half its deadline in its own words, as
//! nothing is struck, and never when the log's entry does not join the request's prefixes, which only a defence that
//! posted other prefixes asks for.

use alloy::primitives::FixedBytes;

use super::{CONTRACT, DEADLINE, Failing, Fake, RELAYER};
use crate::availability::Responder;
use crate::availability::chain::Challenge;
use crate::availability::range::tests_support::OwnLog;
use crate::dispute::claims::LogClaims;
use crate::test_support::capture_alerts;

/// The command at seq 2400.
const SEQ: u64 = 2400;

/// A request of the command at `SEQ` of `own`'s checkpoint, between prefixes its entry joins when `joined`.
fn request(own: &OwnLog, joined: bool) -> Challenge {
    let (bytes, chunked, _) = LogClaims::new(&own.dir).entry(SEQ).unwrap();
    let start = [0x5a; 32];
    let end = crate::log::extend_command_prefix(start, crate::log::identity_of_bytes(&bytes, chunked).digest);
    Challenge {
        command: true,
        firstSeq: SEQ,
        endSeq: SEQ,
        bounded: true,
        startPrefix: FixedBytes::from(start),
        endPrefix: FixedBytes::from(if joined { end } else { [0x6b; 32] }),
        ..own.challenge(0)
    }
}

#[tokio::test]
async fn an_unanswered_command_request_pages_that_nothing_is_struck() {
    let (_guard, mut alerts) = capture_alerts();
    let own = OwnLog::write("availability-command-unanswered");
    let fake = Fake::default();
    fake.open(request(&own, true));
    let mut responder =
        Responder::new(fake.clone(), Failing, (CONTRACT, RELAYER), own.source(), std::time::Duration::from_secs(1));
    responder.step().await.unwrap();
    assert_eq!(alerts.try_recv().expect("raised")["alert"], "availability_challenged");
    fake.0.lock().unwrap().time = own.challenge(0).dueAt - DEADLINE / 2;
    responder.step().await.unwrap();
    let unanswered = alerts.try_recv().expect("paged past half the deadline");
    assert_eq!(unanswered["alert"], "availability_unanswered");
    let message = unanswered["message"].as_str();
    assert!(
        message.contains(&format!("the command at seq {SEQ}")) && message.contains("nothing is struck"),
        "{message}"
    );
}

#[tokio::test]
async fn a_command_request_between_prefixes_the_log_does_not_join_is_never_paged() {
    let (_guard, mut alerts) = capture_alerts();
    let own = OwnLog::write("availability-command-unjoined");
    let fake = Fake::default();
    fake.open(request(&own, false));
    let mut responder = Responder::new(
        fake.clone(),
        fake.clone(),
        (CONTRACT, RELAYER),
        own.source(),
        std::time::Duration::from_secs(1),
    );
    responder.step().await.unwrap();
    assert_eq!(alerts.try_recv().expect("raised")["alert"], "availability_challenged");
    assert!(responder.unjoined.contains(&1), "the log's entry does not join the request's prefixes");
    fake.0.lock().unwrap().time = own.challenge(0).dueAt - DEADLINE / 2;
    responder.step().await.unwrap();
    assert!(alerts.try_recv().is_err(), "no page for a request the log cannot answer");
    assert!(fake.0.lock().unwrap().calls.is_empty(), "and nothing is published");
}

/// A responder that first reads such a request past half its deadline, as a run that took the turn then does, judges it
/// against the log before it can page, and pages nothing.
#[tokio::test]
async fn an_unjoined_command_request_first_read_past_half_its_deadline_is_never_paged() {
    let (_guard, mut alerts) = capture_alerts();
    let own = OwnLog::write("availability-command-unjoined-late");
    let fake = Fake::default();
    fake.open(request(&own, false));
    fake.0.lock().unwrap().time = own.challenge(0).dueAt - DEADLINE / 2;
    let mut responder = Responder::new(
        fake.clone(),
        fake.clone(),
        (CONTRACT, RELAYER),
        own.source(),
        std::time::Duration::from_secs(1),
    );
    responder.step().await.unwrap();
    assert_eq!(alerts.try_recv().expect("raised")["alert"], "availability_challenged");
    assert!(alerts.try_recv().is_err(), "no page for a request the log cannot answer");
    assert!(responder.unjoined.contains(&1), "judged against the log on its first read");
}
