//! The watcher's submitting account: a secp256k1 key read once from the file its config names, never logged, the
//! EIP-1559 transactions it signs, and its balance against the configured minimum. A transaction is signed in full
//! before it is sent, so the bytes and the hash a proof's progress keeps are the ones the chain sees, and a restart
//! sends the same bytes again.

use std::fmt;
use std::path::Path;

use alloy::consensus::{SignableTransaction, TxEip1559, TxEnvelope};
use alloy::eips::{Decodable2718, Encodable2718};
use alloy::primitives::utils::format_ether;
use alloy::primitives::{Address, B256, Bytes, Signature, TxKind, U256};
use anyhow::Context;
use k256::ecdsa::SigningKey;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use tracing::{debug, info, warn};

use crate::custody::Observed;
use crate::watch::chain::WatchChain;
use crate::watch::prove::BALANCE_EVERY;

/// The submitting account.
pub(crate) struct Account {
    key: SigningKey,
    pub address: Address,
    chain_id: u64,
}

/// A signed transaction as it was sent: its hash, its nonce and its bytes, and the hashes of the transactions it
/// replaced at the same nonce, any of which may still land.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Sent {
    pub hash: B256,
    pub nonce: u64,
    pub raw: Bytes,
    #[serde(default)]
    pub superseded: Vec<B256>,
}

/// What a transaction pays for gas: its fee cap and priority fee, in wei, and its gas limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Gas {
    pub max_fee: u128,
    pub priority: u128,
    pub limit: u64,
}

impl fmt::Debug for Account {
    /// The address alone: the key is never printed.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Account").field("address", &self.address).field("chain_id", &self.chain_id).finish()
    }
}

impl Account {
    /// The account whose key the file at `path` holds in hex, signing for chain `chain_id`.
    /// Error cases:
    /// - the file cannot be read, or does not hold a secp256k1 private key in hex; the error names the file alone
    pub(crate) fn load(path: &Path, chain_id: u64) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        // The error names neither the key nor the bytes that failed to parse.
        let key = hex::decode(text.trim().trim_start_matches("0x"))
            .ok()
            .and_then(|bytes| SigningKey::from_slice(&bytes).ok())
            .with_context(|| format!("{} does not hold a secp256k1 private key in hex", path.display()))?;
        let address = Address::from(engine_core::eip712::address(key.verifying_key()).0);
        Ok(Self { key, address, chain_id })
    }

    /// The chain the account signs for.
    pub(crate) fn chain_id(&self) -> u64 {
        self.chain_id
    }

    /// The account of `key`, for tests.
    #[cfg(test)]
    pub(crate) fn from_key(key: SigningKey, chain_id: u64) -> Self {
        let address = Address::from(engine_core::eip712::address(key.verifying_key()).0);
        Self { key, address, chain_id }
    }

    /// Signs a call of `input` to `to` at `nonce`, paying `gas`.
    pub(crate) fn sign(&self, nonce: u64, gas: Gas, to: Address, input: Bytes) -> Sent {
        let tx = TxEip1559 {
            chain_id: self.chain_id,
            nonce,
            gas_limit: gas.limit,
            max_fee_per_gas: gas.max_fee,
            max_priority_fee_per_gas: gas.priority,
            to: TxKind::Call(to),
            value: U256::ZERO,
            access_list: Default::default(),
            input,
        };
        self.signed(tx, Vec::new())
    }

    /// `sent` signed again at its nonce, call and gas limit with the fees `max_fee` and `priority`, which replaces it
    /// once it pays more: it and every transaction it replaced stay among the hashes that may land.
    /// Error cases:
    /// - `sent` is not an EIP-1559 transaction
    pub(crate) fn resign(&self, sent: &Sent, (max_fee, priority): (u128, u128)) -> anyhow::Result<Sent> {
        let mut tx = eip1559(sent)?;
        (tx.max_fee_per_gas, tx.max_priority_fee_per_gas) = (max_fee, priority);
        let mut superseded = sent.superseded.clone();
        superseded.push(sent.hash);
        Ok(self.signed(tx, superseded))
    }

    /// What `sent` pays for gas: its fee cap, its priority fee and its gas limit.
    /// Error cases:
    /// - `sent` is not an EIP-1559 transaction
    pub(crate) fn gas_of(sent: &Sent) -> anyhow::Result<Gas> {
        let tx = eip1559(sent)?;
        Ok(Gas { max_fee: tx.max_fee_per_gas, priority: tx.max_priority_fee_per_gas, limit: tx.gas_limit })
    }

    /// The contract `sent` calls and its input; none for bytes that hold no EIP-1559 call.
    pub(crate) fn call_of(sent: &Sent) -> Option<(Address, Bytes)> {
        let tx = eip1559(sent).ok()?;
        let TxKind::Call(to) = tx.to else { return None };
        Some((to, tx.input))
    }

    /// `tx` signed, replacing the transactions `superseded` names.
    #[expect(
        clippy::disallowed_methods,
        reason = "an Ethereum transaction takes a secp256k1 signature alone: the chain checks no other, and the key \
                  is the watcher's own account, not the enclave's"
    )]
    fn signed(&self, tx: TxEip1559, superseded: Vec<B256>) -> Sent {
        let nonce = tx.nonce;
        let signed = engine_core::eip712::sign(&self.key, &tx.signature_hash());
        let signature =
            Signature::new(U256::from_be_slice(&signed[..32]), U256::from_be_slice(&signed[32..64]), signed[64] == 28);
        let signed = tx.into_signed(signature);
        Sent { hash: *signed.hash(), nonce, raw: signed.encoded_2718().into(), superseded }
    }
}

impl crate::watch::prove::Prover {
    /// Reads the submitting account's balance when it is due, at every poll while it may be low, and warns while it is
    /// below the minimum.
    pub(crate) async fn check_balance(&mut self, chain: &impl WatchChain, observed: &Observed) {
        if !self.low && self.balance_read.is_some_and(|at| at.elapsed() < BALANCE_EVERY) {
            return;
        }
        let balance = match chain.balance(observed.at, self.account.address).await {
            Ok(balance) => balance,
            Err(e) => {
                debug!("the submitting account's balance could not be read: {e:#}");
                return;
            }
        };
        self.balance_read = Some(Instant::now());
        self.balance = Some((balance, Instant::now()));
        let ether = format_ether(balance);
        if balance < self.min_balance {
            self.low = true;
            warn!(
                alert = "watch_balance_low",
                account = %self.account.address,
                "the watcher's submitting account holds {ether} ETH, below {}: a proof it cannot pay gas for waits",
                format_ether(self.min_balance)
            );
        } else if std::mem::take(&mut self.low) {
            let account = self.account.address;
            info!(alert_resolved = "watch_balance_low", %account, "the submitting account holds {ether} ETH");
        }
    }
}

impl crate::watch::prove::Prover {
    /// Returns the submitting account, the balance that the last read found, none before one, and the balance below
    /// which `watch_balance_low` fires, for the watcher's status.
    pub(crate) fn funds(&self) -> (Address, Option<U256>, U256) {
        (self.account.address, self.balance.map(|(balance, _)| balance), self.min_balance)
    }

    /// Returns why proving is failing, for the watcher's status, or none while it works. Proving fails while a fault
    /// proof's or an input proof's `watch_proof_failed` episode may be open. That includes an episode that a posting
    /// whose signed form cannot be read opened. Proving also fails while no read of the account's balance has
    /// succeeded for two of the reads' intervals, which is 10 minutes. A reader could not then tell whether the account
    /// can pay for a strike.
    pub(crate) fn failing(&self) -> Option<String> {
        if let Some(epoch) = self.failing.keys().next() {
            return Some(format!("the proof of signer epoch {epoch} failed, and is tried again"));
        }
        let unreadable = self.unreadable.iter().find_map(|((seq, _), search)| Some((seq, search.paged_under()?)));
        if let Some((seq, epoch)) = unreadable {
            return Some(format!(
                "the signed form of checkpoint {seq} cannot be read, so the proof of signer epoch {epoch} waits"
            ));
        }
        if let Some(epoch) = self.inputs.as_ref().and_then(|inputs| inputs.failing_epoch()) {
            return Some(format!("the input proof of signer epoch {epoch} failed, and is tried again"));
        }
        let read = self.balance.is_some_and(|(_, at)| at.elapsed() <= 2 * BALANCE_EVERY);
        (!read).then(|| "the submitting account's balance has not been read for two intervals".to_owned())
    }
}

/// The EIP-1559 transaction `sent` holds.
/// Error cases:
/// - its bytes hold another or no transaction
fn eip1559(sent: &Sent) -> anyhow::Result<TxEip1559> {
    let decoded = TxEnvelope::decode_2718(&mut sent.raw.as_ref()).context("decoding a kept transaction")?;
    let TxEnvelope::Eip1559(signed) = decoded else { anyhow::bail!("a kept transaction is not EIP-1559") };
    Ok(signed.tx().clone())
}

impl Gas {
    /// What a transaction of gas limit `limit` pays when the chain's gas price is `price` and its suggested priority
    /// fee `priority`: a fee cap of twice the price, so a rise in the base fee before it lands does not strand it.
    pub(crate) fn at(price: u128, priority: u128, limit: u64) -> Self {
        Gas { max_fee: price.saturating_mul(2).saturating_add(priority), priority, limit }
    }
}

#[cfg(test)]
mod tests {
    use alloy::primitives::address;

    use super::*;

    #[test]
    fn a_signed_call_decodes_to_the_call_and_recovers_the_accounts_address() {
        let account = Account::from_key(SigningKey::from_slice(&[0x77; 32]).unwrap(), 31_337);
        let to = address!("0x1111111111111111111111111111111111111111");
        let gas = Gas::at(100, 3, 21_000);
        let sent = account.sign(9, gas, to, Bytes::from_static(b"\x01\x02"));
        let decoded = TxEnvelope::decode_2718(&mut sent.raw.as_ref()).expect("a typed transaction");
        let TxEnvelope::Eip1559(signed) = &decoded else { panic!("an EIP-1559 transaction") };
        assert_eq!(*signed.hash(), sent.hash, "the hash kept is the one the chain computes");
        let tx = signed.tx();
        assert_eq!((tx.chain_id, tx.nonce, tx.gas_limit), (31_337, 9, 21_000));
        assert_eq!((tx.max_fee_per_gas, tx.max_priority_fee_per_gas), (203, 3));
        assert_eq!((tx.to, tx.input.clone()), (TxKind::Call(to), Bytes::from_static(b"\x01\x02")));
        let signature = engine_core::eip712::Signature::from(signed.signature().as_bytes());
        let signer = engine_core::eip712::recover(&tx.signature_hash(), &signature).expect("the signature recovers");
        assert_eq!(Address::from(signer.0), account.address);
    }

    #[test]
    fn a_transaction_signed_again_keeps_its_nonce_and_call_pays_the_new_fees_and_remembers_what_it_replaced() {
        let account = Account::from_key(SigningKey::from_slice(&[0x77; 32]).unwrap(), 31_337);
        let to = address!("0x1111111111111111111111111111111111111111");
        let first = account.sign(4, Gas::at(100, 1, 50_000), to, Bytes::from_static(b"\x09"));
        let second = account.resign(&first, (900, 7)).unwrap();
        let third = account.resign(&second, (2_000, 9)).unwrap();
        assert_eq!(Account::gas_of(&third).unwrap(), Gas { max_fee: 2_000, priority: 9, limit: 50_000 });
        assert_eq!(third.superseded, [first.hash, second.hash], "every replaced transaction may still land");
        let tx = eip1559(&third).unwrap();
        assert_eq!((tx.nonce, tx.gas_limit, tx.to), (4, 50_000, TxKind::Call(to)));
        assert_eq!(tx.input, Bytes::from_static(b"\x09"));
        assert_ne!(third.hash, first.hash);
    }

    /// Proving fails, for the watcher's status, until the account's balance has been read. Proving also fails while a
    /// proof has failed. Proving also fails while the episode of a posting whose signed form cannot be read is open.
    #[test]
    fn proving_fails_while_its_balance_is_unread_or_a_proof_has_failed() {
        let dir = crate::test_support::scratch_dir("watch-prove-failing");
        std::fs::create_dir_all(&dir).unwrap();
        let key_file = dir.join("key");
        std::fs::write(&key_file, format!("0x{}", "55".repeat(32))).unwrap();
        let section = crate::watch::config::ProveSection {
            fault_proof: Address::repeat_byte(0xf1),
            key_file,
            recipient: Address::repeat_byte(0xaa),
            min_balance: U256::from(1),
            client: None,
        };
        let deployment = (31_337, Address::repeat_byte(2), Address::ZERO);
        let mut prover = crate::watch::prove::Prover::open(&section, deployment, (1_000, 0), &dir, &[]).unwrap();
        assert!(prover.failing().is_some_and(|why| why.contains("has not been read")), "{:?}", prover.failing());
        prover.balance = Some((U256::from(5), Instant::now()));
        assert_eq!(prover.failing(), None);
        assert_eq!(prover.funds().1, Some(U256::from(5)));
        prover.failing.insert(3, Instant::now());
        assert!(prover.failing().is_some_and(|why| why.contains("signer epoch 3")), "{:?}", prover.failing());
        prover.resolve(3, "the proof landed");
        assert_eq!(prover.failing(), None);

        // A posting whose signed form cannot be read fails proving once it has paged, until its epoch's episode ends.
        let mut search = crate::watch::prove::search::Search::new();
        prover.unreadable.insert((12, B256::repeat_byte(1)), search);
        assert_eq!(prover.failing(), None, "a search that has not paged yet");
        assert!(search.page_due(4));
        prover.unreadable.insert((12, B256::repeat_byte(1)), search);
        let why = prover.failing().expect("the unreadable posting paged");
        assert_eq!(why, "the signed form of checkpoint 12 cannot be read, so the proof of signer epoch 4 waits");
        prover.resolve(4, "nothing is left to prove");
        assert_eq!(prover.failing(), None);
    }

    #[test]
    fn a_key_file_loads_its_account_and_a_file_that_is_not_one_is_refused_without_its_contents() {
        let dir = crate::test_support::scratch_dir("watch-prove-key");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("key");
        std::fs::write(&path, format!("0x{}\n", "77".repeat(32))).unwrap();
        let loaded = Account::load(&path, 1).unwrap();
        assert_eq!(loaded.address, Account::from_key(SigningKey::from_slice(&[0x77; 32]).unwrap(), 1).address);
        assert!(!format!("{loaded:?}").contains(&"77".repeat(32)), "the key is never printed");
        std::fs::write(&path, "not-a-key-zzzz").unwrap();
        let refused = format!("{:#}", Account::load(&path, 1).unwrap_err());
        assert!(refused.contains("does not hold a secp256k1 private key"), "{refused}");
        assert!(!refused.contains("zzzz"), "the error names the file, not its contents: {refused}");
    }
}
