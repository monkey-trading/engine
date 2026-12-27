//! The operator's node admits a member's verification only when its quote binds the statement it
//! asked under its challenge, from the release the member registered, under a policy no weaker than
//! its own, and from a member and release that sequenced none of the range; it asks the qualifying
//! members of the turn's order first to last, signing each question, gives the sequencer the first it
//! admits, signed by the member's promotable standby key where the custody quorum reads the schedule
//! listing one, and pages `log_check_pending` once while a check stays due, which each verified check ends.

use super::*;

use std::collections::BTreeSet;
use std::sync::Arc;

use engine_core::Fixed;
use engine_core::types::{AccountId, Millis};
use futures_util::future::BoxFuture;

use crate::checkpoints::{Assigned, LifecycleEvidence, Observation, VaultState};
use crate::handover::quorum::{Held, ReleaseQuorum};
use crate::log::Checkpoint;
use crate::log_check::answer::{Answering, Checked, CheckedHeads};
use crate::log_check::{Sequencers, VerifiedHead};
use crate::standby::operator_key::held_for_test;
use crate::tee::MockAttestor;
use crate::test_support::{Alert, capture_alerts_and_resolutions, dev_config, wait_for};

const TURN: u64 = 20_755;
const CONFIG: [u8; 32] = [0xc1; 32];

#[tokio::test]
async fn a_verification_counts_only_from_the_registered_release_outside_the_range_binding_what_was_asked() {
    let own = Platform { launch_digest: [0; 48], policy: 0, tcb: 0 };
    let checks =
        Checks { domain: domain(), provider: TeeProvider::Mock, cpu_models: &[], own: &own, now_seconds: None };
    let (c, b) = (member(0xc, ""), member(0xb, ""));
    // B's member on another release, as after an upgrade.
    let b_upgraded = HandoverSource { release: release_of(0xd).0, ..member(0xb, "") };
    let nonce = [0x11; 32];
    let asked = statement();
    let excluded = sequencers(&[0xb]);

    let verified = answer(0xc, CONFIG, &nonce, &asked).await;
    let Answer::Verified { standby: Some(signed), .. } = &verified else { panic!("an answer with no standby key") };
    let key = signed.key;
    assert_eq!(admit(&checks, (&nonce, &asked), &c, &excluded, verified).unwrap(), (release_of(0xc), key));

    let refusals = [
        ("a refusal", Answer::Refused { reason: "not yet".into() }, &c, "refused"),
        ("another challenge", answer(0xc, CONFIG, &[0x22; 32], &asked).await, &c, "binds other data"),
        (
            "another statement",
            answer(0xc, CONFIG, &nonce, &Statement { turn: TURN + 1, ..asked }).await,
            &c,
            "binds other data",
        ),
        ("another member's release", answer(0xc, CONFIG, &nonce, &asked).await, &b, "not 0x"),
        ("another config", answer(0xc, [0xc2; 32], &nonce, &asked).await, &c, "not 0x"),
        // A verification from B's own release, which sequenced the range, is refused, and so is one
        // from B's member on another release.
        ("a release in the range", answer(0xb, CONFIG, &nonce, &asked).await, &b, "sequenced part of the range"),
        (
            "a member in the range",
            answer(0xd, CONFIG, &nonce, &asked).await,
            &b_upgraded,
            "sequenced part of the range",
        ),
    ];
    for (what, answer, from, says) in refusals {
        let err = admit(&checks, (&nonce, &asked), from, &excluded, answer).expect_err(what);
        assert!(format!("{err:#}").contains(says), "{what}: {err:#}");
    }
    let stricter = Platform { policy: 0x30000, ..own };
    let checks = Checks { own: &stricter, ..checks };
    let weaker = admit(&checks, (&nonce, &asked), &c, &excluded, answer(0xc, CONFIG, &nonce, &asked).await);
    assert!(format!("{:#}", weaker.unwrap_err()).contains("guest policy"), "a weaker policy was admitted");
}

#[test]
fn the_node_asks_neither_itself_nor_a_member_or_release_in_the_range_nor_a_member_with_no_endpoint() {
    // F sequenced part of the range on a release it has since left.
    let f = HandoverSource { release: release_of(0x9).0, ..member(0xf, "f:1") };
    let order = [member(0xa, "a:1"), member(0xb, "b:1"), member(0xd, ""), f, member(0xc, "c:1"), member(0xe, "e:1")];
    let excluded = Sequencers {
        candidates: BTreeSet::from([AccountId([0xf; 20])]),
        releases: BTreeSet::from([release_of(0xe)]),
        in_office: (TURN - 1, AccountId([0xf; 20])),
    };
    let due = due(AccountId([0xa; 20]), excluded);
    let asked: Vec<_> = qualifying(&order, &due).map(|member| member.candidate).collect();
    assert_eq!(asked, [AccountId([0xb; 20]), AccountId([0xc; 20])]);
}

#[tokio::test]
async fn the_first_qualifying_member_is_asked_first_then_the_next_and_the_sequencer_takes_the_admitted_one() {
    // A asks: with both replicas past the checkpoint, B, first in the order after A, verifies.
    assert_eq!(first_admitted(Some(head()), &[]).await, release_of(0xb));
    // B's replica has not verified the checkpoint yet; C, the next qualifying member, has.
    assert_eq!(first_admitted(None, &[]).await, release_of(0xc));
}

/// A member the schedule promoted or skipped to in a turn the range spans, whose assignment the log has
/// yet to mirror, may have sequenced part of the range: it is not asked, though its replica verified the
/// checkpoint, and the next qualifying member is.
#[tokio::test]
async fn a_member_promoted_or_skipped_to_in_a_turn_the_range_spans_is_not_asked() {
    assert_eq!(first_admitted(Some(head()), &[0xb]).await, release_of(0xc));
}

#[tokio::test(start_paused = true)]
async fn a_check_no_member_verifies_pages_once_and_the_episode_ends_once_it_is_not_due() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    // B, the only other member, registered no handover endpoint: no round admits anything.
    let order = vec![member(0xa, "127.0.0.1:1"), member(0xb, "")];
    let (sequencer, _requests) = mpsc::channel(4);
    let (due_tx, due_rx) = watch::channel(Some(due(AccountId([0xa; 20]), sequencers(&[0xa]))));
    let asker = asker(order, &sequencer, due_rx);
    let drive = async {
        tokio::time::sleep(PENDING_ALERT_AFTER / 2).await;
        assert!(named(&mut alerts, "log_check_pending").is_empty(), "a check due for a moment paged");
        tokio::time::sleep(PENDING_ALERT_AFTER * 4).await;
        let paged = named(&mut alerts, "log_check_pending");
        assert_eq!(paged.len(), 1, "one episode, one page: {paged:?}");
        assert_eq!(paged[0]["turn"], TURN.to_string());
        due_tx.send_replace(None);
        tokio::time::sleep(RETRY).await;
        let ended = named(&mut resolved, "log_check_pending");
        assert_eq!(ended.len(), 1, "{ended:?}");
        assert_eq!(ended[0]["turn"], TURN.to_string());
        assert!(named(&mut alerts, "log_check_pending").is_empty(), "the alert paged again");
    };
    tokio::select! {
        () = drive => {}
        ran = asker.run() => panic!("the asker stopped: {ran:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn the_page_comes_due_during_a_round_that_outlasts_it() {
    let (_guard, mut alerts, _resolved) = capture_alerts_and_resolutions();
    // One round, reading the order, takes four times the alert's threshold.
    let order = vec![member(0xa, "127.0.0.1:1"), member(0xb, "")];
    let (sequencer, _requests) = mpsc::channel(4);
    let (_due_tx, due_rx) = watch::channel(Some(due(AccountId([0xa; 20]), sequencers(&[0xa]))));
    let asker = slow_asker(order, PENDING_ALERT_AFTER * 4, BTreeSet::new(), &sequencer, due_rx);
    let drive = async {
        tokio::time::sleep(PENDING_ALERT_AFTER * 2).await;
        let paged = named(&mut alerts, "log_check_pending");
        assert_eq!(paged.len(), 1, "the page waited for the round to end: {paged:?}");
    };
    tokio::select! {
        () = drive => {}
        ran = asker.run() => panic!("the asker stopped: {ran:?}"),
    }
}

/// A verified check ends its wait: the page its wait raised ends at once, and the next check due in the
/// same turn, as within a turn, waits from then and pages afresh while no member verifies it.
#[tokio::test]
async fn a_verified_check_ends_its_page_and_the_next_due_in_the_turn_pages_afresh() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    // B's replica has verified nothing yet, so the first check pages before B can verify it.
    let checked = CheckedHeads::default();
    let (b, b_endpoint) = following_from(0xb, checked.clone());
    let order = vec![member(0xa, "127.0.0.1:1"), member(0xb, &b_endpoint)];
    let (sequencer, mut requests) = mpsc::channel(4);
    let first = due(AccountId([0xa; 20]), sequencers(&[0xa]));
    let later = Due { head: VerifiedHead { seq: 41, ..head() }, from: 41, ..first.clone() };
    let (due_tx, due_rx) = watch::channel(Some(first));
    let asker = asker(order, &sequencer, due_rx);
    let drive = async {
        assert_eq!(next_named(&mut alerts, "log_check_pending").await["turn"], TURN.to_string());
        // B's replica verifies the checkpoint, the sequencer takes B's verification, and a later
        // checkpoint's check comes due in the same turn, which B's replica has not verified.
        checked.record(Checked { head: head(), taken: Some((TURN, 0)), signer: AccountId(key().address()), from: 0 });
        let Some(Request::LogChecked { head: verified, reply, .. }) = requests.recv().await else {
            panic!("the asker gave the sequencer nothing");
        };
        assert_eq!(verified, head());
        due_tx.send_replace(Some(later));
        let taken = std::time::Instant::now();
        reply.send(true).unwrap();
        assert_eq!(next_named(&mut resolved, "log_check_pending").await["turn"], TURN.to_string());
        assert_eq!(next_named(&mut alerts, "log_check_pending").await["turn"], TURN.to_string());
        assert!(taken.elapsed() >= PENDING_ALERT_AFTER, "the later check paged before its own wait");
    };
    deadline::within("a verified check ends its page and the next pages afresh", async {
        tokio::select! {
            () = drive => {}
            never = b.run() => match never {},
            ran = asker.run() => panic!("the asker stopped: {ran:?}"),
        }
    })
    .await;
}

// ── Helpers ──

/// The schedule's order of one turn, read after `delay` at an observation whose signer epoch is 1,
/// and the members it promoted or skipped to in a turn from the range's first on.
struct Order {
    order: Vec<HandoverSource>,
    delay: Duration,
    reassigned: BTreeSet<AccountId>,
}

/// The members' promotable standby keys, as the custody quorum reads them, or why its read of one fails.
struct Listing(std::collections::BTreeMap<AccountId, Result<AccountId, &'static str>>);

/// What the schedule lists as B's promotable standby key.
#[derive(Clone, Copy, Debug)]
enum Listed {
    None,
    /// The key B's answers are signed with.
    Own,
    /// Another key.
    Other,
    /// Nothing the custody quorum can read.
    Unread,
}

/// A following member's answers, and the standby keys it signs them with.
struct Following {
    answering: Answering,
    keys: crate::standby_key::StandbyKeys,
    /// The endpoint, bound when the member was made, so no other socket can take its port before the
    /// member answers on it and connections wait in its backlog until it does.
    listener: tokio::net::TcpListener,
}

impl Following {
    /// Answers on its endpoint for as long as it runs.
    async fn run(&self) -> std::convert::Infallible {
        self.answering.run_on(&self.listener, &self.keys).await
    }
}

impl CheckpointChain for Order {
    async fn state(&self, _view: View) -> anyhow::Result<VaultState> {
        let zero = Fixed::ZERO;
        let (signer, checkpoint) = (AccountId([0; 20]), None);
        Ok(VaultState {
            height: 1,
            signer,
            checkpoint,
            balance: zero,
            deposits: 0,
            deposited: zero,
            distributions_paid: zero,
        })
    }

    async fn observe(&self, view: View, _approvals: &[crate::checkpoints::ApprovalId]) -> anyhow::Result<Observation> {
        let lifecycle = LifecycleEvidence {
            height: 1,
            block_hash: B256::repeat_byte(1),
            signer: AccountId([0; 20]),
            signer_epoch: 1,
            withdrawals_paused: false,
            total_withdrawn: Fixed::ZERO,
            checkpoint_seq: None,
            checkpoint_root: None,
            approvals: Vec::new(),
        };
        Ok(Observation { view, state: self.state(view).await?, lifecycle: Some(lifecycle) })
    }

    async fn post(&self, _checkpoint: &Checkpoint) -> anyhow::Result<()> {
        bail!("this vault takes no checkpoints")
    }

    async fn turn_order(&self, _at: &Observation, turn: u64) -> anyhow::Result<Vec<HandoverSource>> {
        assert_eq!(turn, TURN);
        tokio::time::sleep(self.delay).await;
        Ok(self.order.clone())
    }

    async fn reassignments(&self, turns: std::ops::Range<u64>) -> anyhow::Result<Vec<Assigned>> {
        assert_eq!(turns, TURN - 1..TURN + 1, "the in-office turn through the turn due");
        let reassigned =
            |candidate: &AccountId| Assigned { turn: TURN, position: 1, candidate: *candidate, reassigned: true };
        Ok(self.reassigned.iter().map(reassigned).collect())
    }
}

impl ReleaseQuorum for Listing {
    fn held<'a>(&'a self, _at: &'a Observation, _now_ms: Option<Millis>) -> BoxFuture<'a, anyhow::Result<Held>> {
        Box::pin(async { bail!("the log check reads no release") })
    }

    fn rotation<'a>(&'a self, _at: &'a Observation) -> BoxFuture<'a, anyhow::Result<(bool, bool)>> {
        Box::pin(async { bail!("the log check reads no rotation switch") })
    }

    fn promotable<'a>(
        &'a self,
        _at: &'a Observation,
        candidate: AccountId,
    ) -> BoxFuture<'a, anyhow::Result<Option<AccountId>>> {
        let listed = self.0.get(&candidate).copied().transpose().map_err(|e| anyhow::anyhow!(e));
        Box::pin(async move { listed })
    }
}

/// The release whose verification A's asker gives the sequencer, the order being A, B, whose replica
/// verified `b_head`, if any, and C, whose replica verified the checkpoint due, the schedule having
/// promoted or skipped to the members of `reassigned` in a turn the range spans.
async fn first_admitted(b_head: Option<VerifiedHead>, reassigned: &[u8]) -> B256 {
    first_admitted_listing(b_head, reassigned, Listed::None).await
}

/// `first_admitted`, the schedule listing `listed` as B's promotable standby key.
async fn first_admitted_listing(b_head: Option<VerifiedHead>, reassigned: &[u8], listed: Listed) -> B256 {
    let case =
        format!("the first admitted verification, B's head {b_head:?}, reassigned {reassigned:?}, listed {listed:?}");
    let (b, b_endpoint) = following(0xb, b_head);
    let (c, c_endpoint) = following(0xc, Some(head()));
    let order = vec![member(0xa, "127.0.0.1:1"), member(0xb, &b_endpoint), member(0xc, &c_endpoint)];
    let (sequencer, mut requests) = mpsc::channel(4);
    let (due_tx, due_rx) = watch::channel(Some(due(AccountId([0xa; 20]), sequencers(&[0xa]))));
    let reassigned = reassigned.iter().map(|byte| AccountId([*byte; 20])).collect();
    let b_key = match listed {
        Listed::None => None,
        Listed::Own => Some(Ok(b.keys.address())),
        Listed::Other => Some(Ok(AccountId([0xee; 20]))),
        Listed::Unread => Some(Err("the providers disagree")),
    };
    let listing = Listing(b_key.map(|key| (AccountId([0xb; 20]), key)).into_iter().collect());
    let asker = asker_over((Order { order, delay: Duration::ZERO, reassigned }, listing), &sequencer, due_rx);
    let taken = async {
        let Some(Request::LogChecked { head: checked, candidate, release, reply }) = requests.recv().await else {
            panic!("the asker gave the sequencer nothing");
        };
        assert_eq!(release_of(candidate.0[0]), release, "the verifier's candidate is not its release's");
        due_tx.send_replace(None);
        reply.send(true).unwrap();
        (checked, release)
    };
    // The members' endpoints are bound, so the asker's first connections wait for their answers.
    let (checked, release) = deadline::within(&case, async {
        tokio::select! {
            taken = taken => taken,
            ran = asker.run() => panic!("the asker stopped: {ran:?}"),
            never = b.run() => match never {},
            never = c.run() => match never {},
        }
    })
    .await;
    assert_eq!(checked, head(), "the asker gave another head");
    release
}

/// A's asker over the schedule's `order`, signing with `key()`, giving what it admits to `sequencer`.
fn asker(
    order: Vec<HandoverSource>,
    sequencer: &mpsc::Sender<Request>,
    due: watch::Receiver<Option<Due>>,
) -> Asker<Order> {
    slow_asker(order, Duration::ZERO, BTreeSet::new(), sequencer, due)
}

/// `asker`, over a schedule that takes `delay` to read the order and promoted or skipped to the members
/// of `reassigned` in a turn the range spans.
fn slow_asker(
    order: Vec<HandoverSource>,
    delay: Duration,
    reassigned: BTreeSet<AccountId>,
    sequencer: &mpsc::Sender<Request>,
    due: watch::Receiver<Option<Due>>,
) -> Asker<Order> {
    asker_over((Order { order, delay, reassigned }, Listing(Default::default())), sequencer, due)
}

/// A's asker over `chain` and the custody quorum's `listing`, signing with `key()`, giving what it admits to
/// `sequencer`.
fn asker_over(
    (chain, listing): (Order, Listing),
    sequencer: &mpsc::Sender<Request>,
    due: watch::Receiver<Option<Due>>,
) -> Asker<Order> {
    let own = Platform { launch_digest: [0; 48], policy: 0, tcb: 0 };
    let trusted = crate::test_support::trusted(Arc::new(crate::clock::test_clock::TestClock::default()));
    let platform = (domain(), TeeProvider::Mock, Vec::new(), own);
    Asker::new((chain, Arc::new(listing)), sequencer, due, platform, key(), trusted)
}

/// The operator enclave's key, which signs its checkpoints and its questions.
fn key() -> Arc<EnclaveKey> {
    Arc::new(EnclaveKey::test_key())
}

/// Whether `alert`, or its resolution, is named `name`.
fn is_named(alert: &Alert, name: &str) -> bool {
    alert.get("alert").or(alert.get("alert_resolved")).is_some_and(|got| got == name)
}

/// The alerts, or their resolutions, named `name` that `lines` has received.
fn named(lines: &mut mpsc::UnboundedReceiver<Alert>, name: &str) -> Vec<Alert> {
    std::iter::from_fn(|| lines.try_recv().ok()).filter(|alert| is_named(alert, name)).collect()
}

/// The next alert, or resolution, named `name` that `lines` receives.
async fn next_named(lines: &mut mpsc::UnboundedReceiver<Alert>, name: &str) -> Alert {
    wait_for(name, async {
        loop {
            let alert = lines.recv().await.expect("the capture ended");
            if is_named(&alert, name) {
                break alert;
            }
        }
    })
    .await
}

/// A following member running `byte`'s release whose replica verified `head`, if any, in `TURN` at
/// position 0, as `key()` signed it, and its endpoint.
fn following(byte: u8, head: Option<VerifiedHead>) -> (Following, String) {
    let checked = CheckedHeads::default();
    if let Some(head) = head {
        checked.record(Checked { head, taken: Some((TURN, 0)), signer: AccountId(key().address()), from: 0 });
    }
    following_from(byte, checked)
}

/// A following member running `byte`'s release whose replica's verified checkpoints are `checked`, and
/// its endpoint.
fn following_from(byte: u8, checked: CheckedHeads) -> (Following, String) {
    let mut cfg = dev_config();
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    held.set_nonblocking(true).unwrap();
    let listen = held.local_addr().unwrap();
    let listener = tokio::net::TcpListener::from_std(held).unwrap();
    cfg.tee.sealing = Some(toml::from_str(&format!("dir = '/nonexistent'\n[handover]\nlisten = '{listen}'")).unwrap());
    cfg.file_sha256 = CONFIG;
    cfg.custody.chain_id = domain().chain_id;
    cfg.custody.vault = domain().vault.to_string();
    let platform = Platform { launch_digest: [byte; 48], policy: 0, tcb: 0 };
    let held = held_for_test(AccountId(key().address()), key().pq_public_key().clone());
    let answering = Answering::new(&cfg, Box::new(MockAttestor), platform, (checked, held)).unwrap().unwrap();
    let keys = crate::log_check::answer::tests::standby();
    (Following { answering, keys, listener }, listen.to_string())
}

/// `byte`'s member, registering `byte`'s release and `endpoint`.
fn member(byte: u8, endpoint: &str) -> HandoverSource {
    HandoverSource {
        candidate: AccountId([byte; 20]),
        release: release_of(byte).0,
        api_hostname: format!("node-{byte}.test"),
        handover_endpoint: endpoint.into(),
    }
}

/// The release of `byte`'s measurement under `CONFIG`.
fn release_of(byte: u8) -> B256 {
    B256::from(Release { launch_digest: [byte; 48], config_sha256: CONFIG }.id())
}

/// `byte`'s member's answer to `nonce` and `statement`, running `config`, signed by a fresh standby key.
async fn answer(byte: u8, config: [u8; 32], nonce: &[u8; 32], statement: &Statement) -> Answer {
    let quoting = evidence::Quoting { provider: TeeProvider::Mock, processor: None, kds_base: "https://kds.test" };
    let platform = Platform { launch_digest: [byte; 48], policy: 0, tcb: 0 };
    let keys = crate::log_check::answer::tests::standby();
    let bound = report_data(domain(), nonce, statement, &config, (keys.address(), keys.pq_public_key().key_id()));
    let evidence = evidence::produce(&quoting, &MockAttestor, &platform, bound).await.unwrap();
    crate::log_check::answer::verified(&keys, &bound, &config, evidence).unwrap()
}

/// The check due on `TURN`, asked by `candidate`, with `excluded` sequencing its range.
fn due(candidate: AccountId, excluded: Sequencers) -> Due {
    Due { turn: TURN, position: 0, set: 1, candidate, head: head(), from: 0, excluded }
}

/// Who sequenced a range: each of `bytes`' members on its own release.
fn sequencers(bytes: &[u8]) -> Sequencers {
    Sequencers {
        candidates: bytes.iter().map(|byte| AccountId([*byte; 20])).collect(),
        releases: bytes.iter().map(|byte| release_of(*byte)).collect(),
        in_office: (TURN - 1, AccountId([bytes[0]; 20])),
    }
}

/// The statement of the check due, under signer epoch 1.
fn statement() -> Statement {
    let boundary = engine_core::turns::boundary(TURN).unwrap();
    Statement { signer_epoch: 1, boundary, turn: TURN, position: 0, set: 1, head: head(), from: 0 }
}

/// The checkpoint the check verifies.
fn head() -> VerifiedHead {
    VerifiedHead { seq: 40, link: B256::repeat_byte(4), root: B256::repeat_byte(0x40) }
}

/// The deployment the members answer in.
fn domain() -> CheckpointDomain {
    CheckpointDomain { chain_id: 31_337, vault: AccountId([0x77; 20]) }
}

mod deadline;
mod standby;
