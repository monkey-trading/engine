//! Each version whose activation walks a population, activated on the launch book from the version before it, whole
//! and unit by unit, to the same events, root and entry digest, each walk taking one member a unit. The book is built
//! at the latest version, as the production genesis lists under no early one, then given a stake for every account
//! and every second account as the sub-account of the one before, and set back to the version before each, so each
//! activation runs its own version's migration over the book's accounts, markets, session keys, credited references,
//! markouts, stakes and sub-accounts.

use engine_core::Engine;
use engine_core::command::{AdminCommand, Command, Sequenced};
use engine_core::event::Event;
use engine_core::protocol::ProtocolVersion;
use engine_core::types::AccountId;

use crate::common::launch_book::{Mix, NamedCounts, build};
use crate::common::micro::{entry_digest, step_through};
use crate::report::timed;
use crate::support::accounts;

const NAMED: NamedCounts = NamedCounts { adders: 1, openers: 0, closeouts: 0 };

/// What a walk takes one of a unit, so an activation takes at least that many units.
#[derive(Clone, Copy, Debug)]
enum Walked {
    Accounts,
    /// Every second account, as the book's sub-accounts.
    SubAccounts,
    Markets,
    /// A collection the launch book holds none of, whose walk the case runs empty.
    Empty,
}

/// Each version whose activation walks a population, after the version before it, and what its walk takes: the
/// credited references `V20` checks starting deposit finality, the accounts of `V22`, `V54`, `V55` and `V59`, `V42`'s
/// session keys and `V90`'s stakes, one for each account, `V98`'s sub-accounts, the markets of `V13`, `V21`, `V46`,
/// `V52`, `V60`, `V76`, `V79`, `V97` and `V103`, and the receipts, markouts and bound listings of the rest.
const ACTIVATIONS: [(ProtocolVersion, ProtocolVersion, Walked); 25] = {
    use ProtocolVersion as V;
    use Walked::*;
    [
        (V::V10, V::V11, Empty),
        (V::V12, V::V13, Markets),
        (V::V19, V::V20, Accounts),
        (V::V20, V::V21, Markets),
        (V::V21, V::V22, Accounts),
        (V::V25, V::V26, Empty),
        (V::V37, V::V38, Empty),
        (V::V41, V::V42, Accounts),
        (V::V45, V::V46, Markets),
        (V::V51, V::V52, Markets),
        (V::V53, V::V54, Accounts),
        (V::V54, V::V55, Accounts),
        (V::V57, V::V58, Empty),
        (V::V58, V::V59, Accounts),
        (V::V59, V::V60, Markets),
        (V::V62, V::V63, Empty),
        (V::V75, V::V76, Markets),
        (V::V76, V::V77, Empty),
        (V::V78, V::V79, Markets),
        (V::V89, V::V90, Accounts),
        (V::V90, V::V91, Empty),
        (V::V96, V::V97, Markets),
        (V::V97, V::V98, SubAccounts),
        (V::V102, V::V103, Markets),
        (V::V112, V::V113, Empty),
    ]
};

/// The most entries one unit of an activation reads beyond the listed markets, which its checks read whole.
const READ_BEYOND_MARKETS: u64 = 8;

/// Activates each of `ACTIVATIONS` on the book set back to the version before it, whole and unit by unit, printing
/// `MASS activation_steps` with its units, largest read and times, and holding each to at least a unit for each member
/// it walks and to no unit reading more than the markets and a few entries besides. The engine copies are decoded
/// from the book's encoding, so each starts from the same state.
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
    for (before, version, walked) in ACTIVATIONS {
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
        let members = match walked {
            Walked::Accounts => accounts,
            Walked::SubAccounts => accounts / 2,
            Walked::Markets => markets,
            Walked::Empty => 0,
        };
        assert!(units.units > members, "{version:?} takes {} units for {members} members", units.units);
        assert!(units.largest_read <= markets + READ_BEYOND_MARKETS, "{version:?} reads {}", units.largest_read);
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

/// An engine from `text`, its derived indexes rebuilt as recovery rebuilds them.
fn decoded(text: &str) -> Engine {
    let mut engine: Engine = serde_json::from_str(text).expect("decoding");
    engine.restore_indexes();
    engine
}
