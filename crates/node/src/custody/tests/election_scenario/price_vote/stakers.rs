//! The scenario's stakers, each running the voter `engine vote` runs: its own key, staked and funded with gas, its own
//! data directory, whose copy of the log is the node's log directory, the release's node config (`config/dev.toml`,
//! whose `[feeds.venues]` names Coinbase's BTC-USD for market 1), its own stand-in for Coinbase, and the custody quorum
//! it reads and sends through.

use std::path::Path;
use std::time::Duration;

use alloy::primitives::{Address, U256};
use k256::ecdsa::SigningKey;

use super::super::chain::Chain;
use super::super::monkey;
use super::venue::Venue;
use crate::config::{CustodySection, OutboxSection};
use crate::custody::WatchReader;
use crate::test_support::{DEV_CONFIG, scratch_dir};
use crate::vote::{PublicSource, SourcesSection, Voter, VoterSection};
use crate::watch::availability::Account;

/// A staker and the voter it runs.
pub(super) struct Staker {
    pub(super) address: Address,
    /// Its stake, in MONKEY base units, which is its weight in every challenge the scenario opens.
    pub(super) stake: U256,
    pub(super) venue: Venue,
    voter: Voter<WatchReader>,
}

impl Staker {
    /// The staker whose key is 32 bytes of `seed`: funded with gas, staking `stake` MONKEY, and running a voter over the
    /// price vote `contract`, read through `custody` at the block `log_heads` agrees, with the log in `copy`.
    pub(super) async fn start(
        chain: &Chain,
        custody: &CustodySection,
        (contract, log_heads): (Address, Address),
        copy: &Path,
        (seed, stake): (u8, u64),
    ) -> Self {
        Self::start_reading(chain, custody, (contract, log_heads), copy, (seed, stake), None).await
    }

    /// Runs `start`, with the voter also reading Kraken's published history from `kraken`, the origin of a stand-in,
    /// when one is given.
    pub(super) async fn start_reading(
        chain: &Chain,
        custody: &CustodySection,
        (contract, log_heads): (Address, Address),
        copy: &Path,
        (seed, stake): (u8, u64),
        kraken: Option<&str>,
    ) -> Self {
        let key = SigningKey::from_slice(&[seed; 32]).expect("a staker's key");
        let account = Account::from_key(key.clone(), 31_337);
        let address = account.address;
        // Anvil signs the stake for it; the voter signs its own calls.
        chain.impersonate(address).await;
        chain.stake(address, monkey(stake)).await;
        let venue = Venue::serve().await;
        let dir = scratch_dir(&format!("price-voter-{seed:02x}"));
        std::fs::create_dir_all(&dir).expect("the voter's data directory");
        // The watcher keeps its copy at `<data_dir>/copy`, marked checked once every byte of it has replayed; here it is
        // the node's own log, which the node checks as it writes it, marked once.
        std::os::unix::fs::symlink(copy, dir.join("copy")).expect("the copy");
        let mark = copy.join(crate::standby::backfill::CHECKED);
        if !mark.exists() {
            std::fs::File::create(&mark).expect("the copy's mark");
        }
        std::fs::write(dir.join("vote.key"), hex::encode(key.to_bytes())).expect("the voter's key file");
        let section = VoterSection {
            contract,
            key_file: dir.join("vote.key"),
            node_config: DEV_CONFIG.into(),
            sources: SourcesSection {
                coinbase: Some(PublicSource { base_url: venue.url.clone() }),
                kraken: kraken.map(|url| PublicSource { base_url: url.to_owned() }),
                ..SourcesSection::default()
            },
            poll_interval: Duration::from_secs(1),
            min_balance: U256::from(10_000_000_000_000_000u64),
            outbox: OutboxSection {
                dir: dir.join("vote-alerts"),
                max_pages: 16,
                max_bytes: 1 << 20,
                max_age: Duration::from_secs(60),
            },
            metrics: None,
        };
        let reader = WatchReader::connect_as(custody, log_heads, "vote").expect("the voter's custody quorum");
        let voter = Voter::open(&section, &dir, account, reader).expect("the voter opens");
        Self { address, stake: monkey(stake), venue, voter }
    }
}

/// One poll of each staker's voter, in turn.
pub(super) async fn poll(stakers: &mut [Staker]) {
    for staker in stakers {
        staker.voter.step().await;
    }
}
