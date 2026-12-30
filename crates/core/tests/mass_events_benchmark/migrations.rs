//! Each version whose activation walks a population, activated on the launch book from the version before it, whole
//! and unit by unit, to the same events, root and entry digest, each walk taking one member of what it walks a unit,
//! counted from the book's encoding. The book is built
//! at the latest version, as the production genesis lists under no early one, then given a stake for every account
//! and every second account as the sub-account of the one before, and set back to the version before each, so each
//! activation runs its own version's migration over the book's accounts, markets, session keys, credited references,
//! markouts, stakes and sub-accounts.

use std::fmt;

use engine_core::Engine;
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::event::Event;
use engine_core::machine::MigrationStep;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;
use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use crate::common::launch_book::{Mix, NamedCounts, build};
use crate::common::micro::{entry_digest, step_through};
use crate::common::walks::assert_walks;
use crate::report::timed;
use crate::support::accounts;

const NAMED: NamedCounts = NamedCounts { adders: 1, openers: 0, closeouts: 0 };

/// Each version whose activation walks a population, after the version before it: `V20`'s the credited references it
/// checks starting deposit finality, the accounts of `V22`, `V54`, `V55` and `V59`, `V42`'s session keys, `V90`'s
/// stakes, one for each account, `V98`'s sub-accounts, the markets of `V13`, `V21`, `V46`, `V52`, `V60`, `V76`, `V79`,
/// `V97` and `V103`, `V123`'s parts of the remaining state, one a unit after its migration, and the receipts, markouts
/// and bound listings of the rest, which the book holds none of. `V127` visits each market with a pending listing
/// notice, launch bands or a proposed listing, one in each unit, and moves the market's notice where there is one.
/// The book holds no notice, so `V127`'s activation moves none.
const ACTIVATIONS: [(ProtocolVersion, ProtocolVersion); 27] = {
    use ProtocolVersion as V;
    [
        (V::V10, V::V11),
        (V::V12, V::V13),
        (V::V19, V::V20),
        (V::V20, V::V21),
        (V::V21, V::V22),
        (V::V25, V::V26),
        (V::V37, V::V38),
        (V::V41, V::V42),
        (V::V45, V::V46),
        (V::V51, V::V52),
        (V::V53, V::V54),
        (V::V54, V::V55),
        (V::V57, V::V58),
        (V::V58, V::V59),
        (V::V59, V::V60),
        (V::V62, V::V63),
        (V::V75, V::V76),
        (V::V76, V::V77),
        (V::V78, V::V79),
        (V::V89, V::V90),
        (V::V90, V::V91),
        (V::V96, V::V97),
        (V::V97, V::V98),
        (V::V102, V::V103),
        (V::V112, V::V113),
        (V::V122, V::V123),
        (V::V126, V::V127),
    ]
};

/// The most entries one unit of an activation reads beyond the listed markets and their bounds. A unit that checks
/// the listed markets reads each one whole. It may also read each market's bounds, which are a leaf of their own and
/// so a read of their own.
const READ_BEYOND_MARKETS: u64 = 8;

/// Activates each of `ACTIVATIONS` on the book set back to the version before it, whole and unit by unit, printing
/// `MASS activation_steps` with its units, largest read and times, and holding each walk to a unit for each member of
/// what it walks (`assert_walks`, and `V20`'s walk of the credited references). No unit may read more than the
/// markets, their bounds and a few entries besides. The engine copies are decoded from the book's encoding, so each
/// starts from the same state.
#[test]
#[ignore = "100k-account benchmark: run in an isolated CPU window"]
fn mass_activation_steps() {
    let latest = version_field(ProtocolVersion::LATEST);
    let text = {
        let book = build(&Mix::proposal(accounts()), NAMED);
        let ids: Vec<AccountId> = book.h.engine.accounts().keys().copied().collect();
        let text = serde_json::to_string(&book.h.engine).expect("encoding");
        assert_eq!(text.matches(&latest).count(), 1, "the encoding names the version in force once");
        with_stakes_and_sub_accounts(text, &latest, &ids)
    };
    let collections: Collections = serde_json::from_str(&text).expect("the encoding's collections");
    for (before, version) in ACTIVATIONS {
        let at = text.replacen(&latest, &version_field(before), 1);
        let (mut whole, mut stepped) = (decoded(&at), decoded(&at));
        drop(at);
        let (accounts, markets) = (whole.accounts().len() as u64, whole.markets().len() as u64);
        let seq = whole.last_seq().map_or(0, |seq| seq + 1);
        let activation =
            Sequenced { seq, ts: whole.now() + 1, cmd: Command::Admin(AdminCommand::ActivateProtocol { version }) };
        let (events, whole_us) = timed(|| whole.apply(&activation).expect("in sequence"));
        let (units, units_us) = timed(|| step_through(&mut stepped, &activation, None, true, false));
        assert_eq!(units.events, events, "{version:?}");
        assert_eq!(stepped.state_root(), whole.state_root(), "{version:?}");
        assert_eq!(units.digest, entry_digest(&activation, &events, None, true), "{version:?}");
        assert!(events.contains(&Event::AdminApplied), "{version:?} applies over the book: {events:?}");
        assert_eq!(whole.protocol_version(), version);
        let by_step = &units.migration_units;
        let staking = collections.staking.is_some();
        assert_walks(
            by_step,
            (before, version),
            staking,
            |walked| collections.entries(walked),
            &format!("{version:?}"),
        );
        let starts_finality = before < ProtocolVersion::V20 && version >= ProtocolVersion::V20;
        let credited = if starts_finality { Some(collections.credited_refs.0) } else { None };
        assert_eq!(by_step.get(&MigrationStep::LegacyCredits).copied(), credited, "{version:?}'s credited references");
        let bound = 2 * markets + READ_BEYOND_MARKETS;
        assert!(units.largest_read <= bound, "{version:?} reads {}, over {bound}", units.largest_read);
        println!(
            "MASS activation_steps version={version:?} accounts={accounts} units={} largest_read={} \
             whole_us={whole_us} units_us={units_us}",
            units.units, units.largest_read,
        );
    }
}

/// `text`, an engine's encoding with no stake or sub-account that names its version once as `version`, with a stake
/// for each of `accounts` and each second one of them the sub-account of the one before it.
fn with_stakes_and_sub_accounts(text: String, version: &str, accounts: &[AccountId]) -> String {
    for field in ["\"staked\":", "\"sub_accounts\":"] {
        assert!(!text.contains(field), "the book holds no {field}");
    }
    let json = |account: &AccountId| serde_json::to_string(account).expect("an address encodes");
    let staked: Vec<String> =
        accounts.iter().map(|account| format!("{}:\"1000000000000000000\"", json(account))).collect();
    let subs: Vec<String> = (accounts.as_chunks::<2>().0.iter())
        .map(|[owner, sub]| format!("{}:{{\"owner\":{},\"index\":0}}", json(sub), json(owner)))
        .collect();
    let fields = format!("\"staked\":{{{}}},\"sub_accounts\":{{{}}},", staked.join(","), subs.join(","));
    let at = text.find(version).expect("the encoding names its version");
    format!("{}{fields}{}", &text[..at], &text[at..])
}

/// The engine's encoding of `version` in force.
fn version_field(version: ProtocolVersion) -> String {
    format!("\"protocol_version\":{}", serde_json::to_string(&version).expect("a version encodes"))
}

/// The entries of each collection a walk takes, read from the engine's encoding without decoding them.
#[derive(Deserialize)]
struct Collections {
    #[serde(default)]
    markets: Entries,
    #[serde(default)]
    accounts: Entries,
    #[serde(default)]
    credited_refs: Entries,
    #[serde(default)]
    markouts: Entries,
    #[serde(default)]
    deposits: Entries,
    #[serde(default)]
    staked: Entries,
    #[serde(default)]
    session_keys: Entries,
    #[serde(default)]
    markout_spreads: Entries,
    #[serde(default)]
    sub_accounts: Entries,
    #[serde(default)]
    held_deposits: Entries,
    #[serde(default)]
    pending_deposits: Entries,
    #[serde(default)]
    operator_bounds: Bounds,
    #[serde(default)]
    staking: Option<IgnoredAny>,
}

#[derive(Default, Deserialize)]
struct Bounds {
    #[serde(default)]
    proposed_listings: Entries,
}

impl Collections {
    /// The entries of the collection at `pointer`, as `WALKS` names it.
    fn entries(&self, pointer: &str) -> u64 {
        let entries = match pointer {
            "/markets" => &self.markets,
            "/accounts" => &self.accounts,
            "/markouts" => &self.markouts,
            "/deposits" => &self.deposits,
            "/staked" => &self.staked,
            "/session_keys" => &self.session_keys,
            "/markout_spreads" => &self.markout_spreads,
            "/sub_accounts" => &self.sub_accounts,
            "/held_deposits" => &self.held_deposits,
            "/pending_deposits" => &self.pending_deposits,
            "/operator_bounds/proposed_listings" => &self.operator_bounds.proposed_listings,
            other => panic!("the benchmark counts no {other}"),
        };
        entries.0
    }
}

/// How many entries a map or a list holds, none for one left out or null.
#[derive(Default)]
struct Entries(u64);

impl<'de> Deserialize<'de> for Entries {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Counter;
        impl<'de> Visitor<'de> for Counter {
            type Value = Entries;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map or a list")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Entries, A::Error> {
                let mut entries = 0;
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {
                    entries += 1;
                }
                Ok(Entries(entries))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Entries, A::Error> {
                let mut entries = 0;
                while seq.next_element::<IgnoredAny>()?.is_some() {
                    entries += 1;
                }
                Ok(Entries(entries))
            }
            fn visit_unit<E>(self) -> Result<Entries, E> {
                Ok(Entries(0))
            }
        }
        deserializer.deserialize_any(Counter)
    }
}

/// An engine from `text`, its derived indexes rebuilt as recovery rebuilds them.
fn decoded(text: &str) -> Engine {
    let mut engine: Engine = serde_json::from_str(text).expect("decoding");
    engine.restore_indexes();
    engine
}
