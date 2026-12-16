//! A member's tries at its turn: a failed take keeps its replica unless the take began changing the
//! copy, a refused tip pages naming the turn, and after `TAIL_ATTEMPTS` refusals the member leaves
//! its turn to a whole-log start, which sets the copy aside; `skip.rs`, its tries under a skip (#596).

use super::*;
use tokio::task::JoinHandle;

use crate::handover::stand_in::{Answer, serve_tail};
use crate::handover::tail::{CopyChanged, TailMiss};
use crate::log::{CheckpointDomain, MANIFEST};

/// A turn whose take fails, here at the start's reads, keeps the member's replica: it follows for a
/// stint before each retry and replays nothing again. Its failures are no source's refusals, so it
/// retries past `TAIL_ATTEMPTS` for `RETRY_FOR` before it leaves its turn to the start, which takes
/// the whole log as a node with no copy does.
#[tokio::test]
async fn a_member_whose_turn_cannot_be_taken_keeps_its_replica_and_falls_back() {
    let fixture = Fixture::start("member-fallback", true).await;
    let operator = fixture.operator(true).await;
    fixture.registry.name(&operator.host);
    fixture.registry.draw(fixture.release().id());
    fixture.time.set(FIRST + 1);
    let mut member = fixture.member();
    let drive = async {
        operator.wait_for_connections(1).await;
        fixture.time.set(OWN + 1);
    };
    let started = std::time::Instant::now();
    let (turn, ()) = tokio::join!(member.until_turn(), drive);
    assert!(matches!(turn.unwrap(), Turn::Hold), "the member did not fall back to the cold start");
    assert!(started.elapsed() >= RETRY_FOR, "the member fell back before its failures outlasted RETRY_FOR");
    assert_eq!(member.metrics.full_replays.get(), 1, "a failed take rebuilt the replica");
    assert!(operator.connections() > TAIL_ATTEMPTS, "the member counted failures no source refused");
    assert_left_to_the_start(&fixture.cfg.node.log_dir);
}

/// A take that failed once it began changing the copy, here on a tail the copy cannot take, comes out
/// of the take as `CopyChanged`, so the member rebuilds its replica before the next try; the
/// refusals after it keep the rebuilt one, and each counts toward `TAIL_ATTEMPTS`.
#[tokio::test]
async fn a_take_that_changed_the_copy_rebuilds_the_replica_and_a_refusal_does_not() {
    let refused = Answer::Missed(TailMiss::Lagged);
    let script = vec![Answer::Tail(b"not a log entry\n".to_vec()), refused.clone(), refused];
    let (fixture, operator, served, asked) = in_own_turn("member-copy-changed", script).await;
    let mut member = fixture.member();
    let turn = member.until_turn().await;
    served.abort();
    assert!(matches!(turn.unwrap(), Turn::Hold), "the member did not fall back to the cold start");
    assert_eq!(asked.load(Ordering::SeqCst), TAIL_ATTEMPTS, "the member's tries at the predecessor");
    assert!(operator.connections() >= TAIL_ATTEMPTS, "the member did not follow the incumbent between its tries");
    assert_eq!(member.metrics.full_replays.get(), 2, "only the take that changed the copy rebuilt the replica");
    assert_left_to_the_start(&fixture.cfg.node.log_dir);
}

/// Each refusal of the member's tip pages within the take's span, naming the turn, and keeps the
/// replica: a tip not on the incumbent's log Critical `handover_tip_not_on_log`, one it no longer
/// retains Warning `handover_tail_lagged`.
#[tokio::test]
async fn each_refused_tip_pages_naming_the_turn_and_keeps_the_replica() {
    let (_guard, mut alerts) = capture_alerts();
    let lagged = Answer::Missed(TailMiss::Lagged);
    let script = vec![Answer::Missed(TailMiss::NotOnLog), lagged.clone(), lagged];
    let (fixture, _operator, served, _) = in_own_turn("member-tip-refused", script).await;
    let mut member = fixture.member();
    let turn = member.until_turn().await;
    served.abort();
    assert!(matches!(turn.unwrap(), Turn::Hold), "the member did not fall back to the cold start");
    assert_eq!(member.metrics.full_replays.get(), 1, "a refusal rebuilt the replica");
    let paged: Vec<_> = std::iter::from_fn(|| alerts.try_recv().ok())
        .filter(|alert| alert["alert"].starts_with("handover_"))
        .map(|alert| (alert["alert"].clone(), alert["turn"].clone(), alert["level"].clone()))
        .collect();
    let named = |alert: &str, level: &str| (alert.to_owned(), "12".to_owned(), level.to_owned());
    let lagged = named("handover_tail_lagged", "WARN");
    assert_eq!(paged, [named("handover_tip_not_on_log", "ERROR"), lagged.clone(), lagged]);
}

/// A member's wait for its turn ends its following: an `operator_quote_unverified` episode still open then, of the
/// origin it followed, ends with the wait, however the turn goes (#1632).
#[tokio::test]
async fn the_wait_for_a_turn_ends_an_open_operator_quote_episode() {
    let (_guard, _alerts, mut resolved) = crate::test_support::capture_alerts_and_resolutions();
    let lagged = Answer::Missed(TailMiss::Lagged);
    let (fixture, operator, served, _) = in_own_turn("member-turn-episode", vec![lagged; TAIL_ATTEMPTS]).await;
    let mut member = fixture.member();
    let key = crate::tee::EnclaveKey::test_key();
    let (enclave, followed) = (AccountId(key.address()), format!("https://{}", operator.host));
    member.operator_keys =
        crate::standby::operator_key::unverified_for_test(enclave, key.pq_public_key().clone(), &followed);
    let turn = member.until_turn().await;
    served.abort();
    assert!(matches!(turn.unwrap(), Turn::Hold), "the member did not fall back to the cold start");
    let ended = std::iter::from_fn(|| resolved.try_recv().ok())
        .find(|event| event["alert_resolved"] == "operator_quote_unverified")
        .expect("the episode stayed open past the wait");
    assert_eq!(ended["origin"], followed);
}

/// Every source's failure is classified, though a later source, the turn before's, fails another
/// way: the incumbent's tail that changed the copy rebuilds the replica, and its refusals page.
#[tokio::test]
async fn each_sources_failure_is_classified_though_a_later_source_fails() {
    let (_guard, mut alerts) = capture_alerts();
    let refused = Answer::Missed(TailMiss::NotOnLog);
    let script = vec![Answer::Tail(b"not a log entry\n".to_vec()), refused.clone(), refused];
    let (fixture, _operator, served, asked) = in_own_turn("member-sources", script).await;
    let nothing = "127.0.0.1:9".to_owned();
    let (candidate, release) = (AccountId([0x0a; 20]), [0x0a; 32]);
    fixture.registry.prior(HandoverSource {
        candidate,
        release,
        api_hostname: nothing.clone(),
        handover_endpoint: nothing,
    });
    let mut member = fixture.member();
    let turn = member.until_turn().await;
    served.abort();
    assert!(matches!(turn.unwrap(), Turn::Hold), "the member did not fall back to the cold start");
    assert_eq!(asked.load(Ordering::SeqCst), TAIL_ATTEMPTS, "the member's tries at the incumbent");
    assert_eq!(member.metrics.full_replays.get(), 2, "the copy the incumbent's tail changed was not rebuilt");
    let paged =
        std::iter::from_fn(|| alerts.try_recv().ok()).filter(|alert| alert["alert"] == "handover_tip_not_on_log");
    assert_eq!(paged.count(), 2, "the incumbent's refusals were not paged");
}

/// While the predecessor holds its answer, as an incumbent does while its handover's final checkpoint
/// waits for a member to confirm its seq, the member follows the incumbent, so its copy and member link
/// reach what the incumbent sealed: in a set of two, the member taking the turn is the only one that
/// could confirm it.
#[tokio::test]
async fn a_member_follows_the_incumbent_while_the_predecessor_holds_its_answer() {
    let held = Arc::new(tokio::sync::Notify::new());
    let lagged = Answer::Missed(TailMiss::Lagged);
    let script = vec![Answer::Held(held.clone(), Box::new(lagged.clone())), lagged.clone(), lagged];
    let (fixture, operator, served, asked) = in_own_turn("member-follows-asked", script).await;
    let mut member = fixture.member();
    let drive = async {
        crate::test_support::wait_for("the member's request", async {
            while asked.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await;
        // Two more connections: at least one made while the answer is held.
        operator.wait_for_connections(operator.connections() + 2).await;
        held.notify_one();
    };
    let (turn, ()) = tokio::join!(member.until_turn(), drive);
    served.abort();
    assert!(matches!(turn.unwrap(), Turn::Hold), "the member did not fall back to the cold start");
}

/// A vault read that fails once as the member opens its copy at its turn does not set the copy aside:
/// the member retries, builds its replica once, and asks the predecessor for the tail, which here
/// refuses it `TAIL_ATTEMPTS` times before the member leaves the turn to the start.
#[tokio::test]
async fn a_failed_read_opening_the_copy_at_a_turn_is_retried_and_the_tail_asked_for() {
    let lagged = Answer::Missed(TailMiss::Lagged);
    let (fixture, _operator, served, asked) = in_own_turn("member-open-retry", vec![lagged; TAIL_ATTEMPTS]).await;
    fixture.registry.flaky.arm();
    let mut member = fixture.member();
    let turn = member.until_turn().await;
    served.abort();
    assert!(matches!(turn.unwrap(), Turn::Hold));
    assert_eq!(asked.load(Ordering::SeqCst), TAIL_ATTEMPTS, "the member did not ask for the tail after the retry");
    assert_eq!(member.metrics.full_replays.get(), 1, "the copy was replayed other than once");
}

/// A take's tries count only the holding they were counting: once another holding is taken, as after a
/// skip moved a failing taker to following or at a later turn, failures start afresh, so its first
/// failure is retried rather than left to the start; tries at one holding, following between them as a
/// failed read of the latest assignment reads, still run out; and a wait logs once until a try fails.
#[test]
fn a_take_abandoned_for_another_holding_carries_no_failures_into_it() {
    let long_ago = std::time::Instant::now().checked_sub(RETRY_FOR).expect("an instant RETRY_FOR back");
    let failing = |holding| {
        let mut tries = Tries::default();
        tries.at(holding);
        tries.failing_since = Some(long_ago);
        tries
    };
    // A later turn's holding, or another one of the same turn.
    for next in [(13, 8), (12, 22)] {
        let mut tries = failing((12, 21));
        tries.at(next);
        assert!(!tries.failed(false), "{next:?}: its first failure fell back on the abandoned take's");
    }
    // The same holding's failures past `RETRY_FOR` run out, following between its tries or not.
    let mut tries = failing((12, 21));
    tries.at((12, 21));
    assert!(tries.failed(false), "failures past RETRY_FOR did not fall back");
    // Refusals at one holding count toward `TAIL_ATTEMPTS` across its tries.
    let mut tries = Tries::default();
    tries.at((12, 21));
    assert!((1..TAIL_ATTEMPTS).all(|_| !tries.failed(true)), "refusals ran out early");
    tries.at((12, 21));
    assert!(tries.failed(true), "refusals at one holding did not run out across its tries");
    // A wait is new once, until a try fails or another holding is taken.
    let mut tries = Tries::default();
    tries.at((12, 21));
    assert!(tries.waits() && !tries.waits(), "a wait logged other than once");
    tries.failed(false);
    assert!(tries.waits(), "a wait after a failed try was not new");
    tries.at((13, 8));
    assert!(tries.waits(), "a wait at another holding was not new");
}

/// Only a replica that refused an entry, or a copy a handover began changing, is rebuilt.
#[test]
fn only_a_refused_entry_or_a_part_changed_copy_rebuilds_the_replica() {
    assert!(damaged(&anyhow::anyhow!("an entry").context(ReplicaRefused)));
    assert!(damaged(&anyhow::anyhow!("a tail").context(CopyChanged)));
    assert!(!damaged(&anyhow::anyhow!("the predecessor refused the request")));
}

/// A member that comes up in its own turn, its copy holding the operator's log, which `operator`
/// streams as the incumbent: the turn takes over from a stand-in predecessor answering as `script`
/// says, whose task and request count come back too. Rotation is off, so the start's reads need no
/// chain and the take reaches the predecessor.
async fn in_own_turn(name: &str, script: Vec<Answer>) -> (Fixture, Operator, JoinHandle<()>, Arc<AtomicUsize>) {
    in_own_turn_at(name, script, None).await
}

/// `in_own_turn`, with the incumbent's API at `api_hostname` when given, though the stand-in operator
/// still runs.
async fn in_own_turn_at(
    name: &str,
    script: Vec<Answer>,
    api_hostname: Option<String>,
) -> (Fixture, Operator, JoinHandle<()>, Arc<AtomicUsize>) {
    let mut fixture = Fixture::start(name, true).await;
    fixture.cfg.operator.rotation_enabled = false;
    let operator = fixture.operator(true).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    fixture.registry.source(HandoverSource {
        candidate: AccountId([0x0b; 20]),
        release: [0x0b; 32],
        api_hostname: api_hostname.unwrap_or_else(|| operator.host.clone()),
        handover_endpoint: listener.local_addr().unwrap().to_string(),
    });
    fixture.registry.draw(fixture.release().id());
    let mut keys = KeySet::for_key(&EnclaveKey::test_key()).unwrap();
    keys.predecessor_head = Some(crate::tee::keys::Head { seq: 99, root: format!("0x{}", "ab".repeat(32)) });
    let domain =
        CheckpointDomain { chain_id: fixture.cfg.custody.chain_id, vault: fixture.cfg.custody.vault.parse().unwrap() };
    let (served, asked) = serve_tail(listener, domain, keys, script);
    fixture.time.set(OWN + 1);
    (fixture, operator, served, asked)
}

/// A one-off failure of a vault read: `arm` lets the next read through and fails the one after it,
/// as a provider's blip does between the read that names a turn and the one that opens the copy.
#[derive(Clone, Default)]
pub(super) struct Flaky(Arc<Mutex<u8>>);

impl Flaky {
    fn arm(&self) {
        *self.0.lock().unwrap() = 2;
    }

    /// Passes the read, or fails it once armed.
    pub(super) fn read(&self) -> anyhow::Result<()> {
        let mut state = self.0.lock().unwrap();
        match *state {
            2 => *state = 1,
            1 => {
                *state = 0;
                anyhow::bail!("the provider failed once");
            }
            _ => {}
        }
        Ok(())
    }
}

/// The copy in `dir` is left whole for the start, whose whole-log take sets it aside
/// (`node::keys`'s tests).
fn assert_left_to_the_start(dir: &std::path::Path) {
    assert!(dir.join(MANIFEST).exists(), "the wait moved the copy");
    assert!(!dir.with_extension("aside").exists(), "the wait set the copy aside before the start's take");
}

mod carry;
mod skip;

/// An incumbent that accepts the stream's connection and never completes its handshake holds neither
/// catch-up before the take, the copy's opened at the turn nor the take's own, past its budget: the
/// predecessor is asked well within `FETCH_TIMEOUT`, and the catch-up that never reached the incumbent
/// says so at warn level.
#[tokio::test]
async fn an_incumbent_that_stalls_its_handshake_holds_the_catch_ups_to_their_budgets() {
    let (_guard, mut logged) = crate::test_support::capture_field("message");
    let stalled = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = stalled.local_addr().unwrap().to_string();
    let holding = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = stalled.accept().await {
            held.push(stream);
        }
    });
    let lagged = Answer::Missed(TailMiss::Lagged);
    let (fixture, _operator, served, asked) =
        in_own_turn_at("member-stalled-incumbent", vec![lagged; TAIL_ATTEMPTS], Some(host)).await;
    let mut member = fixture.member();
    let started = std::time::Instant::now();
    let drive = async {
        while asked.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        started.elapsed()
    };
    let mut turn = std::pin::pin!(member.until_turn());
    let waited = tokio::select! {
        waited = drive => waited,
        _ = &mut turn => panic!("the member left its turn before asking the predecessor"),
    };
    assert!(waited < crate::standby::FETCH_TIMEOUT / 3, "the predecessor was asked after {waited:?}");
    // The warning is logged by the take's follow of the incumbent while the predecessor answers, after the ask:
    // the member goes on running while it is waited for, within a bound, and every event seen is kept so a
    // failure names the path the take went through (#1659).
    let mut seen = Vec::new();
    let waiting = async {
        let mut running = true;
        loop {
            tokio::select! {
                event = logged.recv() => {
                    let Some(event) = event else { return false };
                    let warned = event["level"] == "WARN" && event["message"].contains("connected");
                    seen.push(format!("{} {}", event["level"], event["message"]));
                    if warned {
                        return true;
                    }
                }
                _ = &mut turn, if running => running = false,
            }
        }
    };
    let warned = tokio::time::timeout(std::time::Duration::from_secs(2), waiting).await.unwrap_or(false);
    served.abort();
    holding.abort();
    assert!(
        warned,
        "a catch-up that never reached the incumbent did not warn: the predecessor was asked after {waited:?}; \
         events logged in order: {seen:#?}"
    );
}
