//! The rollback a promotion's cut records: the promoted member's first command resumes after it, so the notice names it
//! and every market is in a pre-open window of the length the parameters give a rollback.

use anyhow::{Context, ensure};
use engine_core::event::Event;

use crate::sequencer::withdrawal_scenario::client::Client;

/// The rollback window the dev genesis's `[genesis.params.pre_open]` names, in milliseconds.
const ROLLBACK_MS: i64 = 1_800_000;

/// Checks that `order`, the events of the order the promoted member `name` took through `client`, filled nothing, that
/// its notice names the rollback its cut recorded, a span of sequenced time ending where A's dropped commands end, and
/// that BTC-USD is shut in a window running `ROLLBACK_MS` from the resumption.
/// Error cases:
/// - the notice holds no rollback, its span is empty or its root is no state root, or the market is not in its window
pub(super) async fn opened_the_windows(client: &Client, name: &str, order: &[Event]) -> anyhow::Result<()> {
    ensure!(!order.iter().any(|event| matches!(event, Event::Fill(_))), "an order filled in the window: {order:?}");
    let notice = client.get("/v1/notice").await?;
    let rollback = notice.get("rollback").filter(|rollback| !rollback.is_null());
    let rollback = rollback.with_context(|| format!("{name}'s cut dropped commands, but its notice holds {notice}"))?;
    let field = |key: &str| rollback[key].as_i64().with_context(|| format!("the rollback names no {key}: {rollback}"));
    let (from, to, resumed) = (field("from_ms")?, field("to_ms")?, field("resumed_at_ms")?);
    ensure!(from < to && to <= resumed, "the rollback's span {from}..{to} does not end before it resumed at {resumed}");
    let root = rollback["checkpoint_root"].as_str().unwrap_or_default();
    ensure!(root.len() == 66 && root.trim_start_matches("0x").bytes().any(|b| b != b'0'), "the root {root:?}");
    let btc = client.get("/v1/markets").await?;
    let btc = btc.as_array().and_then(|markets| markets.iter().find(|market| market["id"] == 1));
    let btc = btc.context("the market read lists no BTC-USD")?;
    ensure!(btc["open"] == false, "BTC-USD is open after a rollback: {btc}");
    let until = btc["pre_open"]["until"].as_i64().context("BTC-USD names no window")?;
    ensure!(until - resumed == ROLLBACK_MS, "its window ends {until}, not {ROLLBACK_MS} ms after {resumed}");
    println!(
        "PASS: {name}'s notice names the rollback of its cut, {from}..{to} ms, and BTC-USD is in its window to {until}"
    );
    Ok(())
}
