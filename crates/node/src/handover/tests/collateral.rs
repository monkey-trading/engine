//! A member's standby attestation refresh fetches its collateral afresh into the cache its take reuses, so the
//! take at the boundary after it fetches nothing, however old the cache's earlier fetch was.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::*;

#[tokio::test]
async fn a_refresh_renews_the_collateral_the_take_after_it_reuses() {
    let forging = Arc::new(Forging::new());
    let (cfg, kds) = hardware_successor(&forging).await;
    let reuse = Duration::from_secs(60);
    let cache = Arc::new(evidence::CollateralCache::new(reuse));
    let platform = Platform { launch_digest: LAUNCH_DIGEST, policy: POLICY, tcb: 0 };
    let quoting = Quoting::from(&cfg.tee);
    let fetches = || kds.attempts.load(Ordering::SeqCst);
    // An earlier fetch into the cache, as the standby side's open makes, half the reuse time before the refresh.
    evidence::prefetch(&quoting, forging.as_ref(), &platform, &cache).await.unwrap();
    let earlier = fetches();
    cache.age(reuse / 2).await;
    // The refresh ahead of the boundary, through the production quote.
    let dir = crate::test_support::scratch_dir("handover-collateral-refresh");
    let keys = Arc::new(crate::standby_key::StandbyKeys::for_test(&dir));
    let domain = crate::liveness::fake::DOMAIN.standby;
    let tee = (cfg.tee.provider, cfg.tee.processor.clone(), cfg.tee.kds_base.clone());
    let attestor: Arc<dyn crate::tee::Attestor> = forging.clone();
    let quote = crate::node::member::standby::attestation::quote(
        (keys, AccountId([0xb2; 20]), domain),
        tee,
        attestor,
        cache.clone(),
    );
    quote(crate::clock::now_ms()).await.unwrap();
    let refreshed = fetches();
    assert!(refreshed > earlier, "the refresh reused the earlier fetch");
    // The take, three quarters of the reuse time on: past the earlier fetch's reuse time, within the refresh's.
    cache.age(reuse * 3 / 4).await;
    evidence::prefetch(&quoting, forging.as_ref(), &platform, &cache).await.unwrap();
    assert_eq!(fetches(), refreshed, "the take fetched again");
}

/// Held collateral whose revocation list lapses within the margin is fetched again rather than reused, however
/// recent its fetch, while one whose list is current is reused; an exchange's pinned copy reuses it whatever.
#[tokio::test]
async fn collateral_whose_list_is_lapsing_is_fetched_again() {
    use engine_verify::fixtures::{CrlEnd, crl_signed};
    let chain = test_chain(CHIP, REPORTED_TCB);
    let json = |to: CrlEnd| {
        String::from_utf8(collateral_of(&chain, &crl_signed(&chain, &[], (2024, 1, 1), to, None)).to_json()).unwrap()
    };
    let (lapsing, current) = (json(CrlEnd::SecondsFromNow(60)), json(CrlEnd::Date((2049, 1, 1))));
    let cache = evidence::CollateralCache::new(Duration::from_secs(60));
    let tcb = REPORTED_TCB;
    assert_eq!(cache.json(CHIP, tcb, || async { Ok(lapsing.clone()) }).await.unwrap(), lapsing);
    let fetched = cache.json(CHIP, tcb, || async { Ok(current.clone()) }).await.unwrap();
    assert_eq!(fetched, current, "a lapsing list was reused");
    let reused = cache.json(CHIP, tcb, || async { anyhow::bail!("fetched again") }).await.unwrap();
    assert_eq!(reused, current, "a current list was fetched again");
    // One exchange's pinned copy fetches nothing after its challenge, even for a lapsing list.
    let held = evidence::CollateralCache::new(Duration::from_secs(60));
    held.json(CHIP, tcb, || async { Ok(lapsing.clone()) }).await.unwrap();
    let pinned = held.pinned().await;
    let read = pinned.json(CHIP, tcb, || async { anyhow::bail!("fetched after the challenge") }).await.unwrap();
    assert_eq!(read, lapsing, "the pinned copy fetched again");
}
