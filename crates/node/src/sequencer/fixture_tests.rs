//! Test-only adaptation of immutable protocol fixtures whose signatures are placeholders.

use std::path::Path;
use std::sync::Arc;

use engine_core::Engine;
use engine_core::auth::ClientAuth;
use engine_core::close_spread::CloseSpreadCeiling;
use engine_core::command::{AdminCommand, Command};
use engine_core::market::MarketSpec;
use engine_core::params::ToxicityTier;
use engine_core::protocol::ProtocolVersion;
use tokio::sync::{broadcast, mpsc, watch};

use crate::log::{CheckpointDomain, LogEntry, Manifest, read_file};
use crate::sequencer::genesis::{GENESIS_REF, listed_under, rejection};
use crate::sequencer::{Sequencer, SequencerConfig};
use crate::tee::EnclaveKey;
use crate::test_support::{dev_config, sequencer_config, trusted_now};

/// Writes a log into a new directory named for `name`, and returns the directory and the seq of the genesis's house
/// capital credit. The log holds the dev genesis, then `ticks` ticks. Its sequencer's checkpoints wait for the input
/// counters, as every trading server's do until its custody watcher records them. The log therefore holds no
/// checkpoint. A `pq` seal follows the credit before any later command, and another seals the last tick, as a drain
/// seals the log's end.
pub(crate) fn held_genesis_log(name: &str, ticks: usize) -> (std::path::PathBuf, u64) {
    held_log(name, ticks, |seq| seq.genesis(&dev_config().genesis))
}

/// The node's reference log whose genesis carries the reference session's state. The log's last checkpoint is the
/// source that `held_carried_genesis_log` carries from.
const CARRIED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/reference/v90-carried.jsonl");

/// The dev genesis with staking, which a carried genesis needs before its parts. The staking starts on 2100-01-01, in
/// Unix milliseconds, later than any test's stamp, so the genesis applies whenever a test runs it.
pub(crate) fn carrying_genesis() -> crate::config::Genesis {
    let mut genesis = dev_config().genesis;
    genesis.staking = Some(engine_core::staking::StakingConfig {
        liquidity_floor: engine_core::Fixed::from_int(1),
        epoch_ms: 86_400_000,
        start_ms: 4_102_444_800_000,
        cooldown_ms: 3 * 86_400_000,
    });
    genesis
}

/// Writes a log as `held_genesis_log` does, whose genesis is `carrying_genesis` carrying the reference session's state.
/// Returns the directory, the seq of the genesis's house capital credit, and the checkpoint the genesis carries from.
pub(crate) fn held_carried_genesis_log(
    name: &str,
    ticks: usize,
) -> (std::path::PathBuf, u64, engine_core::carry::CarrySource) {
    let file = crate::carry::build(Path::new(CARRIED), None).expect("the reference session carries");
    let (dir, credit) = held_log(name, ticks, |seq| seq.carried_genesis(&carrying_genesis(), &file.parts));
    (dir, credit, file.source)
}

/// Writes the log `held_genesis_log` describes, its genesis queued by `genesis`.
fn held_log(
    name: &str,
    ticks: usize,
    genesis: impl FnOnce(&mut Sequencer) -> anyhow::Result<()>,
) -> (std::path::PathBuf, u64) {
    let dir = crate::test_support::scratch_dir(name);
    let (work, _queued) = mpsc::channel(256);
    let (withdrawals, _) = mpsc::unbounded_channel();
    let (stream, _) = broadcast::channel(128);
    let cfg = SequencerConfig {
        checkpoints: Some(work),
        inputs: crate::sequencer::InputHold::new(None),
        ..sequencer_config(&dir, watch::channel(Manifest::default()).0)
    };
    let mut seq = Sequencer::recover(cfg, Arc::new(EnclaveKey::test_key()), stream, withdrawals).unwrap();
    seq.activate_protocol().unwrap();
    genesis(&mut seq).unwrap();
    seq.trust(trusted_now()).unwrap();
    let credit = seq.progress.genesis.credit_seq().expect("the genesis ran");
    for _ in 0..ticks {
        seq.sequence(Command::Tick).unwrap();
    }
    seq.seal_log_end().unwrap();
    seq.flush().unwrap();
    (dir, credit)
}

/// Signs fixture roots for tests of historical protocol replay; never used by node recovery.
pub(crate) fn signed_fixture(path: &Path) -> Vec<LogEntry> {
    let key = EnclaveKey::test_key();
    let cfg = crate::test_support::dev_config();
    let mut engine = Engine::new();
    let mut entries = Vec::new();
    read_file(path, |mut entry| {
        match &mut entry {
            LogEntry::Command(command) => {
                engine.apply(&command.sequenced)?;
            }
            LogEntry::Checkpoint(cp) => {
                let domain = engine
                    .operator()
                    .map(|operator| CheckpointDomain { chain_id: operator.chain_id, vault: operator.vault })
                    .or_else(|| match engine.client_auth() {
                        Some(ClientAuth::Eip712 { chain_id, vault }) => {
                            Some(CheckpointDomain { chain_id: *chain_id, vault: *vault })
                        }
                        _ => None,
                    })
                    .unwrap_or(CheckpointDomain {
                        chain_id: cfg.custody.chain_id,
                        vault: cfg.custody.vault.parse().unwrap(),
                    });
                cp.signature = key.sign_checkpoint(
                    domain.chain_id,
                    &domain.vault.0,
                    cp.seq,
                    &cp.root.parse::<engine_core::eip712::B256>().unwrap().0,
                );
                cp.signer = key.address_hex();
                cp.domain = Some(domain);
            }
            LogEntry::Withdrawal(w) => {
                let domain = engine
                    .operator()
                    .map(|operator| CheckpointDomain { chain_id: operator.chain_id, vault: operator.vault })
                    .or_else(|| match engine.client_auth() {
                        Some(ClientAuth::Eip712 { chain_id, vault }) => {
                            Some(CheckpointDomain { chain_id: *chain_id, vault: *vault })
                        }
                        _ => None,
                    })
                    .unwrap_or(CheckpointDomain {
                        chain_id: cfg.custody.chain_id,
                        vault: cfg.custody.vault.parse().unwrap(),
                    });
                w.chain_id = domain.chain_id;
                w.vault = domain.vault;
                w.signature = key.sign_withdrawal(w.chain_id, &w.vault.0, w.account, w.amount, w.nonce);
            }
            LogEntry::Pq(_) | LogEntry::Mac(_) | LogEntry::Signer(_) => {}
        }
        entries.push(entry);
        Ok(())
    })
    .unwrap();
    entries
}

/// Writes a signed fixture copy, leaving the committed input untouched.
pub(crate) fn copy_fixture(source: &str, target: impl AsRef<Path>) {
    let text: String = signed_fixture(source.as_ref())
        .iter()
        .map(|entry| format!("{}\n", serde_json::to_string(entry).unwrap()))
        .collect();
    std::fs::write(target, text).unwrap();
}

/// The genesis `entries` ran, as the config of a dev node that resumes the log gives it.
pub(crate) fn finished_genesis(entries: &[LogEntry]) -> Vec<engine_core::command::Command> {
    finished_genesis_under(entries, &dev_config().genesis.close_spread_ceilings)
}

/// `finished_genesis` for a dev node whose config adopts `ceilings`, which a log from before `V40`
/// takes its listings' minimum level distances from.
pub(crate) fn finished_genesis_under(entries: &[LogEntry], ceilings: &[CloseSpreadCeiling]) -> Vec<Command> {
    let notional = dev_config().genesis.params.toxicity.notional;
    let genesis = replay_trusted(entries).expect("the log replays").genesis;
    with_dev_sources(&genesis.as_config(notional, ceilings))
}

/// `genesis`'s listings, each that names no sources naming those the dev config's listing of its symbol names, as a dev
/// node's config names them for a log whose genesis predates `V122`, under whichever ids the log lists its markets.
fn with_dev_sources(genesis: &[Command]) -> Vec<Command> {
    let dev = dev_config().genesis.markets;
    let named = |cmd: &Command| match cmd {
        Command::Admin(AdminCommand::UpsertMarket(spec)) if spec.sources.is_empty() => {
            let listed = dev.iter().find(|market| market.symbol == spec.symbol);
            let sources = listed.map(|market| market.sources.clone()).unwrap_or_default();
            Command::Admin(AdminCommand::UpsertMarket(MarketSpec { sources, ..spec.clone() }))
        }
        cmd => cmd.clone(),
    };
    genesis.iter().map(named).collect()
}

/// The dev config's close-spread ceilings, with 30 bps for each market `entries` list that it never
/// ceilinged, so a log from before `V40` that lists them can be resumed and upgraded.
pub(crate) fn ceilings_for(entries: &[LogEntry]) -> Vec<CloseSpreadCeiling> {
    let mut ceilings = dev_config().genesis.close_spread_ceilings;
    let listed: Vec<_> = replay_trusted(entries).expect("the log replays").engine.markets().keys().copied().collect();
    for market in listed {
        if !ceilings.iter().any(|ceiling| ceiling.market == market) {
            ceilings.push(CloseSpreadCeiling { market, max_close_spread_bps: 30 });
        }
    }
    ceilings
}

/// Replays harness output against the explicit fixture authority, never a log-named signer.
pub fn replay_trusted(entries: &[LogEntry]) -> anyhow::Result<crate::sequencer::Replayed> {
    let domain = entries
        .iter()
        .find_map(|entry| if let LogEntry::Checkpoint(cp) = entry { cp.domain } else { None })
        .unwrap_or(crate::log::CheckpointDomain { chain_id: 31337, vault: engine_core::types::AccountId([0; 20]) });
    crate::sequencer::replay_with_signer(
        entries,
        domain,
        engine_core::types::AccountId(EnclaveKey::test_key().address()),
    )
}

/// Genesis shapes an older protocol applied and config load under the latest refuses, each named, with
/// the version that applied it and the reason config load gives: a stress and toxicity spread that
/// reaches the price before `V8`, a divergence trigger beside a zero-bound market before `V13`, a
/// market on a benchmark genesis gave no rate before `V14`, and a close-spread ceiling at the close
/// charge before `V54`, below the one `V54`'s score tiers make.
pub(crate) fn geneses_no_config_can_name() -> Vec<(&'static str, ProtocolVersion, Vec<Command>, &'static str)> {
    let dev = dev_config().genesis;
    // The dev parameters without divergence triggers, a form every version takes.
    let mut params = dev.params.clone();
    params.stress_levels.iter_mut().filter_map(|level| level.trigger.as_mut()).for_each(|trigger| {
        trigger.divergence_share_bps = None;
    });
    // Each applied before `V122`, so with no sources.
    let unsourced = |spec: &MarketSpec| MarketSpec { sources: Vec::new(), ..spec.clone() };
    let (btc, eth) = (unsourced(&dev.markets[0]), unsourced(&dev.markets[1]));
    let genesis = |params, second| {
        vec![
            Command::Admin(AdminCommand::SetParams(params)),
            Command::Admin(AdminCommand::SetBenchmarkRate { benchmark: "SOFR".into(), annual_bps: 400 }),
            Command::Admin(AdminCommand::UpsertMarket(btc.clone())),
            Command::Admin(AdminCommand::UpsertMarket(second)),
            Command::HouseCapital { amount: dev.house_capital, chain_ref: GENESIS_REF.into() },
        ]
    };
    // With the 5 bps top score tier, 10_003 bps.
    let mut spread = params.clone();
    spread.stress_levels.last_mut().expect("stress levels").min_spread_bps = 9_998;
    let mut divergence = params.clone();
    divergence.stress_levels[1].trigger.as_mut().expect("a level 1 trigger").divergence_bps = Some(15);
    let mut unbounded = eth.clone();
    unbounded.price_rules.max_divergence_bps = 0;
    let mut rateless = eth.clone();
    rateless.financing.benchmark = "ESTR".into();
    // Before `V54` a top tier of 3 bps over the 10 bps stress minimum makes a 13 bps close charge,
    // which a ceiling may equal; `V54`'s score tiers raise it to 15.
    let mut earlier = params.clone();
    earlier.toxicity.score_tiers.clear();
    earlier.toxicity.tiers = vec![ToxicityTier { min_score_bps: 15, extra_spread_bps: 3 }];
    let ceilings = [btc.id, eth.id].map(|market| CloseSpreadCeiling { market, max_close_spread_bps: 13 }).to_vec();
    let mut low_ceilings = genesis(earlier, eth.clone());
    low_ceilings.insert(4, Command::Admin(AdminCommand::SetCloseSpreadCeilings { ceilings }));
    vec![
        ("closing-spread", ProtocolVersion::V7, genesis(spread, eth), "no closing trade could fill"),
        ("zero-bound", ProtocolVersion::V12, genesis(divergence, unbounded), "can never fire in ETH-USD"),
        ("rateless-benchmark", ProtocolVersion::V13, genesis(params, rateless), "benchmark ESTR has no rate"),
        ("low-ceiling", ProtocolVersion::V51, low_ceilings, "would clamp a launch close"),
    ]
}

/// Writes to `dir` a log that recorded `client_auth` and the dev operator, activated `version`, ran
/// `genesis`, and closed it with a checkpoint, then sequenced `after`, if any, and closed it with another,
/// as a node of that version did. Panics if that version rejects a command.
pub(crate) fn old_genesis_log(
    dir: &Path,
    client_auth: &ClientAuth,
    version: ProtocolVersion,
    genesis: Vec<Command>,
    after: Vec<Command>,
) {
    let manifest = watch::channel(Manifest::default()).0;
    let cfg =
        SequencerConfig { client_auth: client_auth.clone(), genesis: Vec::new(), ..sequencer_config(dir, manifest) };
    let key = Arc::new(EnclaveKey::test_key());
    let mut seq = Sequencer::recover(cfg, key, broadcast::channel(16).0, mpsc::unbounded_channel().0).unwrap();
    let ts = trusted_now().earliest_ms;
    let setup = [
        AdminCommand::SetClientAuth(client_auth.clone()),
        AdminCommand::SetOperator(seq.operator),
        AdminCommand::ActivateProtocol { version },
    ];
    // A node before `V95` started no senior notes in its genesis.
    // A node before `V103` listed no knock-out markets, which take their underlying's terms as that version reads them.
    let knock_outs: Vec<_> = genesis
        .iter()
        .filter_map(|cmd| match cmd {
            Command::Admin(AdminCommand::UpsertMarket(spec)) if spec.knock_out.is_some() => Some(spec.id),
            _ => None,
        })
        .filter(|_| version < ProtocolVersion::V103)
        .collect();
    let genesis = genesis
        .into_iter()
        .filter(|cmd| version >= ProtocolVersion::V95 || !matches!(cmd, Command::Admin(AdminCommand::InitNotes(_))))
        .filter(|cmd| !matches!(cmd, Command::Admin(AdminCommand::UpsertMarket(spec)) if knock_outs.contains(&spec.id)))
        .map(|cmd| match cmd {
            Command::Admin(AdminCommand::SetCloseSpreadCeilings { mut ceilings }) => {
                ceilings.retain(|ceiling| !knock_outs.contains(&ceiling.market));
                Command::Admin(AdminCommand::SetCloseSpreadCeilings { ceilings })
            }
            other => other,
        });
    // A node before `V122` listed no sources.
    let opening = setup.map(Command::Admin).into_iter().chain(listed_under(version, genesis.collect())).collect();
    let after = listed_under(version, after);
    for commands in [opening, after].into_iter().filter(|commands: &Vec<Command>| !commands.is_empty()) {
        for cmd in commands {
            let events = seq.stamp(ts, cmd).unwrap().expect("trusted time admits the stamp");
            assert_eq!(rejection(&events), None, "{version:?} applies every command");
        }
        seq.checkpoint().unwrap();
    }
    seq.flush().unwrap();
}

/// Writes into `dir` a log of the dev genesis at the current protocol under the access policy the shared access
/// helpers sign for, then `rounds` rounds of a price of BTC-USD, and of ETH-USD in the first round only, a screened
/// credit of 100 and a withdrawal of 30 by the access test account, each approval authorized as mock custody
/// authorizes it once a checkpoint covers it, and four ticks and a checkpoint.
pub(crate) fn write_funded_log(dir: &Path, rounds: usize) {
    write_funded_log_sealing(dir, rounds, 0);
}

/// `write_funded_log`, then `sealed` ticks before its last checkpoint, each sealed as it is logged: a log holding
/// more `pq` seals past its middle checkpoint than a node writes in `sealed` seconds of flow.
pub(crate) fn write_funded_log_sealing(dir: &Path, rounds: usize, sealed: usize) {
    use crate::clock::{Clock, SystemClock};
    use crate::sequencer::margin_tests::prices;
    use crate::test_support::{access, empty_custody_frontier};
    use engine_core::Fixed;
    use engine_core::event::Event;

    const SEED: u8 = 1;
    let (manifest, _) = watch::channel(Manifest::default());
    let cfg = SequencerConfig { access_policy: Some(access::policy()), ..sequencer_config(dir, manifest) };
    let key = Arc::new(EnclaveKey::test_key());
    let mut seq = Sequencer::recover(cfg, key, broadcast::channel(16).0, mpsc::unbounded_channel().0).expect("a log");
    let weighting = dev_config().genesis.params.toxicity.notional.expect("the dev config weighs by notional");
    seq.carry_toxicity_notional(weighting).expect("the toxicity notional");
    seq.activate_protocol().expect("the protocol's activation");
    seq.genesis(&dev_config().genesis).expect("the dev genesis");
    seq.trust(trusted_now()).expect("a trusted time sample");
    seq.sequence(empty_custody_frontier()).expect("logged");
    let declared = seq.sequence(access::declaration(&seq.engine, SEED)).expect("logged").expect("admitted");
    assert!(declared.iter().any(|event| matches!(event, Event::EligibilityAttested { .. })), "{declared:?}");
    let trader = access::account(SEED);
    for round in 0..rounds {
        let markets: &[u32] = if round == 0 { &[1, 2] } else { &[1] };
        for market in markets {
            let mid = format!("{}", 100 + round + 10 * *market as usize);
            seq.sequence(prices(*market, &mid, SystemClock.now_ms())).expect("logged").expect("admitted");
        }
        let funding =
            access::funding(&seq.engine, Some(trader), Some(trader), Fixed::from_int(100), &format!("0xf:{round}"));
        seq.sequence(funding).expect("logged").expect("admitted");
        let withdrawal = access::withdrawal(&seq.engine, SEED, Fixed::from_int(30), true);
        let events = seq.sequence(withdrawal).expect("logged").expect("admitted");
        assert!(events.iter().any(|event| matches!(event, Event::WithdrawalApproved { .. })), "{events:?}");
        for _ in 0..4 {
            seq.sequence(Command::Tick).expect("logged");
        }
        seq.checkpoint().expect("a checkpoint");
    }
    for _ in 0..sealed {
        seq.sequence(Command::Tick).expect("logged");
        seq.seal_log_end().expect("the tick is sealed");
    }
    seq.checkpoint().expect("the last checkpoint");
    seq.flush().expect("the log syncs");
}
