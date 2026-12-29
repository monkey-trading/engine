//! The margin and solvency dev scenario on the dev genesis, and a genesis with no house capital
//! that trades and alerts on a house deficit.

use super::*;
use crate::sequencer::fixture_tests::replay_trusted as replay;
use std::io::Write;
use std::sync::Mutex;
use std::time::Duration;

use crate::log::Manifest;
use engine_core::command::{OrderKind, OrderRequest};
use engine_core::event::Reject;
use engine_core::price::{PriceError, SourceQuote};
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{MarketId, Side};
use tracing_subscriber::fmt::MakeWriter;

use crate::clock::test_clock::TestClock;
use crate::config::Genesis;
use crate::test_support::{access, dev_config, log_entries, sample_around, scratch_dir, sequencer_config, sources_of};

pub(super) const BTC: MarketId = 1;
const ETH: MarketId = 2;
/// Tue 20 Oct 2026 10:00 New York.
const START: Millis = 1_792_504_800_000;

/// The feature's dev scenario, on the committed dev genesis under the latest protocol version:
/// financing at the rollover takes a position held just above the close-out level below it and
/// closes it out; then, with ETH's quotes stale, a withdrawal is limited to the free cash at ETH's
/// last mark, and ETH allows no dealing. The log then replays.
#[test]
fn dev_scenario_financing_closes_out_and_a_stale_market_counts_at_its_last_mark() {
    let genesis = dev_config().genesis;
    let rollover = genesis.params.rollover.next_after(START);
    let clock = Arc::new(TestClock::at(rollover - 600_000));
    let now = || clock.now_ms();
    // Moves the clock to `ts` and takes a trusted time sample there.
    let move_to = |seq: &mut Sequencer, ts: Millis| {
        clock.advance(Duration::from_millis((ts - clock.now_ms()) as u64));
        seq.trust(sample_around(clock.as_ref())).unwrap();
    };

    let dir = scratch_dir("margin-dev-scenario");
    let (mut seq, _withdrawals) = recover_at(&dir, clock.clone(), &genesis);
    seq.activate_protocol().unwrap();
    seq.genesis(&genesis).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();

    // 0.1 BTC bought at 100,000 pays BTC's 2bp first band, filling at 100,020; marked at 94,760, it
    // leaves equity 48 against a close-out level of 47.38.
    fund(&mut seq, 1, 574, "dep-1");
    sequenced(&mut seq, prices(BTC, "100000", now()));
    market_order(&mut seq, 1, BTC, Side::Buy, "0.1", "100000");
    sequenced(&mut seq, prices(BTC, "94760", now()));
    // Across the 22:00 London rollover, a day's financing at 900bps a year on 9,476 is 2.336547946,
    // rounded up.
    move_to(&mut seq, rollover - 500);
    sequenced(&mut seq, prices(BTC, "94760", now()));
    move_to(&mut seq, rollover + 100);
    let events = sequenced(&mut seq, Command::Tick);
    let financing = Fixed::from_raw(2_336_547_946);
    // From `V80` the rollover logs its aggregate, and its row is the command's derived output.
    assert!(events.iter().any(|e| matches!(e, Event::FinancingApplied { positions: 1, .. })), "{events:?}");
    let at = seq.engine.last_seq().expect("the rollover's command");
    let rows = seq.derived.borrow().get(at).map(|derived| derived.rows.financing.clone());
    let row = engine_core::financing::FinancingRow { account: access::account(1), market: BTC, amount: financing };
    assert_eq!(rows, Some(vec![row]));
    let equity = fixed("48") - financing;
    assert!(
        events.contains(&Event::CloseOut { account: access::account(1), equity, margin: fixed("94.76") }),
        "{events:?}"
    );
    assert!(events.iter().any(|e| matches!(e, Event::Fill(fill) if fill.liquidation && fill.qty == fixed("0.1"))));

    // ETH bought at 4,000 pays ETH's 3bp first band, filling at 4,001.2; marked at 3,780, it is then
    // left without quotes past its 1s age limit.
    fund(&mut seq, 8, 1000, "dep-2");
    sequenced(&mut seq, prices(ETH, "4000", now()));
    market_order(&mut seq, 8, ETH, Side::Buy, "1", "4000");
    sequenced(&mut seq, prices(ETH, "3780", now()));
    move_to(&mut seq, rollover + 1_200);
    sequenced(&mut seq, prices(BTC, "94760", now()));
    // Equity 778.8 against 37.8 of margin at the last mark leaves 741 free; past whole-USDC dust, a
    // request above it is refused.
    let events = withdrawal(&mut seq, 8, "741.000001");
    let refused = Reject::InsufficientFunds { available: fixed("741") };
    assert!(matches!(&events[..], [Event::WithdrawalRejected { reason, .. }] if *reason == refused), "{events:?}");
    let events = withdrawal(&mut seq, 8, "741");
    assert!(
        events.contains(&Event::WithdrawalApproved {
            account: crate::test_support::access::account(8),
            amount: fixed("741"),
            nonce: 1
        }),
        "{events:?}"
    );
    let events = market_order(&mut seq, 8, ETH, Side::Sell, "1", "3780");
    let stale = Reject::NoPrice { error: PriceError::Stale { fresh: 0, needed: 2 } };
    assert!(matches!(&events[..], [Event::OrderRejected { reason, .. }] if *reason == stale), "{events:?}");

    seq.flush().unwrap();
    drop(seq);
    let replayed = replay(&log_entries(&dir)).unwrap();
    assert_eq!(replayed.engine.protocol_version(), ProtocolVersion::LATEST);
}

/// The dev genesis with no house capital boots and completes once; an opening trade fills within
/// BTC's floor at zero NAV; and house NAV falling below zero alerts, holds the alert back when NAV
/// crosses zero again within the window, and alerts again when a restart finds the log in deficit.
#[test]
fn a_house_with_no_capital_opens_trading_and_alerts_on_a_deficit() {
    let clock = Arc::new(TestClock::at(START));
    let mut genesis = dev_config().genesis;
    genesis.house_capital = Fixed::ZERO;
    let dir = scratch_dir("zero-capital-house");
    let (mut seq, _withdrawals) = recover_at(&dir, clock.clone(), &genesis);
    seq.activate_protocol().unwrap();
    seq.genesis(&genesis).unwrap();
    seq.trust(sample_around(clock.as_ref())).unwrap();
    assert!(!seq.needs_genesis());
    assert_eq!(seq.engine.house_nav(), Fixed::ZERO);

    fund(&mut seq, 1, 100_000, "dep-1");
    sequenced(&mut seq, prices(BTC, "100000", START));
    // 200,000 of BTC fits its 300,000 floor.
    let events = market_order(&mut seq, 1, BTC, Side::Buy, "2", "100000");
    assert!(events.iter().any(|e| matches!(e, Event::Fill(_))), "{events:?}");

    // At 110,000 the house owes the trader 20,000; 111,000 deepens the deficit, 99,000 ends it, and
    // 110,000 opens another within the same minute, which the throttle holds back.
    let ((), logs) = captured(|| {
        for mid in ["110000", "111000", "99000", "110000"] {
            sequenced(&mut seq, prices(BTC, mid, START));
        }
    });
    assert_eq!(logs.matches(r#"alert="house_deficit""#).count(), 1, "{logs}");
    assert!(logs.contains("(0 more since the last alert)"), "{logs}");
    seq.flush().unwrap();
    drop(seq);

    let ((seq, _withdrawals), logs) = captured(|| recover_at(&dir, clock.clone(), &genesis));
    assert!(!seq.needs_genesis());
    assert_eq!(logs.matches(r#"alert="house_deficit""#).count(), 1, "{logs}");
}

// ── Helpers ──

/// A sequencer recovered from the log in `dir` under `genesis`, stamping commands with `clock`, and
/// what custody would receive from it.
fn recover_at(
    dir: &Path,
    clock: Arc<TestClock>,
    genesis: &Genesis,
) -> (Sequencer, mpsc::UnboundedReceiver<SignedWithdrawal>) {
    let (stream, _) = broadcast::channel(16);
    let (withdrawals_tx, withdrawals) = mpsc::unbounded_channel();
    let (manifest, _) = watch::channel(Manifest::default());
    let cfg = SequencerConfig {
        clock,
        genesis: genesis_commands(genesis),
        access_policy: Some(access::policy()),
        ..sequencer_config(dir, manifest)
    };
    (Sequencer::recover(cfg, Arc::new(EnclaveKey::test_key()), stream, withdrawals_tx).unwrap(), withdrawals)
}

/// The events `cmd` produced; panics if trusted time refused its stamp.
pub(super) fn sequenced(seq: &mut Sequencer, cmd: Command) -> Vec<Event> {
    seq.sequence(cmd).unwrap().expect("trusted time admits the stamp").to_vec()
}

/// What `f` returns, and the log lines it wrote.
pub(super) fn captured<T>(f: impl FnOnce() -> T) -> (T, String) {
    let lines = Lines::default();
    let subscriber = tracing_subscriber::fmt().with_writer(lines.clone()).with_ansi(false).finish();
    let out = tracing::subscriber::with_default(subscriber, f);
    let text = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
    (out, text)
}

/// A log sink the test reads back.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl Write for Lines {
    /// Appends to the buffer.
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    /// Nothing is buffered.
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Lines {
    type Writer = Lines;

    /// A handle onto the same buffer.
    fn make_writer(&'a self) -> Lines {
        self.clone()
    }
}

/// Parses a decimal.
fn fixed(s: &str) -> Fixed {
    s.parse().unwrap()
}

/// Two venues quoting `mid` for `market`, stamped `ts`.
pub(super) fn prices(market: MarketId, mid: &str, ts: Millis) -> Command {
    let quotes =
        sources_of(market).map(|source| SourceQuote { source: source.into(), mid: fixed(mid), ts, contract: None });
    Command::Prices { market, quotes: quotes.to_vec() }
}

/// A signed, screened market order under the current protocol.
pub(super) fn market_order(
    seq: &mut Sequencer,
    seed: u8,
    market: MarketId,
    side: Side,
    qty: &str,
    quoted: &str,
) -> Vec<Event> {
    let request = OrderRequest {
        account: access::account(seed),
        client_id: 1,
        market,
        side,
        qty: fixed(qty),
        kind: OrderKind::Market { quoted: fixed(quoted), max_slippage_bps: None },
        reduce_only: false,
        auth: None,
        take_profit: None,
        stop_loss: None,
        trail_bps: None,
        guaranteed_stop: false,
    };
    let cmd = access::order(&seq.engine, seed, request);
    sequenced(seq, cmd)
}

/// A signed, screened withdrawal of `amount`.
pub(super) fn withdrawal(seq: &mut Sequencer, seed: u8, amount: &str) -> Vec<Event> {
    let cmd = access::withdrawal(&seq.engine, seed, fixed(amount), true);
    sequenced(seq, cmd)
}

/// Declares eligibility before the scenario's first credited deposit.
pub(super) fn fund(seq: &mut Sequencer, seed: u8, amount: i64, reference: &str) {
    let declaration = access::declaration(&seq.engine, seed);
    assert!(matches!(sequenced(seq, declaration).as_slice(), [Event::EligibilityAttested { .. }]));
    let account = access::account(seed);
    let amount = Fixed::from_int(amount);
    let cmd = access::funding(&seq.engine, Some(account), Some(account), amount, reference);
    assert_eq!(sequenced(seq, cmd), [Event::Deposited { account, amount }]);
}
