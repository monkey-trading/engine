//! A venue's quote reaching the stamp a passed relisting comes due at is judged against the listing that change
//! makes, not the one before it (`Sequencer::withholds`, after `apply_due_changes`).

use super::horizon::governed_at_latest;
use super::*;

use engine_core::price::SourceQuote;

use crate::sequencer::messages::QuoteOrigin;

#[test]
fn a_quote_reaching_the_stamp_a_vote_renames_its_symbol_at_is_judged_against_the_new_listing() {
    let (mut seq, _dir, clock) = governed_at_latest("vote-relisting-stamp", None);
    // A vote renames Kraken's symbol for BTC-USD, which the dev genesis lists as BTC/USD.
    let mut spec = seq.engine.baseline_spec(BTC).expect("BTC-USD is listed");
    let kraken = spec.sources.iter_mut().find(|source| source.name == "kraken").expect("Kraken is listed");
    assert_eq!(kraken.product, "BTC/USD");
    kraken.product = "XBT/USD".to_owned();
    let applies_at = pass_change(&mut seq, 7, AdminCommand::UpsertMarket(spec));
    clock.advance(Duration::from_millis((applies_at - 1 - clock.now_ms()) as u64));
    seq.trust(sample_around(clock.as_ref())).unwrap();
    seq.sequence(Command::Tick).unwrap().expect("admitted");
    assert_eq!(seq.engine.markets()[&BTC].spec.source("kraken").unwrap().product, "BTC/USD", "not yet applied");
    clock.advance(Duration::from_millis(1));
    seq.trust(sample_around(clock.as_ref())).unwrap();

    let quote = |seq: &mut Sequencer, symbol: &str, mid: &str| {
        let origin = QuoteOrigin { feed: "wss://ws.kraken.com/v2".into(), venue: "kraken", symbol: symbol.into() };
        let quotes = vec![SourceQuote {
            source: "kraken".into(),
            mid: mid.parse().unwrap(),
            ts: clock.now_ms(),
            contract: None,
        }];
        let bounds = (clock.instant() + Duration::from_secs(2), clock.instant());
        seq.sequence_quote(Command::Prices { market: BTC, quotes }, bounds, &origin).unwrap()
    };
    let lines = crate::alerts::capture(|| {
        // The old connection's quote, sent before the change and reaching the sequencer at its stamp.
        assert!(quote(&mut seq, "BTC/USD", "100000").is_none(), "a quote of the old symbol was stamped");
        assert_eq!(seq.engine.markets()[&BTC].spec.source("kraken").unwrap().product, "XBT/USD", "applied first");
        assert!(
            seq.engine.markets()[&BTC].quotes.get("kraken").is_none_or(|held| held.mid != "100000".parse().unwrap())
        );
        assert!(quote(&mut seq, "XBT/USD", "100001").is_some(), "a quote of the new symbol was dropped");
        assert!(quote(&mut seq, "BTC/USD", "100002").is_none());
    });
    assert_eq!(seq.engine.markets()[&BTC].quotes["kraken"].mid, "100001".parse().unwrap());
    let paged: Vec<_> = lines.iter().filter(|line| line.key().starts_with("feed_source_mismatch")).collect();
    assert_eq!(paged.len(), 1, "one page for the episode: {paged:?}");
    assert!(paged.iter().all(|line| line.severity == Some(crate::alerts::Severity::Critical)));
}
