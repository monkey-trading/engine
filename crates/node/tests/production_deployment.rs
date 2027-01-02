//! The launch deployment's inputs, `ops/runbooks/production-deployment.toml`, hold the owner's decision
//! of 2026-11-14 on #436 for the contracts' constructors and the operator's two initialisations, on #360 (of
//! 2026-11-01) for the operator registry's parameters and bounds, and on
//! #1175 for the operator schedule's and the parameter vote's, and on #1675 for the bond escrow's interim
//! bonds and the availability contract's interim deadline, with an interim gas rate beside them until #1683 sizes
//! them, and on #1677 for the price vote's terms, with #2129's reference window and tolerances, and for #1698 the
//! replay dispute game's interim terms and the checkpoint store's interval cap; the contracts would accept them, and
//! the deploy runbook's commands carry them, record the vote and the fault proof in the schedule's governance record,
//! and name the replay dispute game with its verifier.
//!
//! The file also holds the share of a slashed self-bond that the dispute contracts hold or burn, which the `bond_burn`
//! tests check, and the appeal contract's terms, which the `bond_appeal` tests check. It also holds the standby
//! lineage's cap on a chain of vouches. The `standby_lineage` tests check it.

use std::fs;

use chrono::{DateTime, Timelike, Utc};
use engine_core::Fixed;
use engine_core::emissions::{MAX_PERIOD_BUDGET, PERIODS_PER_HALVING, TokenUnits};
use serde::Deserialize;

const INPUTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ops/runbooks/production-deployment.toml");
const RUNBOOK: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ops/runbooks/deploy-and-rollback.md");
const MOVE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ops/runbooks/vault-move.md");

#[path = "production_deployment/availability.rs"]
mod availability;
#[path = "production_deployment/bond_appeal.rs"]
mod bond_appeal;
#[path = "production_deployment/bond_burn.rs"]
mod bond_burn;
#[path = "production_deployment/bond_escrow.rs"]
mod bond_escrow;
#[path = "production_deployment/input_proof.rs"]
mod input_proof;
#[path = "production_deployment/price_vote.rs"]
mod price_vote;
#[path = "production_deployment/replay_dispute.rs"]
mod replay_dispute;
#[path = "production_deployment/standby_lineage.rs"]
mod standby_lineage;
use availability::Availability;
use bond_appeal::BondAppeal;
use bond_burn::BondBurn;
use bond_escrow::BondEscrow;
use input_proof::InputProof;
use price_vote::PriceVote;
use replay_dispute::{MAX_INTERVAL, ReplayDispute};
use standby_lineage::StandbyLineage;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inputs {
    start: String,
    timelock: Timelock,
    vault: Vault,
    minter: Minter,
    staking: Staking,
    registry: Registry,
    init_staking: InitStaking,
    schedule: Schedule,
    standby_lineage: StandbyLineage,
    parameter_vote: ParameterVote,
    bond_escrow: BondEscrow,
    bond_burn: BondBurn,
    availability: Availability,
    input_proof: InputProof,
    price_vote: PriceVote,
    bond_appeal: BondAppeal,
    replay_dispute: ReplayDispute,
    pq_stack: PqStack,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Timelock {
    min_delay: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Vault {
    exit_period: u64,
    claim_window: u64,
    stale_after: u64,
    stamp_tolerance: u64,
    challenge_window: u64,
    young_cap_bps: u64,
    young_for: u64,
    max_interval: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Minter {
    period_budget: TokenUnits,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Staking {
    epoch: u64,
    cooldown: u64,
}

/// `OperatorRegistry`'s parameters in force and the bounds the timelock may later set them within.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    parameters: RegistryValues,
    minimums: RegistryValues,
    maximums: RegistryValues,
}

/// `OperatorRegistry.Parameters`, in the struct's order: seconds but for the basis points and the cap, with the
/// minimum self-bond as basis points of MONKEY's maximum supply.
#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryValues {
    epoch_length: u64,
    finality_margin: u64,
    eligibility_bps: u64,
    quorum_bps: u64,
    max_candidates: u64,
    min_self_bond_bps: u64,
    liveness_timeout: u64,
}

impl RegistryValues {
    /// The values as the constructor's tuple prints them, the self-bond in MONKEY base units of `max_supply`.
    fn tuple(self, max_supply: u128) -> String {
        format!(
            "\"({},{},{},{},{},{},{})\"",
            self.epoch_length,
            self.finality_margin,
            self.eligibility_bps,
            self.quorum_bps,
            self.max_candidates,
            max_supply * u128::from(self.min_self_bond_bps) / u128::from(BPS),
            self.liveness_timeout
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InitStaking {
    liquidity_floor: Fixed,
}

/// `OperatorSchedule`'s constructor values.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Schedule {
    switch_budget: u64,
    block_millis: u64,
    liveness: Liveness,
    liveness_minimums: Liveness,
    liveness_maximums: Liveness,
    take_window: TakeWindow,
}

/// `OperatorSchedule.Liveness`, in seconds but for `head_blocks`.
#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct Liveness {
    heartbeat_interval: u64,
    head_tolerance: u64,
    heartbeat_misses: u64,
    head_blocks: u64,
}

/// `OperatorSchedule.TakeWindow`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TakeWindow {
    slots: u64,
    minimum: u64,
    maximum: u64,
}

/// `ParameterVote`'s windows, in seconds.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ParameterVote {
    normal_window: u64,
    fast_window: u64,
}

/// The vault's ML-DSA-65 verifier as deployed: each part's address and the commit that built it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PqStack {
    helper: Deployed,
    verifier: Deployed,
    key_store: Deployed,
    pq_verifier: Deployed,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Deployed {
    address: String,
    commit: String,
}

const DAY: u64 = 86_400;
/// `OperatorSchedule`'s longest detection, `(heartbeatMisses + 1) x heartbeatInterval + headTolerance`, the
/// most blocks `arbBlockHash` reaches, and the time before a promotion at which the operator's node stops
/// signing (`STOP_MARGIN`).
const MAX_DETECTION: u64 = 600;
const MAX_HEAD_BLOCKS: u64 = 256;
const STOP_MARGIN: u64 = 15;
/// `OperatorRegistry.CANDIDATE_LIMIT` and its basis points.
const CANDIDATE_LIMIT: u64 = 100;
const BPS: u64 = 10_000;
/// `ParameterVote.MAX_WINDOW`.
const MAX_VOTE_WINDOW: u64 = 30 * DAY;
/// One whole USDC in base units.
const USDC: u64 = 1_000_000;

fn text() -> String {
    fs::read_to_string(INPUTS).unwrap()
}

fn inputs() -> Inputs {
    toml::from_str(&text()).unwrap()
}

/// Returns the command in `page` whose first line contains `needle`, with each line that a trailing `\` continues
/// joined to it by one space. Panics when no line contains `needle` or the last line still continues.
fn command(page: &str, needle: &str) -> String {
    let mut joined = String::new();
    for line in page.lines().skip_while(|line| !line.contains(needle)) {
        match line.trim().strip_suffix('\\') {
            Some(head) => {
                joined.push_str(head.trim_end());
                joined.push(' ');
            }
            None => {
                joined.push_str(line.trim());
                return joined;
            }
        }
    }
    panic!("no complete command contains {needle}");
}

#[test]
fn every_value_is_the_owners_decision_on_436() {
    let Inputs { timelock, vault, minter, staking, init_staking, .. } = inputs();
    // The initial emission period budget: 100,000 MONKEY a ten-minute period, in 18-decimal base units.
    assert_eq!(minter.period_budget, TokenUnits(100_000 * 10u128.pow(18)));
    assert_eq!(minter.period_budget, TokenUnits(10u128.pow(23)));
    assert_eq!(vault.claim_window, 30 * DAY);
    assert_eq!(vault.stale_after, DAY);
    // The timelock delay and the exit period stand as #360 set them.
    assert_eq!((timelock.min_delay, vault.exit_period), (3 * DAY, 14 * DAY));
    assert_eq!((staking.epoch, staking.cooldown), (DAY, 28 * DAY));
    assert_eq!((init_staking.liquidity_floor, vault.stamp_tolerance), (Fixed::from_int(30_500_000), 15 * 60));
    // The challenge window and the cap on payments against young checkpoints, the owner's interim values (#1668).
    assert_eq!((vault.challenge_window, vault.young_cap_bps, vault.young_for), (60 * 60, 1_000, DAY));
}

#[test]
fn the_staking_cooldown_covers_at_least_one_epoch() {
    let Staking { epoch, cooldown } = inputs().staking;
    assert!(epoch > 0 && cooldown >= epoch, "Staking's constructor refuses a cooldown below the epoch");
}

/// MONKEY's maximum supply, `2 x PERIODS_PER_HALVING x period_budget`, in base units.
fn max_supply() -> u128 {
    inputs().minter.period_budget.0 * 2 * u128::from(PERIODS_PER_HALVING)
}

#[test]
fn every_registry_value_is_the_owners_decision_on_360() {
    let Registry { parameters: p, minimums: lo, maximums: hi } = inputs().registry;
    let row = |v: RegistryValues| {
        (
            (v.epoch_length, v.finality_margin),
            (v.eligibility_bps, v.quorum_bps, v.max_candidates),
            (v.min_self_bond_bps, v.liveness_timeout),
        )
    };
    // A 14 day epoch (8 to 30), a 1 day finality margin (1 hour to 7 days), 1% eligibility (0.1 to 10%), 25%
    // quorum (10 to 50%), 25 candidates (3 to 100), a self-bond of 0.1% of the maximum supply (0.01 to 1%) and a
    // 3 day liveness timeout (1 to 7 days).
    assert_eq!(row(p), ((14 * DAY, DAY), (100, 2_500, 25), (10, 3 * DAY)));
    assert_eq!(row(lo), ((8 * DAY, 3_600), (10, 1_000, 3), (1, DAY)));
    assert_eq!(row(hi), ((30 * DAY, 7 * DAY), (1_000, 5_000, 100), (100, 7 * DAY)));
    // 0.1%, 0.01% and 1% of 5,256,000,000 MONKEY, in base units.
    assert_eq!(u128::from(p.min_self_bond_bps) * max_supply() / u128::from(BPS), 5_256_000 * 10u128.pow(18));
    assert_eq!(u128::from(lo.min_self_bond_bps) * max_supply() / u128::from(BPS), 525_600 * 10u128.pow(18));
    assert_eq!(u128::from(hi.min_self_bond_bps) * max_supply() / u128::from(BPS), 52_560_000 * 10u128.pow(18));
}

#[test]
fn the_registry_accepts_the_values() {
    let Registry { parameters: p, minimums: lo, maximums: hi } = inputs().registry;
    let (timelock, vault) = (inputs().timelock, inputs().vault);
    let fields = |v: RegistryValues| {
        [
            v.epoch_length,
            v.finality_margin,
            v.eligibility_bps,
            v.quorum_bps,
            v.max_candidates,
            v.min_self_bond_bps,
            v.liveness_timeout,
        ]
    };
    // `_checkBounds`: each parameter within its bounds, and each bound in order.
    let (p, lo, hi) = (fields(p), fields(lo), fields(hi));
    assert!((0..7).all(|i| lo[i] <= p[i] && p[i] <= hi[i]), "{p:?} within {lo:?} and {hi:?}");
    // The constructor's `InvalidBounds`: a nonzero epoch, liveness timeout and candidate cap at the lowest, shares
    // within 100% and a cap within `CANDIDATE_LIMIT` at the highest. The eligibility and quorum minimums are
    // nonzero too (#1515), and `setCustody` refuses an election epoch under a day.
    assert!(lo[0] >= DAY && lo[6] > 0 && lo[4] > 0);
    assert!(lo[2] > 0 && lo[3] > 0 && hi[2] <= BPS && hi[3] <= BPS && hi[4] <= CANDIDATE_LIMIT);
    assert!(hi[5] <= BPS, "the self-bond is a share of the maximum supply");
    // The registry's longest liveness timeout and the timelock's delay stay under the exit period.
    assert!(hi[6] + timelock.min_delay < vault.exit_period);
}

#[test]
fn the_runbooks_registry_deployment_carries_the_inputs() {
    let Registry { parameters, minimums, maximums } = inputs().registry;
    let supply = max_supply();
    let staking = inputs().staking;
    let args = format!("{} {} {}", parameters.tuple(supply), minimums.tuple(supply), maximums.tuple(supply));
    let (cooldown, epoch) = (staking.cooldown, staking.epoch);
    let runbook = fs::read_to_string(RUNBOOK).unwrap();
    let line = runbook
        .lines()
        .find(|line| line.contains("OperatorRegistry.sol:OperatorRegistry"))
        .expect("the runbook deploys the registry");
    let prefix = format!("--constructor-args $MONKEY {cooldown} {epoch} $TIMELOCK ");
    assert!(line.contains(&prefix), "the runbook's registry deployment lacks `{prefix}`");
    // The tuples follow the initial operator's, in order and at the end.
    assert!(line.trim().ends_with(&args), "the runbook's registry deployment lacks `{args}`");
}

#[test]
fn each_ml_dsa_part_names_its_address_and_the_commit_that_built_it() {
    let PqStack { helper, verifier, key_store, pq_verifier } = inputs().pq_stack;
    let hex = |text: &str, len: usize| text.len() == len && text.chars().all(|c| c.is_ascii_hexdigit());
    for Deployed { address, commit } in [helper, verifier, key_store, pq_verifier] {
        assert!(address.strip_prefix("0x").is_some_and(|a| hex(a, 40)), "an address: {address}");
        assert!(hex(&commit, 40), "a full commit hash: {commit}");
    }
}

#[test]
fn the_contracts_accept_the_values() {
    let Inputs { timelock, vault, minter, staking, .. } = inputs();
    // `Vault`'s constructor: a nonzero timelock delay, an exit period past it, a nonzero claim window
    // and staleness, and staleness within the exit period.
    assert!(timelock.min_delay > 0 && vault.exit_period > timelock.min_delay);
    assert!(vault.claim_window > 0 && vault.stale_after > 0 && vault.stale_after <= vault.exit_period);
    assert!((60..=30 * DAY).contains(&vault.stamp_tolerance), "the checkpoint store takes a minute to 30 days");
    assert!((1..=12 * 60 * 60).contains(&vault.challenge_window), "the store takes a window of a second to 12 hours");
    assert!((1..=10_000).contains(&vault.young_cap_bps), "the store takes a share of 1 to 10,000 bps");
    assert!(
        vault.young_for > vault.challenge_window && vault.young_for <= 7 * DAY,
        "young past the window, a week at most"
    );
    assert!(vault.exit_period > vault.challenge_window, "the vault takes an exit period past the window");
    assert!((1..=MAX_INTERVAL).contains(&vault.max_interval), "the store takes an interval cap of 1 to 16^5");
    // The budget the engine accepts, whose token cap `2 x PERIODS_PER_HALVING x budget` fits a u128 and
    // gives the budget back, as the node's check reads it from the minter.
    assert!((1..=MAX_PERIOD_BUDGET).contains(&minter.period_budget.0));
    let cap = minter.period_budget.0 * 2 * u128::from(PERIODS_PER_HALVING);
    assert_eq!(cap / (2 * u128::from(PERIODS_PER_HALVING)), minter.period_budget.0);
    assert_eq!(cap, 5_256_000_000 * 10u128.pow(18), "the decided maximum supply");
    // `Staking`'s two values fit the engine's: whole milliseconds the engine takes as epoch and cooldown.
    assert!(staking.epoch.checked_mul(1000).is_some() && staking.cooldown.checked_mul(1000).is_some());
}

/// Both runbooks' vault deployments pass the checkpoint store the file's terms, with the holds' planned address.
#[test]
fn the_runbooks_vault_deployments_carry_the_checkpoint_stores_terms() {
    let Vault { stamp_tolerance, challenge_window, young_cap_bps, young_for, max_interval, .. } = inputs().vault;
    let terms = format!("({stamp_tolerance},{challenge_window},{young_cap_bps},{young_for},$HOLDS,{max_interval})");
    for path in [RUNBOOK, MOVE] {
        let runbook = fs::read_to_string(path).unwrap();
        assert!(runbook.contains(&format!("`{terms}`")), "{path} lacks the store's terms `{terms}`");
    }
}

#[test]
fn both_initialisations_start_at_midnight_utc_on_the_opening_day_the_owner_names() {
    let text = text();
    let line = text.lines().find(|line| line.starts_with("start = ")).expect("a start");
    assert!(line.contains("# OWNER"), "the opening day is the owner's to set, so its placeholder is marked: {line}");
    let start: DateTime<Utc> = inputs().start.parse().expect("RFC 3339");
    assert_eq!((start.hour(), start.minute(), start.second(), start.nanosecond()), (0, 0, 0, 0));
}

#[test]
fn the_runbooks_commands_carry_the_inputs() {
    let Inputs { start, minter, staking, init_staking, .. } = inputs();
    let runbook = fs::read_to_string(RUNBOOK).unwrap();
    let admin = "$ENGINE admin --config node.toml --node $API --pin $PIN";
    let emissions = format!("{admin} init-emissions --start $START --period-budget {}", minter.period_budget);
    let staking_command = format!(
        "{admin} init-staking --start $START --liquidity-floor {} --epoch-ms {} --cooldown-ms {} --secrets-file secrets.toml",
        init_staking.liquidity_floor,
        staking.epoch * 1000,
        staking.cooldown * 1000
    );
    for command in [&emissions, &staking_command] {
        assert!(runbook.lines().any(|line| line.trim() == command), "the runbook lacks `{command}`");
    }
    let start_seconds = start.parse::<DateTime<Utc>>().expect("RFC 3339").timestamp();
    let minter_args = format!("--constructor-args $TIMELOCK {} {start_seconds}", minter.period_budget);
    assert!(
        runbook.lines().any(|line| line.contains("MonkeyMinter") && line.trim().ends_with(minter_args.as_str())),
        "the runbook's minter deployment lacks `{minter_args}`"
    );
    assert!(runbook.contains(&format!("START={start} ")), "the runbook's $START is the inputs' start");
}

#[test]
fn every_schedule_and_vote_value_is_the_owners_decision_on_1175() {
    let Inputs { schedule, parameter_vote, .. } = inputs();
    let Schedule { switch_budget, block_millis, liveness, liveness_minimums, liveness_maximums, take_window } =
        schedule;
    let rule = |rule: Liveness| (rule.heartbeat_interval, rule.head_tolerance, rule.heartbeat_misses, rule.head_blocks);
    // A promotion passes `heartbeatMisses` to `heartbeatMisses + 1` intervals after the last head's slot:
    // 7 to 9.3 minutes, and at most ten with the tolerance.
    assert_eq!(rule(liveness), (140, 40, 3, 200));
    assert_eq!((rule(liveness_minimums), rule(liveness_maximums)), ((90, 30, 3, 120), (140, 60, 5, 256)));
    assert_eq!((take_window.slots, take_window.minimum, take_window.maximum), (2, 2, 4));
    assert_eq!((switch_budget, block_millis), (20, 250));
    assert_eq!((parameter_vote.normal_window, parameter_vote.fast_window), (3 * DAY, 3_600));
}

#[test]
fn the_schedule_accepts_the_values() {
    let Schedule { switch_budget, block_millis, liveness, liveness_minimums: lo, liveness_maximums: hi, take_window } =
        inputs().schedule;
    // `_checkLiveness`, on the rule in force: within the bounds, detection within ten minutes, the
    // tolerance under the interval, the held-head window within `arbBlockHash`'s reach and under one
    // interval, and the missed slots longer than the switch budget.
    let field =
        |rule: Liveness| [rule.heartbeat_interval, rule.head_tolerance, rule.heartbeat_misses, rule.head_blocks];
    let (rule, lo, hi) = (field(liveness), field(lo), field(hi));
    assert!((0..4).all(|i| lo[i] <= rule[i] && rule[i] <= hi[i]), "{rule:?} within {lo:?} and {hi:?}");
    let [interval, tolerance, misses, blocks] = rule;
    assert!(misses >= 2 && (misses + 1) * interval + tolerance <= MAX_DETECTION);
    assert!(tolerance < interval && blocks <= MAX_HEAD_BLOCKS && blocks * block_millis < interval * 1000);
    assert!(misses * interval > switch_budget);
    // The constructor's take window: a minimum one slot past which the shortest interval exceeds the switch
    // budget and the longest tolerance, the window within its bounds, and the longest window at most a turn
    // at the shortest interval.
    let TakeWindow { slots, minimum, maximum } = take_window;
    assert!(minimum > 0 && minimum <= slots && slots <= maximum);
    assert!((minimum - 1) * lo[0] > switch_budget + hi[1]);
    assert!(maximum * lo[0] <= DAY);
    // `_skipsFirst`: the first skip's member can take the turn before the untaken-turn promotion.
    assert!(misses > slots && (misses - slots) * interval > switch_budget + tolerance.max(STOP_MARGIN));
    // Every rule the bounds allow keeps a held head's block window under one interval at this block time.
    assert!(hi[3] <= MAX_HEAD_BLOCKS && hi[3] * block_millis < lo[0] * 1000);
}

#[test]
fn the_parameter_vote_accepts_its_windows() {
    let ParameterVote { normal_window, fast_window } = inputs().parameter_vote;
    assert!((1..=MAX_VOTE_WINDOW).contains(&normal_window) && (1..=MAX_VOTE_WINDOW).contains(&fast_window));
    // The constructor refuses a window above the staking cooldown, so no member can unstake and still vote.
    let cooldown = inputs().staking.cooldown;
    assert!(normal_window <= cooldown && fast_window <= cooldown);
}

#[test]
fn the_runbooks_schedule_deployment_carries_the_inputs() {
    let Schedule { switch_budget, block_millis, liveness, liveness_minimums, liveness_maximums, take_window } =
        inputs().schedule;
    let tuple = |rule: Liveness| {
        format!(
            "\"({},{},{},{})\"",
            rule.heartbeat_interval, rule.head_tolerance, rule.heartbeat_misses, rule.head_blocks
        )
    };
    let window = format!("\"({},{},{})\"", take_window.slots, take_window.minimum, take_window.maximum);
    let schedule = format!(
        "--constructor-args $REGISTRY $SEED_RECEIVER $LOG_HEADS {} {} {} {window} {switch_budget} {block_millis}",
        tuple(liveness),
        tuple(liveness_minimums),
        tuple(liveness_maximums)
    );
    let ParameterVote { normal_window, fast_window } = inputs().parameter_vote;
    let vote = format!("--constructor-args $SCHEDULE {normal_window} {fast_window}");
    let runbook = fs::read_to_string(RUNBOOK).unwrap();
    for args in [&schedule, &vote] {
        assert!(runbook.lines().any(|line| line.trim().ends_with(args.as_str())), "the runbook lacks `{args}`");
    }
    // The checks after the schedule's deployment print the file's rule and window.
    let Liveness { heartbeat_interval, head_tolerance, heartbeat_misses, head_blocks } = liveness;
    let prints = format!(
        "`{heartbeat_interval}`, `{head_tolerance}`, `{heartbeat_misses}` and `{head_blocks}`, and the third `{}`, `{}` \
         and `{}`.",
        take_window.slots, take_window.minimum, take_window.maximum
    );
    let prose = runbook.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(prose.contains(&prints), "the runbook's schedule checks lack `{prints}`");
}

/// The rotation contracts' deployment, and the move to the launch vault, record the parameter vote and the
/// fault proof in the schedule's governance record, which a trading server binds the contracts it mirrors to.
#[test]
fn the_runbooks_record_the_vote_and_the_fault_proof_in_the_schedules_governance_record() {
    let record = "cast calldata 'setGovernanceContracts(address,address)' $VOTE $FAULT_PROOF";
    let deploy = fs::read_to_string(RUNBOOK).unwrap();
    let call = format!("DATA=$({record})");
    assert!(deploy.lines().any(|line| line.trim() == call), "the deploy runbook lacks `{call}`");
    assert!(
        deploy.lines().any(|line| line.trim() == "TARGET=$RECORD"),
        "the deploy runbook's call is not to the record"
    );
    let moving = fs::read_to_string(MOVE).unwrap();
    assert!(
        moving.lines().any(|line| line.starts_with("PAYLOADS=") && line.contains(record)),
        "no batch of the move records the vote and the fault proof"
    );
    // Batch C also records the launch release's guest program, as every batch that names a release does.
    assert!(moving.contains("TARGETS=\"[$VAULT,$PROGRAMS,$RECORD]\""), "the move's batch C is not to the record");
    let program = "cast calldata 'recordProgram(bytes,bytes32,bytes32)' $DIGEST $CONFIG_HASH $PROGRAM";
    assert!(
        moving.lines().any(|line| line.starts_with("PAYLOADS=") && line.contains(record) && line.contains(program)),
        "the move's batch C does not record the launch release's guest program"
    );
}
