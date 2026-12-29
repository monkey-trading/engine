//! A market waiting past its pre-open window for its reopening price is due a price: the no-price alert and the
//! status read count it as they count an open market.

use engine_core::eip712::B256;
use engine_core::pre_open::Rollback;

use super::*;
use crate::status::Status;
use crate::trusted_time::TimeState;

#[test]
fn a_market_waiting_for_its_reopening_price_is_due_one() {
    let cfg = dev_config();
    let mut engine = Engine::new();
    let activation = [
        AdminCommand::SetClientAuth(cfg.client_auth().unwrap()),
        AdminCommand::SetOperator(cfg.operator().unwrap()),
        AdminCommand::ActivateProtocol { version: ProtocolVersion::LATEST },
    ];
    for cmd in
        activation.into_iter().map(Command::Admin).chain(genesis_commands_at(&cfg.genesis, ProtocolVersion::LATEST))
    {
        sequence(&mut engine, T0, cmd);
    }
    sequence(&mut engine, T0, prices(BTC, &[("coinbase", T0), ("kraken", T0)]));
    let checkpoint_seq = engine.last_seq().unwrap();
    let rollback = Rollback { checkpoint_seq, checkpoint_root: B256::ZERO, from_ms: T0, to_ms: T0 };
    sequence(&mut engine, T0 + 1_000, Command::ResumeAfterRollback(rollback));
    let unpriced = |engine: &Engine| {
        let view = Status::default().view(engine, TimeState::Sampled { last_sample_ms: engine.now() }, engine.now());
        view.unpriced_markets.iter().any(|market| market.market == BTC)
    };
    // In its window BTC is due no price.
    let btc = market(&engine, BTC);
    assert!(!btc.open && !btc.awaits_reopening && !unpriced(&engine));
    // Past the window's end with no fresh quote, it reads shut and waits for its reopening price, which is due.
    sequence(&mut engine, T0 + 31 * 60_000, Command::Tick);
    let btc = market(&engine, BTC);
    assert!(!btc.open && btc.awaits_reopening && btc.price.is_err(), "{btc:?}");
    assert!(unpriced(&engine));
}
