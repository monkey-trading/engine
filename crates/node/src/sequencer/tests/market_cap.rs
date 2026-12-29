//! The market cap on a node's sequencer under the dev genesis with a labelled fixture of listings: the operator lists
//! markets up to 256 that are not binary strikes through signed admin commands, BTC-USD's binary ladders already
//! listed, and is refused a further market, a knock-out pair and an option series, ETH-USD's ladders list at the cap,
//! and a restart recovers the same markets and root. Run by `scripts/dev-market-cap.sh`.

use super::*;

use chrono::{TimeZone, Utc};
use engine_core::Engine;
use engine_core::command::Command;
use engine_core::eip712;
use engine_core::event::Event;
use engine_core::knock_out::{KnockOutDirection, KnockOutSpec};
use engine_core::market::{MAX_LISTED_MARKETS, MarketSpec};
use engine_core::options::{OptionKind, OptionSpec};
use engine_core::price::SourceQuote;
use k256::ecdsa::SigningKey;

use crate::admin::sign;
use crate::clock::Clock;
use crate::config::Genesis;
use crate::test_support::{dev_config_with_binaries, sequencer_config_on, sources_of};

const START: Millis = 1_792_530_000_000;
const BTC: u32 = 1;
const ETH: u32 = 2;
/// The fixture's first market id; the series the scenario lists count up from `SERIES`.
const FIXTURE: u32 = 1_000;
const SERIES: u32 = 2_000;
/// The ids of the markets refused at the cap: a further market, then a knock-out pair.
const REFUSED: u32 = 3_000;
/// The fixture lists this many markets short of the cap, which the operator then fills with option series.
const ROOM: usize = 6;

/// The dev genesis with a labelled fixture: copies of BTC-USD, each with its close-spread ceiling and no guaranteed
/// stop, up to `MAX_LISTED_MARKETS - ROOM` markets in all.
fn fixture() -> Genesis {
    let mut genesis = dev_config_with_binaries().genesis;
    let btc = genesis.markets.iter().find(|market| market.id == BTC).expect("the dev genesis lists BTC-USD").clone();
    let ceiling = genesis.close_spread_ceilings.iter().find(|c| c.market == BTC).copied().expect("BTC-USD has one");
    for n in 0..(MAX_LISTED_MARKETS - ROOM).saturating_sub(genesis.markets.len()) {
        let id = FIXTURE + u32::try_from(n).unwrap();
        genesis.markets.push(MarketSpec { id, symbol: format!("FIXTURE-{n}"), guaranteed_stop: None, ..btc.clone() });
        genesis.close_spread_ceilings.push(engine_core::close_spread::CloseSpreadCeiling { market: id, ..ceiling });
    }
    // The markets the scenario has refused at the cap carry ceilings too, so the cap is all that stops them.
    for id in [REFUSED, REFUSED + 1, REFUSED + 2] {
        genesis.close_spread_ceilings.push(engine_core::close_spread::CloseSpreadCeiling { market: id, ..ceiling });
    }
    genesis
}

fn start(dir: &Path, clock: &Arc<TestClock>, genesis: Option<&Genesis>) -> Sequencer {
    let fixture = fixture();
    let cfg = SequencerConfig {
        clock: clock.clone(),
        genesis: finished_genesis(&log_entries(dir)),
        ..sequencer_config_on(dir, watch::channel(Manifest::default()).0, &fixture)
    };
    let mut seq = Sequencer::recover(
        cfg,
        Arc::new(EnclaveKey::test_key()),
        broadcast::channel(16).0,
        mpsc::unbounded_channel().0,
    )
    .unwrap();
    if let Some(genesis) = genesis {
        seq.activate_protocol().unwrap();
        seq.genesis(genesis).unwrap();
    }
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq
}

fn operate(seq: &mut Sequencer, clock: &TestClock, command: AdminCommand) -> Vec<Event> {
    let key = SigningKey::from_slice(&[0x42; 32]).unwrap();
    let nonce = seq.engine.next_request_nonce(eip712::address(key.verifying_key()));
    let signed = sign(&key, &seq.operator, command, nonce, clock.now_ms() + 150_000);
    seq.sequence(Command::SignedAdmin(Box::new(signed))).unwrap().expect("admitted").to_vec()
}

fn price(seq: &mut Sequencer, clock: &TestClock, market: u32, mid: &str) {
    let quotes = sources_of(market)
        .map(|source| SourceQuote {
            source: source.into(),
            mid: mid.parse().unwrap(),
            ts: clock.now_ms(),
            contract: None,
        })
        .to_vec();
    seq.sequence(Command::Prices { market, quotes }).unwrap();
}

/// How many listed binary strikes settle on `underlying`.
fn strikes_on(engine: &Engine, underlying: u32) -> usize {
    engine
        .markets()
        .values()
        .filter(|market| market.spec.binary.as_ref().is_some_and(|b| b.underlying == underlying))
        .count()
}

/// Sets `underlying`'s volatility level, which has the engine list its binary ladders.
fn set_vol(seq: &mut Sequencer, clock: &TestClock, underlying: u32) {
    let level = engine_core::binary::VolChange { underlying, level_bps: 4_500 };
    let events = operate(seq, clock, AdminCommand::SetBinaryVol(level));
    assert_eq!(events.first(), Some(&Event::AdminApplied), "{events:?}");
}

/// How many listed markets are not binary strikes.
fn listed(engine: &Engine) -> usize {
    engine.markets().values().filter(|market| market.spec.binary.is_none()).count()
}

fn refused_at_the_cap(events: &[Event]) {
    assert!(
        matches!(events, [Event::AdminRejected { reason }] if reason.contains("at most 256 markets")),
        "wanted the cap's refusal: {events:?}"
    );
}

#[test]
fn dev_scenario_listings_stop_at_256_markets_that_are_not_binary_strikes_and_recover() {
    let dir = scratch_dir("market-cap");
    let clock = Arc::new(TestClock::at(START));
    let genesis = fixture();
    let mut seq = start(&dir, &clock, Some(&genesis));
    assert_eq!(listed(&seq.engine), MAX_LISTED_MARKETS - ROOM, "the fixture leaves {ROOM} places");
    price(&mut seq, &clock, BTC, "100000");

    // BTC-USD's volatility level has the engine list its binary ladders, which take no place of the 256, so the
    // series below list with strikes already listed.
    set_vol(&mut seq, &clock, BTC);
    assert!(strikes_on(&seq.engine, BTC) > 10, "{} strikes listed", strikes_on(&seq.engine, BTC));
    assert_eq!(listed(&seq.engine), MAX_LISTED_MARKETS - ROOM);

    // The operator lists option series, which need no ceiling, into the last places.
    let expiry = Utc.timestamp_millis_opt(clock.now_ms() + 30 * 86_400_000).unwrap();
    let btc = seq.engine.markets()[&BTC].spec.clone();
    let series = |id: u32, kind| MarketSpec {
        id,
        symbol: format!("BTC-USD-30D-{id}"),
        option: Some(OptionSpec {
            underlying: BTC,
            kind,
            strike: format!("{}", 90_000 + id - SERIES).parse().unwrap(),
            expiry,
        }),
        guaranteed_stop: None,
        sources: Vec::new(),
        ..btc.clone()
    };
    for n in 0..ROOM {
        let spec = series(SERIES + u32::try_from(n).unwrap(), OptionKind::Call);
        assert_eq!(operate(&mut seq, &clock, AdminCommand::UpsertMarket(spec)), [Event::AdminApplied]);
    }
    assert_eq!(listed(&seq.engine), MAX_LISTED_MARKETS);

    // A seventh series, a further market and a knock-out pair are each refused naming the cap.
    let events = operate(&mut seq, &clock, AdminCommand::UpsertMarket(series(SERIES + 100, OptionKind::Put)));
    refused_at_the_cap(&events);
    let further = MarketSpec { id: REFUSED, symbol: "FIXTURE-FURTHER".into(), guaranteed_stop: None, ..btc.clone() };
    refused_at_the_cap(&operate(&mut seq, &clock, AdminCommand::UpsertMarket(further)));
    for (id, direction) in [(REFUSED + 1, KnockOutDirection::Bull), (REFUSED + 2, KnockOutDirection::Bear)] {
        let knock_out = MarketSpec {
            id,
            symbol: format!("BTC-USD-KO-{id}"),
            margin_tiers: vec![engine_core::market::Tier { up_to: None, bps: 1 }],
            weekend_margin_bps: 0,
            knock_out: Some(KnockOutSpec { direction, underlying: BTC }),
            ..btc.clone()
        };
        refused_at_the_cap(&operate(&mut seq, &clock, AdminCommand::UpsertMarket(knock_out)));
    }
    assert_eq!(listed(&seq.engine), MAX_LISTED_MARKETS);

    // A relisting adds no market.
    assert_eq!(operate(&mut seq, &clock, AdminCommand::UpsertMarket(btc)), [Event::AdminApplied]);
    assert_eq!(listed(&seq.engine), MAX_LISTED_MARKETS);

    // At the cap, ETH-USD's volatility level has the engine list its ladders too.
    price(&mut seq, &clock, ETH, "4000");
    assert_eq!(strikes_on(&seq.engine, ETH), 0, "no ETH-USD strike is listed yet");
    set_vol(&mut seq, &clock, ETH);
    assert!(strikes_on(&seq.engine, ETH) > 10, "{} strikes listed", strikes_on(&seq.engine, ETH));
    assert_eq!(listed(&seq.engine), MAX_LISTED_MARKETS);
    let (root, markets) = (seq.engine.state_root(), seq.engine.markets().len());
    drop(seq);

    // A restart replays the log to the same markets and root.
    let mut recovered = start(&dir, &clock, None);
    assert_eq!((recovered.engine.state_root(), recovered.engine.markets().len()), (root, markets));
    assert_eq!(listed(&recovered.engine), MAX_LISTED_MARKETS);
}
