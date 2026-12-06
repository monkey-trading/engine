//! The attestation the member link serves: kept beside the seal and served at once while current, quoted at
//! open otherwise, and quoted afresh by its own task when due, the last kept through a failed or hanging quote,
//! which the link's answers never wait on.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::clock::test_clock::TestClock;
use crate::liveness::fake::DOMAIN;
use crate::tee::MockAttestor;
use crate::test_support::scratch_dir;

const CANDIDATE: AccountId = AccountId([0xb2; 20]);

/// What the key service does with a quote's collateral fetch.
#[derive(Clone, Copy)]
enum Service {
    Answers,
    Refuses,
    Hangs,
    /// Answers a quote that does not bind what it states.
    Forges,
}

/// A member's standby keys, the member link's copy, and the quotes asked of a key service a test sets.
struct Rig {
    keys: Arc<StandbyKeys>,
    dir: PathBuf,
    copy: Copy,
    quotes: Arc<AtomicUsize>,
    service: Arc<Mutex<Service>>,
}

impl Rig {
    fn new(name: &str) -> Self {
        let dir = scratch_dir(name);
        let keys = Arc::new(StandbyKeys::for_test(&dir));
        Self {
            keys,
            dir,
            copy: Copy::default(),
            quotes: Arc::default(),
            service: Arc::new(Mutex::new(Service::Answers)),
        }
    }

    /// The attestation of the rig's keys on `copy`, quoted under the mock TEE while the service answers.
    fn attesting(&self, copy: &Copy) -> Attesting {
        let tee = (crate::config::TeeProvider::Mock, None, String::new());
        let collateral = Arc::new(CollateralCache::new(COLLATERAL_REUSE));
        let real = quote((self.keys.clone(), CANDIDATE, DOMAIN.standby), tee, Arc::new(MockAttestor), collateral);
        let (quotes, service) = (self.quotes.clone(), self.service.clone());
        let quote: Quote = Arc::new(move |now| {
            quotes.fetch_add(1, Ordering::SeqCst);
            match *service.lock().unwrap() {
                Service::Answers => real(now),
                Service::Refuses => Box::pin(async { anyhow::bail!("the key service refused") }),
                Service::Hangs => Box::pin(std::future::pending()),
                Service::Forges => {
                    let quoted = real(now);
                    Box::pin(async move {
                        let mut request = quoted.await?;
                        request.nonce ^= 1;
                        Ok(request)
                    })
                }
            }
        });
        let checks = (crate::config::TeeProvider::Mock, Vec::new());
        Attesting::new(quote, (&self.keys, CANDIDATE, DOMAIN.standby), checks, &self.dir, Some(copy.clone()))
    }

    /// The nonce of the attestation `copy` serves for the rig's key.
    fn served(&self, copy: &Copy) -> Option<u64> {
        copy.attestation(self.keys.address()).ok().map(|request| request.nonce)
    }

    fn quotes(&self) -> usize {
        self.quotes.load(Ordering::SeqCst)
    }

    fn set(&self, service: Service) {
        *self.service.lock().unwrap() = service;
    }
}

/// The boundary the tests' times fall before, and a time half a turn before it, clear of every window.
fn boundary() -> u64 {
    next_boundary(1_800_000_000)
}

fn ms(secs: u64) -> Millis {
    Millis::try_from(secs * 1000).unwrap()
}

/// A standby side that opens with nothing kept quotes before the member link answers and keeps it beside the
/// seal; one that opens again, as after a handover, serves the kept one at once while it is current, and quotes
/// afresh once it is due, or once the kept one is damaged or its expiry, from which its quote time is read, moved.
#[tokio::test]
async fn an_open_serves_the_kept_attestation_while_current_and_quotes_one_otherwise() {
    let rig = Rig::new("attestation-open");
    let start = boundary() - TURN_SECS / 2;
    rig.attesting(&rig.copy).open(ms(start)).await;
    let first = rig.served(&rig.copy).expect("served from the open");
    assert_eq!(rig.quotes(), 1);
    assert!(rig.dir.join(ATTESTATION_FILE).exists(), "not kept beside the seal");

    let reopened = Copy::default();
    rig.attesting(&reopened).open(ms(start + 60)).await;
    assert_eq!((rig.served(&reopened), rig.quotes()), (Some(first), 1), "a current kept one was quoted again");

    let due = Copy::default();
    rig.attesting(&due).open(ms(boundary() - LEAD)).await;
    let fresh = rig.served(&due).expect("served from the open");
    assert_eq!(rig.quotes(), 2, "a kept one due a refresh was served");
    assert_ne!(fresh, first);

    std::fs::write(rig.dir.join(ATTESTATION_FILE), b"{}").unwrap();
    let damaged = Copy::default();
    rig.attesting(&damaged).open(ms(boundary() - LEAD + 60)).await;
    assert!(rig.served(&damaged).is_some_and(|nonce| nonce != fresh), "a damaged kept one was served");
    assert_eq!(rig.quotes(), 3);

    // A kept one whose expiry was moved a turn on no longer verifies, its quote binding the expiry, and is quoted
    // afresh.
    let file = rig.dir.join(ATTESTATION_FILE);
    let mut moved: VouchRequest = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    moved.expiry += TURN_SECS;
    std::fs::write(&file, serde_json::to_vec(&moved).unwrap()).unwrap();
    let later = Copy::default();
    rig.attesting(&later).open(ms(boundary() + TURN_SECS - LEAD)).await;
    assert!(rig.served(&later).is_some_and(|nonce| nonce != moved.nonce), "a kept one with a moved expiry was served");
    assert_eq!(rig.quotes(), 4);
}

/// A kept attestation quoted later than the open, by the expiry its quote binds, as under a clock that has since
/// gone back, is not served: the open quotes afresh.
#[tokio::test]
async fn a_kept_attestation_quoted_after_the_open_is_quoted_afresh() {
    let rig = Rig::new("attestation-future");
    let quoted = boundary() - TURN_SECS / 2;
    rig.attesting(&rig.copy).open(ms(quoted)).await;
    let kept = rig.served(&rig.copy).expect("served from the open");
    let earlier = Copy::default();
    rig.attesting(&earlier).open(ms(quoted - 60)).await;
    assert_eq!(rig.quotes(), 2, "a kept one quoted after the open was served");
    assert!(rig.served(&earlier).is_some_and(|nonce| nonce != kept), "the kept one was served");
}

/// The task quotes afresh only when due, keeps serving the last through a refused quote or one that does not
/// verify, waits `RETRY_AFTER` before trying again, and serves the next quote the service answers.
#[tokio::test]
async fn a_step_quotes_when_due_and_keeps_the_last_through_a_refused_quote() {
    let rig = Rig::new("attestation-step");
    let mut attesting = rig.attesting(&rig.copy);
    let start = boundary() - TURN_SECS / 2;
    attesting.open(ms(start)).await;
    let first = rig.served(&rig.copy);
    attesting.step(ms(start + RETRY_AFTER)).await;
    assert_eq!(rig.quotes(), 1, "quoted before it was due");

    let lead = boundary() - LEAD;
    rig.set(Service::Refuses);
    attesting.step(ms(lead)).await;
    assert_eq!((rig.quotes(), rig.served(&rig.copy)), (2, first), "the refusal replaced the served attestation");
    attesting.step(ms(lead + RETRY_AFTER - 1)).await;
    assert_eq!(rig.quotes(), 2, "tried again within the retry wait");
    // A fresh quote that does not verify replaces neither the served attestation nor the kept one.
    let kept = std::fs::read(rig.dir.join(ATTESTATION_FILE)).unwrap();
    rig.set(Service::Forges);
    attesting.step(ms(lead + RETRY_AFTER)).await;
    assert_eq!((rig.quotes(), rig.served(&rig.copy)), (3, first), "a quote that does not verify was served");
    assert_eq!(std::fs::read(rig.dir.join(ATTESTATION_FILE)).unwrap(), kept, "a quote that does not verify was kept");
    rig.set(Service::Answers);
    attesting.step(ms(lead + 2 * RETRY_AFTER)).await;
    assert_eq!(rig.quotes(), 4);
    assert!(rig.served(&rig.copy).is_some_and(|nonce| Some(nonce) != first), "the fresh quote was not served");
}

/// A key service that never answers holds up neither an open, which starts the member link without an
/// attestation after `OPEN_WAIT`, the task trying again only after `RETRY_AFTER`, nor the link's answers while the
/// task's quote hangs: the link serves the last attestation throughout.
#[tokio::test(start_paused = true)]
async fn a_hanging_key_service_holds_up_no_open_and_no_answer_of_the_member_link() {
    let rig = Rig::new("attestation-hanging");
    rig.set(Service::Hangs);
    let mut attesting = rig.attesting(&rig.copy);
    let start = boundary() - TURN_SECS / 2;
    tokio::time::timeout(OPEN_WAIT * 2, attesting.open(ms(start))).await.expect("the open waited on the service");
    assert_eq!(rig.served(&rig.copy), None);

    rig.set(Service::Answers);
    attesting.step(ms(start + RETRY_AFTER - 1)).await;
    assert_eq!(rig.quotes(), 1, "tried again within the retry wait");
    attesting.step(ms(start + RETRY_AFTER)).await;
    let served = rig.served(&rig.copy).expect("served once the service answered");
    rig.set(Service::Hangs);
    let attesting = Arc::new(tokio::sync::Mutex::new(attesting));
    let stepping = attesting.clone();
    let hung = tokio::spawn(async move { stepping.lock().await.step(ms(boundary() - LEAD)).await });
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert!(!hung.is_finished(), "the quote did not hang");
    assert_eq!(rig.served(&rig.copy), Some(served), "the link's answer waited on the hanging quote");
    hung.abort();
}

/// The task beside the member link quotes at trusted time once a refresh is due, and the link serves it.
#[tokio::test(start_paused = true)]
async fn the_task_beside_the_member_link_serves_each_refresh() {
    let rig = Rig::new("attestation-task");
    let mut attesting = rig.attesting(&rig.copy);
    let lead = boundary() - LEAD;
    attesting.open(ms(lead - TURN_SECS / 2)).await;
    let first = rig.served(&rig.copy);
    let clock = Arc::new(TestClock::at(ms(lead + 5)));
    let task =
        tokio::spawn(refreshing(Arc::new(tokio::sync::Mutex::new(attesting)), crate::test_support::trusted(clock)));
    tokio::time::sleep(CHECK_EVERY * 2).await;
    assert_eq!(rig.quotes(), 2, "the task quoted no refresh");
    assert!(rig.served(&rig.copy).is_some_and(|nonce| Some(nonce) != first), "the link serves no refresh");
    task.abort();
}
