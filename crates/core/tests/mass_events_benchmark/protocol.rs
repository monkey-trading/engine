//! A protocol activation on a state at the version before it, and V74's re-key of a market's resting
//! book after its least band rate changes.

use engine_core::Engine;
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::eip712::B256;
use engine_core::event::Event;
use engine_core::listing_bounds::ListingNotice;
use engine_core::machine::{Claim, CommandInput, Continuation};
use engine_core::market::MarketSpec;
use engine_core::operator_bounds::NOTICE_MS;
use engine_core::protocol::ProtocolVersion;
use engine_core::spread_tier::SpreadTier;
use engine_core::types::MarketId;
use engine_core::witness::{Builder, honest_lists};

use crate::common::BTC;
use crate::common::launch_book::{Book, Mix, NamedCounts, build, price_command};
use crate::report::timed;
use crate::support::{accounts, finish, held, report, report_accepted, roll_to};

const NAMED: NamedCounts = NamedCounts { adders: 1, openers: 0, closeouts: 0 };
/// Tier 0's resting-order limit, and every tier's (#614 D11), which the one-market books fill.
const LIMITS: [usize; 4] = [25, 50, 100, 250];
/// Resting orders in the one-market books: tier 0's limit at 100k accounts.
const ORDERS: usize = 2_500_000;

/// `ActivateProtocol` to the latest version on a book at the version before it, which rebuilds the
/// transient indexes as every activation does, and the rebuild alone. The owner accepted this case
/// over the bar (#904): an activation is a one-off, run by the operator when the node has no price waiting.
#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
pub(crate) fn mass_activation() {
    // The version before the latest: move this with `LATEST`, so the case stays one activation.
    let before = ProtocolVersion::V112;
    assert_eq!(ProtocolVersion::LATEST, ProtocolVersion::V113, "move `before` to the version one back");
    let mix = Mix { version: before, ..Mix::proposal(accounts()) };
    let mut book = build(&mix, NAMED);
    assert_eq!(book.h.engine.protocol_version(), before);
    // A book from `V108` on records the operator's ML-DSA-65 key id, which its activation needed.
    assert!(book.h.engine.operator().is_some_and(|operator| operator.pq_key_id.is_some()));
    let (events, us) =
        timed(|| book.apply(Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST })));
    assert!(events.contains(&Event::AdminApplied), "{events:?}");
    assert_eq!(book.h.engine.protocol_version(), ProtocolVersion::LATEST);
    report_accepted("mass_activation_to_latest", us, &events, &format!("accounts={}", accounts()));
    // Recovery's rebuild of the transient indexes: a decoded copy takes them on its first command.
    let text = serde_json::to_string(&book.h.engine).expect("encoding");
    let (mut copy, decode) = timed(|| serde_json::from_str::<Engine>(&text).expect("decoding"));
    drop(text);
    let ((), restore) = timed(|| copy.restore_indexes());
    let seq = copy.last_seq().map_or(0, |seq| seq + 1);
    let ts = copy.now() + 1;
    let (events, first) = timed(|| copy.apply(&Sequenced { seq, ts, cmd: Command::Tick }).expect("a tick applies"));
    println!("MASS recovery decode_us={decode} restore_indexes_us={restore}");
    report_accepted("mass_recovery_first_command", first, &events, "");
}

/// `V113`'s activation on a launch book at `V112`: whole, then unit by unit, each count leaf written by a unit of its
/// own, and then each unit from the witness of the account it counts, to the claim the whole replay reaches. The
/// replay of each copy starts from the book's encoding, as recovery's does.
#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn mass_v113_activation_whole_unit_by_unit_and_from_witnesses() {
    let mix = Mix { version: ProtocolVersion::V112, ..Mix::proposal(accounts()) };
    let book = build(&mix, NAMED);
    let seq = book.h.engine.last_seq().map_or(0, |seq| seq + 1);
    let cmd = Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V113 });
    let sequenced = Sequenced { seq, ts: book.h.ts, cmd };
    let text = serde_json::to_string(&book.h.engine).expect("encoding");
    drop(book);
    let copy = || {
        let mut engine = serde_json::from_str::<Engine>(&text).expect("decoding");
        engine.rebuild_resting();
        engine.restore_indexes();
        engine.state_root();
        engine
    };
    let mut whole = copy();
    let (events, us) = timed(|| whole.apply(&sequenced).expect("in sequence"));
    assert!(events.contains(&Event::AdminApplied), "{events:?}");
    report_accepted("mass_v113_activation_whole", us, &events, &format!("accounts={}", accounts()));
    let root = whole.state_root();
    drop(whole);
    let (mut stepped, input) = (copy(), CommandInput::new(sequenced.clone(), None));
    let init = || Continuation::init(sequenced.seq, sequenced.ts, input.commitment(), false);
    let (mut continuation, mut units) = (init(), 0);
    let ((), us) = timed(|| {
        while continuation.halted().is_none() {
            continuation = stepped.step(continuation.clone(), &input).expect("a unit").0;
            units += 1;
        }
    });
    assert_eq!(stepped.state_root(), root, "unit by unit");
    println!("MASS v113_activation_unit_by_unit units={units} us={us}");
    drop(stepped);
    let (mut lead, mut behind) = (copy(), copy());
    let (mut ahead, mut continuation) = (init(), init());
    let ((), us) = timed(|| {
        while continuation.halted().is_none() {
            let report;
            (ahead, report) = lead.step(ahead.clone(), &input).expect("a unit");
            behind.state_root();
            let (list, keep) = honest_lists(&behind, sequenced.ts, &report.reads);
            let (_, outcome) = Builder::new(&behind)
                .prove(&continuation, &input, [list, Vec::new()], keep)
                .unwrap_or_else(|e| panic!("unit {} from its witness: {e}", continuation.units()));
            continuation = behind.step(continuation.clone(), &input).expect("a unit").0;
            let after = Claim { root: B256::from(behind.state_root()), continuation: continuation.hash() };
            assert_eq!(outcome.claim, after, "unit {} from its witness", continuation.units() - 1);
        }
    });
    assert_eq!(behind.state_root(), root, "from witnesses");
    println!("MASS v113_activation_from_witnesses units={units} us={us}");
}

/// The least share of the mid a fill in `market` pays, in tenths of a bp: its least band, or its
/// close-spread ceiling if that is lower, which is the rate V74 keys its resting limits at.
fn least_rate(book: &Book, market: MarketId) -> i64 {
    let least =
        book.h.engine.markets()[&market].spec.spread_tiers.iter().map(SpreadTier::tenth_bps).min().expect("bands");
    let ceiling = book.h.engine.close_spread_ceilings().and_then(|ceilings| ceilings.get(&market));
    ceiling.map_or(least, |bps| least.min(bps * 10))
}

/// Doubles every band of `market`, the most a notice may raise them, from seven days on, walks the clock
/// there and times the next price, which re-keys the market's resting book, then the one after. A
/// ceiling adoption or a passed vote changes the rate the re-key reads as the relisting does, so this
/// case stands for all three.
fn rekey(book: &mut Book, market: MarketId, case: &str) {
    let resting = book.h.engine.markets()[&market].resting.len();
    let rate_before = least_rate(book, market);
    let held = |book: &Book| book.h.engine.markets()[&market].resting.len();
    let bands: Vec<SpreadTier> = book.h.engine.markets()[&market]
        .spec
        .spread_tiers
        .iter()
        .map(|band| SpreadTier::tenths(band.up_to, band.tenth_bps() * 2))
        .collect();
    let effective_at = book.h.ts + NOTICE_MS;
    let notice = ListingNotice {
        spread_tiers: Some(bands),
        margin_tiers: None,
        markup_bps: None,
        weekend_margin_bps: None,
        price_rules: None,
        min_level_distance_bps: None,
        contracts: None,
        effective_at,
        guaranteed_stop: None,
    };
    let events = book.operate(AdminCommand::AnnounceListing { market, notice: notice.clone() });
    assert!(events.contains(&Event::AdminApplied), "{events:?}");
    roll_to(book, effective_at);
    // The relisting spends the notice: the new bands apply from this command, and the market's keys
    // follow at its next price.
    let spec = MarketSpec {
        spread_tiers: notice.spread_tiers.expect("bands"),
        ..book.h.engine.markets()[&market].spec.clone()
    };
    let (events, us) = timed(|| book.operate(AdminCommand::UpsertMarket(spec)));
    assert!(events.contains(&Event::AdminApplied), "{events:?}");
    assert_eq!(held(book), resting, "the relisting leaves the resting book as it was");
    assert_ne!(least_rate(book, market), rate_before, "the relisting moves the rate the re-key reads");
    let first_band = book.h.engine.markets()[&market].spec.spread_tiers[0].tenth_bps();
    let extra = format!("market={market} resting_orders={resting} first_band_tenth_bps={first_band}");
    report(&format!("mass_relist_{case}"), us, &events, &extra);
    for (first, name, mid) in [(true, "first_price", "100.0001"), (false, "second_price", "100")] {
        book.h.advance(1);
        let cmd = price_command(&book.h, market, mid, book.h.ts);
        let (events, us) = timed(|| book.apply(cmd));
        let fills = events.iter().filter(|e| matches!(e, Event::Fill(_))).count();
        assert_eq!(fills, 0, "no order is reached: {fills}");
        assert_eq!(held(book), resting, "the price leaves the resting book as it was");
        let extra = format!("market={market} resting_orders={resting} first_band_tenth_bps={first_band}");
        // The re-key on the first price after a relisting is a notice-gated exception to the bar (#904),
        // reported only; the second price is held to the guard.
        let name = format!("mass_rekey_{case}_{name}");
        if first {
            report_accepted(&name, us, &events, &extra);
        } else {
            report(&name, us, &events, &extra);
        }
    }
}

/// The busiest market of the launch book, re-keyed.
#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn mass_rekey_launch_book() {
    held("mass_rekey_launch_book", mass_rekey_launch_book_measured);
}

pub(crate) fn mass_rekey_launch_book_measured() {
    let mut book = build(&Mix::proposal(accounts()), NAMED);
    let busiest = *book.h.engine.markets().iter().max_by_key(|(_, market)| market.resting.len()).expect("markets").0;
    rekey(&mut book, busiest, "launch_book");
    finish();
}

/// A market that holds `ORDERS` resting orders, every account at one tier's limit, re-keyed. The count of
/// orders is tier 0's limit at 100k accounts; a higher limit has fewer accounts, so what the cost shows is
/// the orders, and the cost of each tier's limit at 100k accounts is its limit over 25 times this.
#[test]
#[ignore = "2.5M-order benchmark: run in an isolated CPU window"]
fn mass_rekey_at_each_tier_limit() {
    held("mass_rekey_at_each_tier_limit", mass_rekey_at_each_tier_limit_measured);
}

fn mass_rekey_at_each_tier_limit_measured() {
    let orders = std::env::var("MASS_ORDERS").ok().map_or(ORDERS, |n| n.parse().expect("a count"));
    for (tier, limit) in LIMITS.into_iter().enumerate() {
        let accounts = orders.div_ceil(limit);
        let mut tiers = vec![0; 4];
        tiers[tier] = 100;
        let mix = Mix { only: Some(BTC), tiers, resting: 100, in_band: 0, ..Mix::proposal(accounts + NAMED.adders) };
        let mut book = build(&mix, NAMED);
        let tiers = &book.h.engine.params().expect("params").volume_tiers;
        assert_eq!(tiers[tier].max_resting_orders, limit, "tier {tier}'s limit is the genesis's");
        // Each filler account rests its tier's limit, and the template account its one order.
        assert_eq!(book.orders, accounts * limit + 1, "the book holds each account's limit");
        rekey(&mut book, BTC, &format!("tier_{tier}_limit_{limit}"));
    }
    finish();
}
