//! The report against logs written from the engine's own commands: fills before and after publication in both
//! directions, each horizon's markout against its hand-computed value, a market that cannot deal at a horizon, a
//! horizon the log ends before, the sources a log is read from, and what the file does not carry.

use engine_core::command::{AdminCommand, Command};
use engine_core::event::Event;
use engine_core::price::SourceQuote;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::{AccountId, Side};
use engine_core::{Engine, Fixed};
use serde_json::{Value, json};

use super::support::*;
use super::*;
use crate::test_support::scratch_dir;

#[test]
fn fills_in_a_legs_market_and_direction_are_split_at_publication() {
    let path = flow().write("flow-report-legs");
    let report = report(&path, &["BTC-USD:buy", "BTC-USD:sell", "ETH-USD:buy", "ETH-USD:sell"]);
    let legs = report["legs"].as_array().unwrap();
    let counts: Vec<(Value, Value, Value, Value)> = legs
        .iter()
        .map(|l| {
            (
                l["market"].clone(),
                l["side"].clone(),
                l["baseline"]["fill_count"].clone(),
                l["after"]["fill_count"].clone(),
            )
        })
        .collect();
    assert_eq!(
        counts,
        [
            (json!("BTC-USD"), json!("buy"), json!(1), json!(1)),
            (json!("BTC-USD"), json!("sell"), json!(0), json!(2)),
            (json!("ETH-USD"), json!("buy"), json!(0), json!(1)),
            (json!("ETH-USD"), json!("sell"), json!(0), json!(0)),
        ]
    );
    assert_eq!(legs[0]["after"]["qty"], "1");
    assert_eq!(legs[1]["after"]["qty"], "1.5");
    assert_eq!(legs[0]["baseline"]["from_ms"], P - 24 * HOUR);
    assert_eq!(legs[0]["baseline"]["to_ms"], P);
    assert_eq!(legs[0]["after"]["to_ms"], P + 24 * HOUR);
    assert_eq!(report["published_ms"], P);
}

#[test]
fn a_fill_is_marked_against_the_index_at_each_horizon() {
    let path = flow().write("flow-report-horizons");
    let report = report(&path, &["BTC-USD:buy", "BTC-USD:sell", "ETH-USD:buy"]);
    let fill = |leg: usize, at: usize| &report["legs"][leg]["after"]["fills"][at];
    // A long marks up with the index: +10 bps at 100100, -10 at 99900, +100 at 101000.
    assert_eq!(markouts(fill(0, 0)), bps(["10", "-10", "100"]));
    // A short marks the other way, and the close of a long, a sell, as a sell.
    assert_eq!(markouts(fill(1, 0)), bps(["-10", "10", "-100"]));
    assert_eq!(markouts(fill(1, 1)), bps(["0", "0", "-100"]));
    assert_eq!(markouts(fill(2, 0)), bps(["100", "0", "-100"]));
    // The baseline's fill is marked the same way at 5 s. Its 1 h and 1 d horizons end after publication, which the
    // piece's effect would reach, so they are set aside.
    let baseline = &report["legs"][0]["baseline"]["markout_bps"];
    assert_eq!(baseline["5s"]["mean_bps"], "10");
    assert_eq!(baseline["5s"]["marked"], 1);
    for horizon in ["1h", "1d"] {
        assert_eq!(baseline[horizon]["overlaps_publication"], 1);
        assert_eq!(
            (baseline[horizon]["marked"].clone(), baseline[horizon]["mean_bps"].clone()),
            (json!(0), Value::Null)
        );
    }
}

#[test]
fn a_summary_averages_the_marked_fills_plain_and_by_notional() {
    let path = flow().write("flow-report-summary");
    let report = report(&path, &["BTC-USD:sell"]);
    let summary = &report["legs"][0]["after"]["markout_bps"];
    // At 5 s the short marks -10 and the partial close 0: a mean of -5, and -10 x 2/3 weighted by notional.
    assert_eq!(summary["5s"]["mean_bps"], "-5");
    assert!(summary["5s"]["weighted_mean_bps"].as_str().unwrap().starts_with("-6.66666"), "{summary}");
    assert_eq!(summary["1h"]["mean_bps"], "5");
    assert_eq!(summary["1d"]["mean_bps"], "-100");
    assert_eq!(summary["1d"]["weighted_mean_bps"], "-100");
    assert_eq!((summary["1d"]["marked"].as_u64(), summary["1d"]["market_closed"].as_u64()), (Some(2), Some(0)));
    // No fill before publication, so no mean.
    assert_eq!(report["legs"][0]["baseline"]["markout_bps"]["5s"]["mean_bps"], Value::Null);
}

#[test]
fn a_fill_says_whether_it_grew_the_position() {
    let path = flow().write("flow-report-increases");
    let report = report(&path, &["BTC-USD:sell"]);
    let fills = report["legs"][0]["after"]["fills"].as_array().unwrap();
    assert_eq!((fills[0]["increases"].clone(), fills[1]["increases"].clone()), (json!(true), json!(false)));
}

#[test]
fn a_market_that_cannot_deal_at_a_horizon_has_no_markout_for_it() {
    let mut s = Session::new();
    let fill = P + 60 * SECOND;
    s.trade(BTC, fill, A, Side::Buy, "1", 100_000);
    s.price(BTC, fill + 5 * SECOND, 100_100);
    // Nothing prices the market for an hour: its quotes have aged out when the horizon passes.
    s.apply(fill + HOUR, Command::Tick);
    s.price(BTC, fill + DAY, 101_000);
    let report = report(&s.write("flow-report-closed"), &["BTC-USD:buy"]);
    let row = &report["legs"][0]["after"]["fills"][0];
    assert_eq!(markouts(row), bps(["10", "market_closed", "100"]));
    let summary = &report["legs"][0]["after"]["markout_bps"]["1h"];
    assert_eq!((summary["marked"].as_u64(), summary["market_closed"].as_u64()), (Some(0), Some(1)));
    assert_eq!(summary["mean_bps"], Value::Null);
}

#[test]
fn a_horizon_the_log_ends_before_is_pending() {
    let mut s = Session::new();
    let fill = P + 60 * SECOND;
    s.trade(BTC, fill, A, Side::Buy, "1", 100_000);
    s.price(BTC, fill + 5 * SECOND, 100_100);
    s.apply(fill + HOUR - 1, Command::Tick);
    let report = report(&s.write("flow-report-pending"), &["BTC-USD:buy"]);
    let row = &report["legs"][0]["after"]["fills"][0];
    assert_eq!(markouts(row), bps(["10", "horizon_pending", "horizon_pending"]));
    assert_eq!(report["legs"][0]["after"]["complete"], false);
    assert_eq!(report["legs"][0]["baseline"]["complete"], false, "the log starts after the baseline does");
}

#[test]
fn the_publication_time_belongs_to_the_fills_after_it() {
    let mut s = Session::new();
    s.trade(BTC, P - 1, A, Side::Buy, "1", 100_000);
    s.trade(BTC, P, A, Side::Buy, "1", 100_000);
    let report = report(&s.write("flow-report-edge"), &["BTC-USD:buy"]);
    let leg = &report["legs"][0];
    assert_eq!((leg["baseline"]["fill_count"].clone(), leg["after"]["fill_count"].clone()), (json!(1), json!(1)));
    assert_eq!(leg["after"]["fills"][0]["ts_ms"], P);
}

#[test]
fn a_market_may_be_named_by_its_id() {
    let path = flow().write("flow-report-id");
    let by_id = report(&path, &["1:buy"]);
    assert_eq!(by_id["legs"][0]["market"], "BTC-USD");
    assert_eq!(by_id["legs"][0]["after"]["fill_count"], 1);
}

#[test]
fn the_report_names_no_account_and_nothing_about_a_reader() {
    let path = flow().write("flow-report-private");
    let report = report(&path, &["BTC-USD:buy", "BTC-USD:sell"]);
    let text = report.to_string().to_lowercase();
    for account in [A, B] {
        assert!(!text.contains(&hex::encode(account.0)), "an account's address is in the report");
    }
    assert!(!text.contains("account") && !text.contains("order_id") && !text.contains("client"), "{text}");
    let row = report["legs"][0]["after"]["fills"][0].as_object().unwrap();
    let mut keys: Vec<&str> = row.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["increases", "index", "markout_bps", "price", "qty", "ts_ms"]);
}

#[test]
fn a_leg_names_a_market_and_a_direction() {
    assert_eq!(leg("BTC-USD:buy"), Leg { market: MarketRef::Symbol("BTC-USD".into()), side: Side::Buy });
    assert_eq!(leg("BTC-USD:short"), Leg { market: MarketRef::Symbol("BTC-USD".into()), side: Side::Sell });
    assert_eq!(leg("12:long"), Leg { market: MarketRef::Id(12), side: Side::Buy });
    for bad in ["BTC-USD", ":buy", "BTC-USD:up", "BTC-USD:"] {
        assert!(bad.parse::<Leg>().is_err(), "{bad}");
    }
}

#[test]
fn the_publication_time_is_rfc_3339_or_unix_milliseconds() {
    assert_eq!(parse_published("1792512000000").unwrap(), 1_792_512_000_000);
    assert_eq!(parse_published("2026-10-20T16:00:00Z").unwrap(), 1_792_512_000_000);
    assert_eq!(parse_published("2026-10-20T17:00:00+01:00").unwrap(), 1_792_512_000_000);
    assert!(parse_published("yesterday").is_err());
}

#[test]
fn a_leg_whose_market_the_log_never_lists_or_names_twice_is_refused() {
    let path = flow().write("flow-report-refused");
    let window = Window::new(P, NonZeroU32::new(24).unwrap()).unwrap();
    let refused = |legs: &[&str]| {
        let legs: Vec<Leg> = legs.iter().map(|arg| leg(arg)).collect();
        format!("{:#}", build(&path, &legs, window).expect_err("refused"))
    };
    assert!(refused(&["NOPE-USD:buy"]).contains("lists no market"), "unlisted");
    // The same market by symbol and by id, in the same direction.
    assert!(refused(&["BTC-USD:buy", "BTC-USD:long"]).contains("named twice"), "twice");
    assert!(refused(&["BTC-USD:buy", "1:buy"]).contains("named twice"), "by symbol and by id");
}

#[test]
fn a_log_that_covers_the_window_is_complete() {
    let path = flow().write("flow-report-complete");
    let report = report_in(&path, &["BTC-USD:buy"], 1);
    let leg = &report["legs"][0];
    assert_eq!((leg["baseline"]["complete"].clone(), leg["after"]["complete"].clone()), (json!(true), json!(true)));
}

#[test]
fn a_horizon_is_marked_at_the_first_command_at_or_after_it() {
    let mut s = Session::new();
    let fill = P + 60 * SECOND;
    s.trade(BTC, fill, A, Side::Buy, "1", 100_000);
    // The index is 100100 at the first command past 5 s and 100300 at the next: the score takes the first.
    s.price(BTC, fill + 5_800, 100_100);
    s.price(BTC, fill + 6_200, 100_300);
    let report = report(&s.write("flow-report-first-command"), &["BTC-USD:buy"]);
    assert_eq!(markouts(&report["legs"][0]["after"]["fills"][0])[0], "10");
}

#[test]
fn a_market_without_an_index_is_waited_on_for_the_toxicity_horizon() {
    let mut marked = [String::new(), String::new()];
    for (at, within) in [(5_000, 0), (5_001, 1)] {
        let mut s = Session::new();
        let fill = P + 60 * SECOND;
        s.trade(BTC, fill, A, Side::Buy, "1", 100_000);
        // No quote holds when the horizon passes, and the next price comes `5_000 + at` ms after the fill.
        s.apply(fill + 5_000, Command::Tick);
        s.price(BTC, fill + 5_000 + at, 100_100);
        let report = report(&s.write("flow-report-waiting"), &["BTC-USD:buy"]);
        marked[within] = markouts(&report["legs"][0]["after"]["fills"][0])[0].clone();
    }
    // At the horizon's own length past it the price still marks the fill; a millisecond later it does not.
    assert_eq!(marked, ["10", "market_closed"]);
}

/// A buy at 5001 ms before publication, whose 5 s horizon is due 1 ms before it, then `next`'s commands.
fn baseline_5s(name: &str, next: impl FnOnce(&mut Session, Millis)) -> Value {
    let mut s = Session::new();
    let fill = P - 5_001;
    s.trade(BTC, fill, A, Side::Buy, "1", 100_000);
    next(&mut s, fill);
    let report = report(&s.write(name), &["BTC-USD:buy"]);
    report["legs"][0]["baseline"]["markout_bps"]["5s"].clone()
}

#[test]
fn a_baseline_horizon_settled_before_publication_is_marked() {
    let summary = baseline_5s("flow-report-settled-before", |s, _| {
        s.price(BTC, P - 1, 100_100);
        // The log must reach publication.
        s.apply(P, Command::Tick);
    });
    assert_eq!((summary["marked"].clone(), summary["mean_bps"].clone()), (json!(1), json!("10")));
    assert_eq!(summary["overlaps_publication"], 0);
}

#[test]
fn a_baseline_horizon_settled_at_or_after_publication_is_set_aside() {
    // The first command past the horizon is the publication's own time, or after it.
    for (name, at) in [("flow-report-settled-at", P), ("flow-report-settled-after", P + 1)] {
        let summary = baseline_5s(name, |s, _| s.price(BTC, at, 100_100));
        assert_eq!((summary["marked"].clone(), summary["mean_bps"].clone()), (json!(0), Value::Null), "{at}");
        assert_eq!(summary["overlaps_publication"], 1, "{at}");
    }
}

#[test]
fn a_baseline_horizon_waited_on_across_publication_is_set_aside() {
    // No quote holds when the horizon falls due, 1 ms before publication, and the price that settles it comes after.
    for (name, price_at) in [("flow-report-wait-marks", P + 1_000), ("flow-report-wait-closed", P + 6_000)] {
        let summary = baseline_5s(name, |s, fill| {
            s.apply(fill + 5_000, Command::Tick);
            s.price(BTC, price_at, 100_100);
        });
        assert_eq!((summary["marked"].clone(), summary["market_closed"].clone()), (json!(0), json!(0)), "{name}");
        assert_eq!(summary["overlaps_publication"], 1, "{name}");
    }
}

/// A log of ETH-USD, a market whose symbol is `ETH-USD` until `rename` and `ETH2-USD` from it: A buys a unit half
/// an hour before publication and B one a minute after it, with the index set at each horizon.
fn renamed(name: &str, rename: Millis) -> PathBuf {
    use Step::{Price, Rename, Trade};
    let mut s = Session::new();
    let (before, after) = (P - 1_800 * SECOND, P + 60 * SECOND);
    let steps = vec![
        (T0 + SECOND, Price(ETH, 2_000)),
        (before, Trade(ETH, A, Side::Buy, "1", 2_000)),
        (before + 5 * SECOND, Price(ETH, 2_010)),
        (before + HOUR, Price(ETH, 2_020)),
        (after, Trade(ETH, B, Side::Buy, "1", 2_000)),
        (after + 5 * SECOND, Price(ETH, 2_020)),
        (after + HOUR, Price(ETH, 1_980)),
        (rename, Rename(ETH, "ETH2-USD")),
    ];
    apply_steps(&mut s, steps);
    s.write(name)
}

#[test]
fn a_leg_named_by_symbol_reads_the_fills_from_before_a_rename() {
    // Renamed before publication: the piece names the market by the symbol it had then.
    let path = renamed("flow-report-renamed-before", P - 600 * SECOND);
    let (by_symbol, by_id) = (report(&path, &["ETH2-USD:buy"]), report(&path, &["2:buy"]));
    assert_eq!(by_symbol, by_id);
    let leg = &by_symbol["legs"][0];
    assert_eq!((leg["market"].clone(), leg["market_id"].clone()), (json!("ETH2-USD"), json!(2)));
    assert_eq!((leg["baseline"]["fill_count"].clone(), leg["after"]["fill_count"].clone()), (json!(1), json!(1)));
}

#[test]
fn a_symbol_names_the_market_listed_under_it_at_publication() {
    // Renamed after publication: ETH-USD still names the market, and is how the report labels it.
    let path = renamed("flow-report-renamed-after", P + 30 * 60 * SECOND);
    let (by_symbol, by_id) = (report(&path, &["ETH-USD:buy"]), report(&path, &["2:buy"]));
    assert_eq!(by_symbol, by_id);
    assert_eq!(by_symbol["legs"][0]["market"], "ETH-USD");
    assert_eq!(by_symbol["legs"][0]["baseline"]["fill_count"], 1);
    // The symbol it has only afterwards names nothing at publication.
    let window = Window::new(P, NonZeroU32::new(24).unwrap()).unwrap();
    let error = build(&path, &[leg("ETH2-USD:buy")], window).expect_err("refused");
    assert!(format!("{error:#}").contains("lists no market ETH2-USD when the piece was published"), "{error:#}");
}

#[test]
fn a_reversal_grows_the_position_and_a_close_does_not() {
    let mut s = Session::new();
    let t = P + 60 * SECOND;
    s.trade(BTC, t, A, Side::Buy, "1", 100_000);
    // Sells 2 of a 1 BTC long, which ends 1 short: the fill opens exposure.
    s.trade(BTC, t + SECOND, A, Side::Sell, "2", 100_000);
    // Buys 1 of a 1 BTC short, which closes it.
    s.trade(BTC, t + 2 * SECOND, A, Side::Buy, "1", 100_000);
    let report = report(&s.write("flow-report-reversal"), &["BTC-USD:buy", "BTC-USD:sell"]);
    let flags = |leg: usize| -> Vec<Value> {
        let rows = report["legs"][leg]["after"]["fills"].as_array().unwrap();
        rows.iter().map(|row| row["increases"].clone()).collect()
    };
    assert_eq!(flags(0), [json!(true), json!(false)]);
    assert_eq!(flags(1), [json!(true)]);
}

#[test]
fn a_close_out_is_counted_and_left_out_of_the_fills() {
    let mut s = Session::new();
    let c = AccountId([9; 20]);
    s.apply(T0, Command::Deposit { account: c, amount: Fixed::from_int(100_000), chain_ref: "dep-c".into() });
    let t = P + 60 * SECOND;
    s.trade(BTC, t, c, Side::Buy, "9", 100_000);
    // The index falls far enough to close the account out at the level the dev genesis sets.
    let mut events = Vec::new();
    for (after, mid) in [(1, 90_000), (2, 80_000), (3, 70_000)] {
        let (mid, ts) = (Fixed::from_int(mid), t + after * SECOND);
        let quotes = ["a", "b"].map(|source| SourceQuote { source: source.into(), mid, ts, contract: None }).to_vec();
        events.extend(s.apply(ts, Command::Prices { market: BTC, quotes }));
    }
    assert!(events.iter().any(|e| matches!(e, Event::Fill(f) if f.liquidation)), "{events:?}");
    let report = report(&s.write("flow-report-closeout"), &["BTC-USD:sell"]);
    let after = &report["legs"][0]["after"];
    assert_eq!((after["fill_count"].clone(), after["close_outs_excluded"].clone()), (json!(0), json!(1)), "{after}");
    assert_eq!(after["fills"], json!([]));
}

#[test]
fn a_split_rescales_the_base_of_a_fill_still_to_settle() {
    // The engine's own splits need a session calendar; this feeds the collector the event a split logs, between
    // a fill and its horizon: units at 100000 become 2 for 1, so the index at 5 s of 50050 is +10 bps.
    let mut s = Session::new();
    let t = P + 60 * SECOND;
    s.trade(BTC, t, A, Side::Buy, "1", 100_000);
    s.price(BTC, t + 5 * SECOND, 50_050);
    let legs = [leg("1:buy")];
    let window = Window::new(P, NonZeroU32::new(24).unwrap()).unwrap();
    let mut collector = collect::Collector::new(&legs, window).unwrap();
    let mut engine = Engine::new();
    let split = Event::CorporateSplit { id: "two".into(), market: BTC, new_units: 2, old_units: 1 };
    for sequenced in &s.log {
        let mut events = engine.apply(sequenced).unwrap();
        if sequenced.ts == t + 5 * SECOND {
            // The mark the command sets is the post-split index, 50050.
            events.push(split.clone());
        }
        collector.observe(&engine, sequenced, &events).unwrap();
    }
    let report = serde_json::to_value(collector.finish(&engine).unwrap()).unwrap();
    // The base 100000 is 50000 in the new units, so 50050 is +10 bps; unscaled it would read -4995, clamped to -1000.
    let row = &report["legs"][0]["after"]["fills"][0];
    assert_eq!(markouts(row)[0], "10", "{row}");
}

#[test]
fn a_publication_outside_the_log_is_refused() {
    let path = flow().write("flow-report-outside");
    let legs = [leg("BTC-USD:buy")];
    for published in [T0 - 1, T0 + 10 * DAY] {
        let window = Window::new(published, NonZeroU32::new(24).unwrap()).unwrap();
        let refused = format!("{:#}", build(&path, &legs, window).expect_err("refused"));
        assert!(refused.contains("does not hold the publication time"), "{refused}");
    }
}

#[test]
fn a_command_that_marks_no_fill_settles_no_horizon() {
    let mut s = Session::new();
    let fill = P + 60 * SECOND;
    s.trade(BTC, fill, A, Side::Buy, "1", 100_000);
    s.price(BTC, fill + 4_500, 100_000);
    // An activation returns before the markout pass, with the quotes still fresh at the horizon.
    s.apply(fill + 5_000, Command::Admin(AdminCommand::ActivateProtocol { version: ProtocolVersion::V24 }));
    assert!(!s.engine.markouts_processed());
    s.price(BTC, fill + 5_800, 100_100);
    assert!(s.engine.markouts_processed());
    let report = report(&s.write("flow-report-activation"), &["BTC-USD:buy"]);
    assert_eq!(markouts(&report["legs"][0]["after"]["fills"][0])[0], "10");
}

#[test]
fn an_existing_output_is_refused_before_the_log_is_read() {
    let dir = scratch_dir("flow-report-out");
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("report.json");
    std::fs::write(&out, "kept").unwrap();
    let args = FlowReportArgs {
        log: PublishedLog::Path(dir.join("no-such-log")),
        published: P,
        legs: vec![leg("BTC-USD:buy")],
        window_hours: NonZeroU32::new(24).unwrap(),
        out: Some(out.clone()),
        archive_config: None,
    };
    let refused = format!("{:#}", super::run(args).expect_err("refused"));
    assert!(refused.contains("must not exist yet"), "{refused}");
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "kept");
}

#[test]
fn a_failed_report_leaves_no_output() {
    let dir = scratch_dir("flow-report-failed");
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("report.json");
    let args = FlowReportArgs {
        log: PublishedLog::Path(dir.join("no-such-log")),
        published: P,
        legs: vec![leg("BTC-USD:buy")],
        window_hours: NonZeroU32::new(24).unwrap(),
        out: Some(out.clone()),
        archive_config: None,
    };
    assert!(super::run(args).is_err());
    assert!(!out.exists());
}
