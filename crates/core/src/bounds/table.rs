//! The bound of every field of the engine's state and of every command that holds a collection or a string, by the
//! type and field holding it, outermost first. A field shared by several types under one name is bounded once for
//! all of them.

use crate::awards::MAX_ADVISORY_CHARS;
use crate::benchmark::MAX_BENCHMARK_RATES;
use crate::binary::MIN_SET_INTERVAL_MS;
use crate::binary::{MAX_LISTED, MAX_UNDERLYINGS};
use crate::bounds::walk::Bound::{self, Command, Entries, Items, Leaves};
use crate::bounds::walk::Table;
use crate::bounds::{
    MAX_BENCHMARK_NAME_BYTES, MAX_BENCHMARK_NAMES, MAX_BINARY_EXPIRIES, MAX_CLOSED_DATES, MAX_CONTRACT_CODE_BYTES,
    MAX_CORPORATE_ID_BYTES, MAX_DATED_CLOSURES, MAX_FUTURES_CONTRACTS, MAX_GRID_GROUPS, MAX_GROUP_MEMBERS,
    MAX_GROUP_NAME_BYTES, MAX_HOUR_FACTORS, MAX_MARGIN_BANDS, MAX_QUOTE_SOURCES, MAX_REFERENCE_BYTES,
    MAX_SHORT_NOTICE_DIVIDENDS, MAX_SOURCE_NAME_BYTES, MAX_SPECIAL_SESSIONS, MAX_SPREAD_BANDS, MAX_STRESS_LEVELS,
    MAX_STRIKE_STEPS, MAX_SYMBOL_BYTES, MAX_TAIL_BANDS, MAX_TAIL_FLOORS, MAX_TOXICITY_TIERS, MAX_VOL_RATIOS,
    MAX_WEEKLY_WINDOWS,
};
use crate::carry::MAX_CARRY_ENTRIES;
use crate::command::MAX_MULTI_LEGS;
use crate::governance::{MAX_PROPOSAL_BYTES, MAX_RESTRICTIONS};
use crate::holding_fee::MAX_CURVE_POINTS;
use crate::house_loss::MAX_SLOTS;
use crate::levels::MAX_PEAKS_PER_SIDE;
use crate::market::MAX_LISTED_MARKETS;
use crate::merkle::MAX_EXIT_GAPS;
use crate::notes::MAX_BOOSTS;
use crate::notice::MAX_NOTICE_CHARS;
use crate::options::MAX_SERIES_LIMIT;
use crate::session_keys::MAX_SESSION_KEYS_PER_ACCOUNT;
use crate::stress::MAX_MOVE_BUCKETS;
use crate::toxicity::{GRID_MS, WINDOW_MS as MARKOUT_WINDOW_MS};
use crate::turns::MAX_SET_MEMBERS;
use crate::volume_tier::{MAX_CLOSING_LOTS, MAX_OPENING_LOTS, MAX_VOLUME_DAYS, MAX_VOLUME_TIERS};

/// A map key of a `u32`, written as its decimal digits in quotes.
const KEY_U32: usize = 12;
/// A map key of a `u64` or an `i64`.
const KEY_U64: usize = 22;
/// A map key of an account's address.
const KEY_ACCOUNT: usize = 44;
/// A map key of a 32-byte hash.
const KEY_HASH: usize = 68;
/// A map key of a date, `+262143-12-31` at the widest chrono takes.
const KEY_DATE: usize = 15;
/// The proof siblings of a key: one a level of the tree.
const SIBLINGS: usize = 256;
/// A market's markout spread history: a square each grid point over its window, and the window's start.
const MARKOUT_SQUARES: usize = (MARKOUT_WINDOW_MS / GRID_MS) as usize + 1;
/// A volatility level's history: the levels set in the last hour, five seconds apart at the least, and the one in
/// force at its start.
const VOL_HISTORY: usize = (3_600_000 / MIN_SET_INTERVAL_MS) as usize + 2;
/// A failed split's reason: one of the engine's own fixed texts.
const CORPORATE_FAILURE_BYTES: usize = 64;
/// A command's fields of the types it carries whole: an admin command's of its listing, parameters, notices and
/// carry parts, and a command's of the admin command and the registry's events it carries.
const LISTING_AND_PARAMS: [(&str, &[Bound]); 21] = [
    ("symbol", &[Bound::Bytes(MAX_SYMBOL_BYTES)]),
    ("margin_tiers", &[Items(MAX_MARGIN_BANDS)]),
    ("spread_tiers", &[Items(MAX_SPREAD_BANDS)]),
    ("contracts", &[Items(MAX_FUTURES_CONTRACTS)]),
    ("sources", &[Items(MAX_QUOTE_SOURCES)]),
    ("stress_levels", &[Items(MAX_STRESS_LEVELS)]),
    ("profit_fee_curve", &[Items(MAX_CURVE_POINTS)]),
    ("volume_tiers", &[Items(MAX_VOLUME_TIERS)]),
    ("score_tiers", &[Items(MAX_TOXICITY_TIERS)]),
    ("tier_boosts_bps", &[Items(MAX_BOOSTS)]),
    ("checked", &[Items(MAX_BENCHMARK_NAMES), Bound::Bytes(MAX_BENCHMARK_NAME_BYTES)]),
    ("rates", &[Items(MAX_BENCHMARK_RATES)]),
    ("id", &[Bound::Bytes(MAX_CORPORATE_ID_BYTES)]),
    ("advisory", &[Bound::Bytes(MAX_ADVISORY_CHARS)]),
    ("entries", &[Items(MAX_CARRY_ENTRIES)]),
    ("awards", &[Items(MAX_CARRY_ENTRIES)]),
    ("globals", &[Command]),
    ("siblings", &[Items(SIBLINGS)]),
    ("benchmark", &[Bound::Bytes(MAX_BENCHMARK_NAME_BYTES)]),
    ("legacy_deposits", &[Command]),
    ("text", &[Bound::Bytes(4 * MAX_NOTICE_CHARS)]),
];

/// The most bytes a string of `bytes` bytes takes written as a map key: each byte a six-byte escape, and its quotes.
const fn key(bytes: usize) -> usize {
    6 * bytes + 2
}

/// The option surfaces, by underlying and expiry: one for each expiry a listed series has, so at most the series the
/// option bounds let be listed, which take no close-spread ceiling (`Engine::check_option_listing`). In protocol
/// version `V123` and later, each underlying's surfaces are a leaf of their own (`merkle::Lodging`). One underlying may
/// hold them all.
const OPTION_SURFACES: &[Bound] = &[Leaves { key: KEY_U32 }, Entries { most: MAX_SERIES_LIMIT as usize, key: KEY_U64 }];

/// The underlyings that the remaining-state leaf lists for their option surfaces. Each is the underlying of a listed
/// series, so there are at most as many as the markets listed.
const OPTION_UNDERLYINGS: &[Bound] = &[Entries { most: MAX_LISTED_MARKETS, key: KEY_U32 }];

/// An underlying's settlement windows: by expiry time, at most the strikes listed in all, and by kind. In protocol
/// version `V123` and later, each underlying's windows are a leaf of their own (`merkle::Lodging`). One underlying may
/// hold them all.
const BINARY_WINDOWS: &[Bound] =
    &[Leaves { key: KEY_U32 }, Entries { most: MAX_LISTED, key: KEY_U64 }, Entries { most: 2, key: 8 }];

/// An underlying's listing horizons, by expiry kind.
const BINARY_HORIZONS: &[Bound] = &[Entries { most: MAX_UNDERLYINGS, key: KEY_U32 }, Entries { most: 2, key: 8 }];

/// The most bytes a binary's symbol takes: its underlying's, a hyphen, its expiry's date (at most 12 bytes, a year
/// past 9999 signed), a hyphen, its kind's letter, a hyphen, and its strike as a `Fixed` writes it (at most 41).
const BINARY_SYMBOL_BYTES: usize = MAX_SYMBOL_BYTES + 1 + 12 + 1 + 1 + 1 + 41;

/// A custody or staking mirror's reference.
const REFERENCE: &[Bound] = &[Bound::Bytes(MAX_REFERENCE_BYTES)];

/// Every bounded field's bounds: `TABLE`'s, and those of the fields an admin command and a command carry whole.
pub(super) fn table() -> Table {
    let carried = ["AdminCommand", "Command"]
        .into_iter()
        .flat_map(|owner| LISTING_AND_PARAMS.iter().map(move |(field, bounds)| ((owner, *field), *bounds)));
    TABLE.iter().copied().chain(carried).collect()
}

/// The bounds, by the type and field holding them.
const TABLE: &[((&str, &str), &[Bound])] = &[
    // The engine's keyed state: each entry a leaf of its own.
    (("Engine", "accounts"), &[Leaves { key: KEY_ACCOUNT }]),
    (("Engine", "awards"), &[Leaves { key: KEY_U64 }]),
    (("Engine", "corporate_actions"), &[Leaves { key: key(MAX_CORPORATE_ID_BYTES) }]),
    (
        ("Engine", "corporate_refs"),
        &[Leaves { key: key(MAX_CORPORATE_ID_BYTES) }, Bound::Bytes(MAX_CORPORATE_ID_BYTES)],
    ),
    (("Engine", "credited_refs"), &[Leaves { key: key(MAX_REFERENCE_BYTES) }, Bound::Bytes(MAX_REFERENCE_BYTES)]),
    (("Engine", "staking_refs"), &[Leaves { key: key(MAX_REFERENCE_BYTES) }, Bound::Bytes(MAX_REFERENCE_BYTES)]),
    (
        ("Engine", "deposit_transactions"),
        &[Leaves { key: key(MAX_REFERENCE_BYTES) }, Bound::Bytes(MAX_REFERENCE_BYTES)],
    ),
    (("Engine", "deposits"), &[Leaves { key: key(MAX_REFERENCE_BYTES) }]),
    (("Engine", "legacy_deposits"), &[Leaves { key: key(MAX_REFERENCE_BYTES) }]),
    (("Engine", "held_deposits"), &[Leaves { key: key(MAX_REFERENCE_BYTES) }]),
    (("Engine", "pending_deposits"), &[Leaves { key: key(MAX_REFERENCE_BYTES) }]),
    (("Engine", "distributions"), &[Leaves { key: KEY_ACCOUNT }]),
    (("Engine", "eligibility"), &[Leaves { key: KEY_ACCOUNT }]),
    (("Engine", "emission_ledgers"), &[Leaves { key: KEY_ACCOUNT }]),
    (("Engine", "entitlements"), &[Leaves { key: KEY_ACCOUNT }]),
    (("Engine", "period_results"), &[Leaves { key: KEY_ACCOUNT }]),
    (("Engine", "request_nonces"), &[Leaves { key: KEY_ACCOUNT }]),
    (("Engine", "request_buckets"), &[Leaves { key: KEY_ACCOUNT }]),
    (("Engine", "reversed_deposits"), &[Leaves { key: KEY_ACCOUNT }]),
    (("Engine", "session_keys"), &[Leaves { key: KEY_ACCOUNT }]),
    (("Engine", "staked"), &[Leaves { key: KEY_ACCOUNT }]),
    (("Engine", "sub_accounts"), &[Leaves { key: KEY_ACCOUNT }]),
    (("Engine", "toxicity_scores"), &[Leaves { key: KEY_ACCOUNT }]),
    (("Engine", "volumes"), &[Leaves { key: KEY_ACCOUNT }]),
    (("Engine", "markets"), &[Leaves { key: KEY_U32 }]),
    (("Engine", "markout_spreads"), &[Leaves { key: KEY_U32 }]),
    (("Engine", "markouts"), &[Leaves { key: KEY_U64 }]),
    (("Engine", "withdrawal_approvals"), &[Leaves { key: KEY_HASH }]),
    (("Engine", "withdrawal_queue"), &[Leaves { key: KEY_U64 }]),
    (("Account", "positions"), &[Leaves { key: KEY_U32 }]),
    (("Account", "opened_at"), &[Leaves { key: KEY_U32 }]),
    (("Account", "orders"), &[Leaves { key: KEY_U64 }]),
    (("Account", "levels"), &[Leaves { key: KEY_U32 }]),
    (("Account", "binaries"), &[Leaves { key: KEY_U32 }]),
    (("SeniorNotes", "holdings"), &[Leaves { key: KEY_ACCOUNT }]),
    (("SeniorNotes", "queue"), &[Leaves { key: KEY_U64 }]),
    // From `V114`, the collections in leaves of their own (`merkle::relaid`).
    (("OperatorElection", "waiting"), &[Leaves { key: KEY_U64 }]),
    (("DailyTurns", "sets"), &[Leaves { key: KEY_U32 }]),
    (("DailyTurns", "assigned"), &[Leaves { key: KEY_U64 }]),
    (("OperatorFaults", "haircuts"), &[Leaves { key: KEY_ACCOUNT }]),
    (("OperatorFaults", "withheld"), &[Leaves { key: KEY_ACCOUNT }]),
    (("Governance", "pending"), &[Leaves { key: KEY_U64 }]),
    (("DailyTurns", "refused"), &[Leaves { key: KEY_U64 }]),
    (("TimeInOffice", "served"), &[Leaves { key: KEY_ACCOUNT }]),
    // Empty in the remaining-state leaf once the times have moved.
    (("OfficeRest", "served"), &[Entries { most: 0, key: KEY_ACCOUNT }]),
    (("TimeInOffice", "later"), &[Leaves { key: KEY_U64 }]),
    (("BinaryBook", "models"), &[Leaves { key: KEY_U32 }]),
    (("OperatorBounds", "markups"), &[Leaves { key: KEY_U32 }]),
    (("OperatorBounds", "launch_bands"), &[Leaves { key: KEY_U32 }]),
    (("OperatorBounds", "proposed_listings"), &[Leaves { key: KEY_U32 }]),
    (("ReversedDeposits", "deposits"), &[Leaves { key: KEY_U64 }]),
    // From `V119`, the committed custody indexes (`custody_indexes`).
    (("ReceiptCoverage", "pending"), &[Leaves { key: key(MAX_REFERENCE_BYTES) }, Bound::Bytes(MAX_REFERENCE_BYTES)]),
    (("ReceiptCoverage", "holds"), &[Leaves { key: key(MAX_REFERENCE_BYTES) }]),
    (("ReceiptCoverage", "above"), &[Leaves { key: key(MAX_REFERENCE_BYTES) }]),
    // One live receipt at an id from `V38`, whose activation reverses the duplicates an earlier log kept.
    (("ReceiptCoverage", "by_id"), &[Leaves { key: KEY_U64 }, Items(1), Bound::Bytes(MAX_REFERENCE_BYTES)]),
    (("ReceiptCoverage", "missing"), &[Leaves { key: KEY_U64 }]),
    (("ReceiptCoverage", "unheld"), &[Leaves { key: KEY_U64 }]),
    (("CustodyIndexes", "legacy"), &[Leaves { key: KEY_HASH }]),
    (("CustodyIndexes", "tickets"), &[Leaves { key: KEY_U64 }]),
    (("TermsFrontier", "gaps"), &[Items(MAX_EXIT_GAPS)]),
    // The gaps the activation build has named so far, one a unit.
    (("Naming", "gaps"), &[Items(MAX_EXIT_GAPS)]),
    // The build's last item: a receipt's or a legacy credit's reference, or a ticket.
    (("BuildItem", "key"), &[Bound::Bytes(MAX_REFERENCE_BYTES)]),
    // The benchmarks: at most `MAX_BENCHMARK_NAMES` names in all.
    (("Engine", "benchmarks"), &[Entries { most: MAX_BENCHMARK_NAMES, key: key(MAX_BENCHMARK_NAME_BYTES) }]),
    (("Globals", "benchmarks"), &[Entries { most: MAX_BENCHMARK_NAMES, key: key(MAX_BENCHMARK_NAME_BYTES) }]),
    // In protocol version `V123` and later, each benchmark's rates are a leaf of their own (`merkle::Lodging`). One
    // benchmark may hold them all, and the remaining-state leaf lists each benchmark.
    (
        ("Engine", "benchmark_history"),
        &[Leaves { key: key(MAX_BENCHMARK_NAME_BYTES) }, Entries { most: MAX_BENCHMARK_RATES, key: KEY_DATE }],
    ),
    (("Globals", "benchmark_history"), &[Entries { most: MAX_BENCHMARK_NAMES, key: key(MAX_BENCHMARK_NAME_BYTES) }]),
    (("BenchmarkRate", "benchmark"), &[Bound::Bytes(MAX_BENCHMARK_NAME_BYTES)]),
    (("FinancingSpec", "benchmark"), &[Bound::Bytes(MAX_BENCHMARK_NAME_BYTES)]),
    // A listing.
    // A listing's symbol, or a binary's: its underlying's, its expiry's date and kind and its strike (`list_ladder`).
    (("MarketSpec", "symbol"), &[Bound::Bytes(BINARY_SYMBOL_BYTES)]),
    (("MarketSpec", "margin_tiers"), &[Items(MAX_MARGIN_BANDS)]),
    (("MarketSpec", "spread_tiers"), &[Items(MAX_SPREAD_BANDS)]),
    (("MarketSpec", "contracts"), &[Items(MAX_FUTURES_CONTRACTS)]),
    (("MarketSpec", "sources"), &[Items(MAX_QUOTE_SOURCES)]),
    (("ListedSource", "name"), &[Bound::Bytes(MAX_SOURCE_NAME_BYTES)]),
    (("ListedSource", "product"), &[Bound::Bytes(MAX_SYMBOL_BYTES)]),
    (
        ("ListedSource", "contracts"),
        &[Entries { most: MAX_FUTURES_CONTRACTS, key: key(MAX_CONTRACT_CODE_BYTES) }, Bound::Bytes(MAX_SYMBOL_BYTES)],
    ),
    (("Schedule", "windows"), &[Items(MAX_WEEKLY_WINDOWS)]),
    (("Schedule", "closed_dates"), &[Items(MAX_CLOSED_DATES)]),
    (("Schedule", "closures"), &[Items(MAX_DATED_CLOSURES)]),
    (("Schedule", "special_sessions"), &[Items(MAX_SPECIAL_SESSIONS)]),
    (("FuturesContract", "contract"), &[Bound::Bytes(MAX_CONTRACT_CODE_BYTES)]),
    (("BinaryExpiry", "strike_steps_tenths"), &[Items(MAX_STRIKE_STEPS)]),
    (("ListingNotice", "spread_tiers"), &[Items(MAX_SPREAD_BANDS)]),
    (("ListingNotice", "margin_tiers"), &[Items(MAX_MARGIN_BANDS)]),
    (("ListingNotice", "contracts"), &[Items(MAX_FUTURES_CONTRACTS)]),
    (("ListingNotice", "sources"), &[Items(MAX_QUOTE_SOURCES)]),
    (("LaunchBands", "spread_tiers"), &[Items(MAX_SPREAD_BANDS)]),
    (("LaunchBands", "margin_tiers"), &[Items(MAX_MARGIN_BANDS)]),
    // A market's state.
    (("MarketRest", "quotes"), &[Entries { most: MAX_QUOTE_SOURCES, key: key(MAX_SOURCE_NAME_BYTES) }]),
    (("MarketState", "quotes"), &[Entries { most: MAX_QUOTE_SOURCES, key: key(MAX_SOURCE_NAME_BYTES) }]),
    (("FuturesState", "contract"), &[Bound::Bytes(MAX_CONTRACT_CODE_BYTES)]),
    (("FuturesState", "next_quotes"), &[Entries { most: MAX_QUOTE_SOURCES, key: key(MAX_SOURCE_NAME_BYTES) }]),
    (("SourceQuote", "source"), &[Bound::Bytes(MAX_SOURCE_NAME_BYTES)]),
    (("SourceQuote", "contract"), &[Bound::Bytes(MAX_CONTRACT_CODE_BYTES)]),
    // From `V116`, the remaining state's ids of the markets listed: those the ceiling registry holds, the binaries and
    // the option series.
    (("SetCounts", "market_ids"), &[Items(MAX_LISTED_MARKETS + MAX_LISTED + MAX_SERIES_LIMIT as usize)]),
    (("TrailPeaks", "highs"), &[Entries { most: MAX_PEAKS_PER_SIDE, key: KEY_U64 }]),
    (("TrailPeaks", "lows"), &[Entries { most: MAX_PEAKS_PER_SIDE, key: KEY_U64 }]),
    // A benchmark's part with a leaf of its own, by the benchmark's name.
    (("Lodging", "history"), &[Bound::Bytes(MAX_BENCHMARK_NAME_BYTES)]),
    // The parameters, and the remaining-state leaf's view of them in protocol version `V123` and later.
    (("ProtocolParams", "stress_levels"), &[Items(MAX_STRESS_LEVELS)]),
    (("ParamsRest", "stress_levels"), &[Items(MAX_STRESS_LEVELS)]),
    (("ParamsRest", "profit_fee_curve"), &[Items(MAX_CURVE_POINTS)]),
    (("ParamsRest", "volume_tiers"), &[Items(MAX_VOLUME_TIERS)]),
    (("ProtocolParams", "profit_fee_curve"), &[Items(MAX_CURVE_POINTS)]),
    (("ProtocolParams", "volume_tiers"), &[Items(MAX_VOLUME_TIERS)]),
    (("ToxicityParams", "tiers"), &[Items(MAX_TOXICITY_TIERS)]),
    (("ToxicityParams", "score_tiers"), &[Items(MAX_TOXICITY_TIERS)]),
    (("PortfolioGrid", "groups"), &[Items(MAX_GRID_GROUPS)]),
    (("OffsetGroup", "name"), &[Bound::Bytes(MAX_GROUP_NAME_BYTES)]),
    (("OffsetGroup", "members"), &[Items(MAX_GROUP_MEMBERS)]),
    // The parameters' and a notice's; the launch terms each have a leaf of their own (`merkle::relaid`).
    (("BinaryParams", "underlyings"), &[Items(MAX_UNDERLYINGS)]),
    (("BinaryUnderlying", "expiries"), &[Items(MAX_BINARY_EXPIRIES)]),
    (("BinaryUnderlying", "tail_floors"), &[Items(MAX_TAIL_FLOORS)]),
    (("BinaryUnderlying", "vol_ratio_by_life_bps"), &[Items(MAX_VOL_RATIOS)]),
    (("TailFloor", "up_bps"), &[Items(MAX_TAIL_BANDS)]),
    (("TailFloor", "down_bps"), &[Items(MAX_TAIL_BANDS)]),
    (("NoteTerms", "tier_boosts_bps"), &[Items(MAX_BOOSTS)]),
    (("ParamsNotice", "score_tiers"), &[Items(MAX_TOXICITY_TIERS)]),
    (("ParamsNotice", "profit_fee_curve"), &[Items(MAX_CURVE_POINTS)]),
    (("ParamsNotice", "volume_tiers"), &[Items(MAX_VOLUME_TIERS)]),
    (("StressSettings", "levels"), &[Items(MAX_STRESS_LEVELS)]),
    // The bounds the operator and the votes hold the parameters to.
    (("OperatorBounds", "launch_score_tiers"), &[Items(MAX_TOXICITY_TIERS)]),
    (("OperatorBounds", "launch_curve"), &[Items(MAX_CURVE_POINTS)]),
    (("OperatorBounds", "launch_volume_tiers"), &[Items(MAX_VOLUME_TIERS)]),
    (("OperatorBounds", "launch_loss_triggers"), &[Items(MAX_STRESS_LEVELS)]),
    (("OperatorBounds", "capped_dividends"), &[Items(MAX_SHORT_NOTICE_DIVIDENDS)]),
    (("OperatorBoundsRest", "launch_score_tiers"), &[Items(MAX_TOXICITY_TIERS)]),
    (("OperatorBoundsRest", "launch_curve"), &[Items(MAX_CURVE_POINTS)]),
    (("OperatorBoundsRest", "launch_volume_tiers"), &[Items(MAX_VOLUME_TIERS)]),
    (("OperatorBoundsRest", "launch_loss_triggers"), &[Items(MAX_STRESS_LEVELS)]),
    (("OperatorBoundsRest", "capped_dividends"), &[Items(MAX_SHORT_NOTICE_DIVIDENDS)]),
    // The registry holds an entry for at most as many markets as may be listed, the proposed listings one for each of
    // its unlisted markets.
    (("Engine", "close_spread_ceilings"), &[Entries { most: MAX_LISTED_MARKETS, key: KEY_U32 }]),
    (("Globals", "close_spread_ceilings"), &[Entries { most: MAX_LISTED_MARKETS, key: KEY_U32 }]),
    (("Governance", "restrictions"), &[Entries { most: MAX_RESTRICTIONS, key: KEY_U64 }]),
    // A baseline for each market a restriction names.
    (("Governance", "market_baselines"), &[Entries { most: MAX_RESTRICTIONS, key: KEY_U32 }]),
    (("ParamsBaseline", "floor_shares"), &[Entries { most: MAX_GRID_GROUPS, key: key(MAX_GROUP_NAME_BYTES) }]),
    (("Limit", "floor_shares"), &[Entries { most: MAX_GRID_GROUPS, key: key(MAX_GROUP_NAME_BYTES) }]),
    (("Limit", "margin_tiers"), &[Items(MAX_MARGIN_BANDS)]),
    (("MarketBaseline", "margin_tiers"), &[Items(MAX_MARGIN_BANDS)]),
    (("RotationSet", "members"), &[Items(MAX_SET_MEMBERS)]),
    (("RotationSet", "noticed"), &[Entries { most: MAX_SET_MEMBERS, key: KEY_ACCOUNT }]),
    // An account's leaves.
    (("AccountSessionKeys", "keys"), &[Entries { most: MAX_SESSION_KEYS_PER_ACCOUNT, key: KEY_ACCOUNT }]),
    (("AccountVolume", "days"), &[Items(MAX_VOLUME_DAYS)]),
    (("AccountVolume", "opening"), &[Entries { most: MAX_LISTED_MARKETS, key: KEY_U32 }, Items(MAX_OPENING_LOTS)]),
    (("AccountVolume", "closing"), &[Items(MAX_CLOSING_LOTS)]),
    (("Award", "advisory"), &[Bound::Bytes(MAX_ADVISORY_CHARS)]),
    (("Notice", "text"), &[Bound::Bytes(4 * MAX_NOTICE_CHARS)]),
    (("CorporateAction", "id"), &[Bound::Bytes(MAX_CORPORATE_ID_BYTES)]),
    // What a command carries in.
    (("Command", "chain_ref"), REFERENCE),
    (("Command", "quotes"), &[Items(MAX_QUOTE_SOURCES)]),
    (("Command", "moves"), &[Command]),
    (("Command", "ceilings"), &[Items(MAX_LISTED_MARKETS)]),
    (("Command", "specs"), &[Items(MAX_LISTED_MARKETS)]),
    (("Command", "members"), &[Items(MAX_SET_MEMBERS)]),
    // A proposal's bytes, hex with their prefix.
    (("Command", "command_bytes"), &[Bound::Bytes(2 + 2 * MAX_PROPOSAL_BYTES)]),
    (("BinaryUnderlying", "hour_factor_bps"), &[Items(MAX_HOUR_FACTORS)]),
    (("Engine", "options"), OPTION_SURFACES),
    (("Globals", "options"), OPTION_UNDERLYINGS),
    (("HouseLoss", "slots"), &[Items(MAX_SLOTS)]),
    (("HouseLoss", "unpriced_dividends"), &[Entries { most: MAX_LISTED_MARKETS, key: KEY_U32 }]),
    (("StressState", "move_window"), &[Items(MAX_MOVE_BUCKETS)]),
    (("MarkoutSpread", "squares"), &[Items(MARKOUT_SQUARES)]),
    (("VolLevel", "history"), &[Items(VOL_HISTORY)]),
    // From `V114` at most `MAX_UNDERLYINGS` underlyings hold binary state: those the parameters name and those of the
    // series listed, which list only for the parameters' (`Engine::check_binary_underlyings`).
    (("BinaryBook", "windows"), BINARY_WINDOWS),
    (("BinaryBookRest", "windows"), &[Entries { most: MAX_UNDERLYINGS, key: KEY_U32 }]),
    (("BinaryBook", "listed_until"), BINARY_HORIZONS),
    (("BinaryBookRest", "listed_until"), BINARY_HORIZONS),
    (("BinaryBook", "levels"), &[Leaves { key: KEY_U32 }]),
    (("BinaryBookRest", "levels"), &[Entries { most: MAX_UNDERLYINGS, key: KEY_U32 }]),
    (("BinaryBook", "week_steps"), &[Entries { most: MAX_UNDERLYINGS, key: KEY_U32 }]),
    (("BinaryBookRest", "week_steps"), &[Entries { most: MAX_UNDERLYINGS, key: KEY_U32 }]),
    (("MarketState", "resting"), &[Leaves { key: KEY_U64 }]),
    (("MarketState", "binary_holders"), &[Leaves { key: KEY_ACCOUNT }]),
    (("AccountVolume", "early"), &[Items(MAX_LISTED_MARKETS * MAX_OPENING_LOTS + MAX_CLOSING_LOTS)]),
    (("CorporateEntitlement", "failure"), &[Bound::Bytes(CORPORATE_FAILURE_BYTES)]),
    // From `V118` a capture's holders each have a leaf of its own, and an action keeps no snapshot once the version's
    // activation has split the ones captured before it.
    (("CorporateEntitlement", "quantities"), &[Entries { most: 0, key: KEY_ACCOUNT }]),
    (("Engine", "corporate_holdings"), &[Leaves { key: key(MAX_CORPORATE_ID_BYTES) }, Leaves { key: KEY_ACCOUNT }]),
    (("SnapshotSplit", "action"), &[Bound::Bytes(MAX_CORPORATE_ID_BYTES)]),
    (("AccessDeposit", "chain_ref"), REFERENCE),
    (("ReversedDeposit", "transaction"), REFERENCE),
    (("LegacyDeposit", "chain_ref"), REFERENCE),
    (("AdminCommand", "ceilings"), &[Items(MAX_LISTED_MARKETS)]),
    (("AdminCommand", "specs"), &[Items(MAX_LISTED_MARKETS)]),
    (("MultiOrderRequest", "legs"), &[Items(MAX_MULTI_LEGS)]),
    // One for each market listed: those the ceiling registry holds, the binaries and the option series.
    (("CloseAllRequest", "closes"), &[Items(MAX_LISTED_MARKETS + MAX_LISTED + MAX_SERIES_LIMIT as usize)]),
    (("CarriedBalance", "siblings"), &[Items(SIBLINGS)]),
    (("CarriedAward", "siblings"), &[Items(SIBLINGS)]),
    (("AbsenceProof", "siblings"), &[Items(SIBLINGS)]),
];
