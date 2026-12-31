//! What a watcher that proves reads and sends through the custody providers. The reads a reward, a strike or a nonce
//! turns on (a contract's view, the account's balance, the account's mined nonce) are voted at an agreed block, as the
//! vault's are. The rest go to every provider: a posting's transaction input, which the caller checks by its
//! signatures, so every distinct answer is kept and one honest provider is enough, read from a call trace too where the
//! post went through another contract; a signed transaction, sent to all, so one that drops it cannot keep it off the
//! chain; the fees and a call's gas, the median of the answers once a strict majority of the providers answer within a
//! factor of two of it, so no single provider sets them; a simulated call, which succeeds or reverts once a strict
//! majority of the providers' runs do; and a receipt, once a strict majority of the providers show it alike.

use std::time::Duration;

use alloy::primitives::{Address, B256, Bytes, U256};
use alloy::rpc::types::Filter;
use anyhow::{Context, bail};
use futures_util::future::join_all;
use tracing::debug;

use crate::custody::evm::{BlockRef, VaultReader};
use crate::custody::rpc::VaultRpc;
use crate::custody::rpc::transactions::Receipt;
use crate::custody::watch_reader::WatchReader;
use crate::watch::availability::chain::BroadcastRefused;

/// The most logs of a filter one provider's answer is read for: a posting's or a head's transactions are a few, and a
/// provider that answers more cannot hold the read up.
const MAX_LOGS: usize = 16;
/// How long one provider's read of logs and their transactions may take in all.
const EMITTING_DEADLINE: Duration = Duration::from_secs(30);

impl WatchReader<VaultRpc> {
    /// The return data of the view call `data` to `to`, voted at the agreed block `at` under `operation`.
    /// Error cases:
    /// - no quorum
    pub(crate) async fn view(
        &self,
        at: BlockRef,
        operation: &'static str,
        to: Address,
        data: Bytes,
    ) -> anyhow::Result<Bytes> {
        self.quorum.call_as(operation, at, to, data).await
    }

    /// `view`, with none where a strict majority of the providers answers that the call reverts.
    /// Error cases:
    /// - no quorum
    pub(crate) async fn view_or_revert(
        &self,
        at: BlockRef,
        operation: &'static str,
        to: Address,
        data: Bytes,
    ) -> anyhow::Result<Option<Bytes>> {
        self.quorum.call_or_revert_as(operation, at, to, data).await
    }

    /// The least `block.number` a contract reads in a transaction mined after the agreed block `at`: the value a strict
    /// majority of the providers answers.
    /// Error cases:
    /// - no strict majority answers one value
    pub(crate) async fn next_block_number(&self, at: BlockRef) -> anyhow::Result<u64> {
        let answers = self.each(|reader| async move { reader.next_block_number(at).await }).await;
        let values: Vec<u64> = answers.iter().filter_map(|answer| answer.as_ref().ok().copied()).collect();
        match majority(&values, answers.len()) {
            Some(number) => Ok(number),
            None => bail!("no strict majority of the providers agrees on the next block's number: {answers:?}"),
        }
    }

    /// The ETH balance of `account`, voted at the agreed block `at`.
    /// Error cases:
    /// - no quorum
    pub(crate) async fn balance(&self, at: BlockRef, account: Address) -> anyhow::Result<U256> {
        VaultReader::account_balance(&self.quorum, at, account).await
    }

    /// The contract called and the input of each transaction that emitted a log `filter` matches, and of each call to
    /// `contract` one that did not call it itself made, as a provider's call tracer gives them: every distinct one any
    /// provider shows; and whether a strict majority of the providers read in full, so that what none of them shows is
    /// not there. A provider that returns more than `MAX_LOGS` logs, a log whose transaction it cannot show, or a trace
    /// too large to search, or that takes longer than `EMITTING_DEADLINE`, has not read in full; one that offers no
    /// trace has read the calls themselves.
    /// Error cases:
    /// - no provider answers
    pub(crate) async fn emitting_inputs(
        &self,
        filter: &Filter,
        contract: Address,
    ) -> anyhow::Result<(Vec<(Option<Address>, Bytes)>, bool)> {
        let answers = join_all(self.quorum.providers.iter().map(|(name, reader)| async move {
            let read = async {
                let mut hashes: Vec<B256> = Vec::new();
                let logs = reader.logs(filter).await?;
                anyhow::ensure!(logs.len() <= MAX_LOGS, "{} logs, more than it reads", logs.len());
                for log in logs {
                    let hash = log.transaction_hash.context("a log names no transaction")?;
                    if !hashes.contains(&hash) {
                        hashes.push(hash);
                    }
                }
                let mut inputs = Vec::new();
                for hash in hashes {
                    let (to, input) =
                        reader.transaction_input(hash).await?.context("no transaction is held for a log returned")?;
                    inputs.push((to, input));
                    // A post made through another contract carries its input only inside the transaction.
                    if to != Some(contract) {
                        match reader.call_inputs(hash, contract).await {
                            Ok(Some(calls)) => inputs.extend(calls),
                            Ok(None) => anyhow::bail!("transaction {hash}'s trace holds more calls than it searches"),
                            Err(e) => debug!(%hash, "the transaction's calls could not be traced: {e:#}"),
                        }
                    }
                }
                anyhow::Ok(inputs)
            };
            match tokio::time::timeout(EMITTING_DEADLINE, read).await {
                Ok(read) => read.map_err(|e| format!("{name}: {e:#}")),
                Err(_) => Err(format!("{name}: the read took longer than {EMITTING_DEADLINE:?}")),
            }
        }))
        .await;
        merged(answers)
    }

    /// How many transactions `account` has had mined, as the agreed block `at` holds it: the value a strict majority
    /// of the providers answers.
    /// Error cases:
    /// - no strict majority answers one value
    pub(crate) async fn mined_nonce(&self, at: BlockRef, account: Address) -> anyhow::Result<u64> {
        let answers = self.each(|reader| async move { reader.nonce_at(account, at).await }).await;
        let values: Vec<u64> = answers.iter().filter_map(|answer| answer.as_ref().ok().copied()).collect();
        match majority(&values, answers.len()) {
            Some(nonce) => Ok(nonce),
            None => bail!("no strict majority of the providers agrees on the account's nonce: {answers:?}"),
        }
    }

    /// The gas price and the suggested priority fee, in wei: the median of each the providers answer, once a strict
    /// majority of them answer within a factor of two of it.
    /// Error cases:
    /// - the providers do not agree on either
    pub(crate) async fn fees(&self) -> anyhow::Result<(u128, u128)> {
        let answers = self.each(|reader| async move { reader.fees().await }).await;
        let fees: Vec<(u128, u128)> = answers.iter().filter_map(|answer| answer.as_ref().ok().copied()).collect();
        let price = agreed_median(fees.iter().map(|fee| fee.0).collect(), answers.len());
        let priority = agreed_median(fees.iter().map(|fee| fee.1).collect(), answers.len());
        match price.zip(priority) {
            Some(fees) => Ok(fees),
            None => bail!("no strict majority of the providers agrees on the fees: {answers:?}"),
        }
    }

    /// The gas `data` sent from `from` to `to` would take: the median of the providers' estimates, once a strict
    /// majority of them estimate within a factor of two of it.
    /// Error cases:
    /// - the providers do not agree on an estimate, as when the call reverts
    pub(crate) async fn estimate_gas(&self, from_to: (Address, Address), data: Bytes) -> anyhow::Result<u64> {
        let data = &data;
        let answers = self.each(|reader| async move { reader.estimate_gas(from_to, data.clone()).await }).await;
        let estimates: Vec<u128> =
            answers.iter().filter_map(|answer| answer.as_ref().ok().map(|gas| u128::from(*gas))).collect();
        match agreed_median(estimates, answers.len()) {
            Some(estimate) => Ok(u64::try_from(estimate).unwrap_or(u64::MAX)),
            None => bail!("no strict majority of the providers agrees on the call's gas: {answers:?}"),
        }
    }

    /// Sends the signed transaction `raw` to every provider. A rejection saying that the provider already holds the
    /// transaction counts as taken.
    /// Error cases:
    /// - No provider takes the transaction (`broadcast`).
    pub(crate) async fn send_raw(&self, raw: &Bytes) -> anyhow::Result<()> {
        broadcast(self.each(|reader| async move { reader.send_raw(raw).await }).await)
    }

    /// The receipt of transaction `hash` a strict majority of the providers show alike, by its status, its block and
    /// its logs' contents; none while no majority does.
    /// Error cases:
    /// - no provider answers
    pub(crate) async fn receipt(&self, hash: B256) -> anyhow::Result<Option<Receipt>> {
        let answers = self.each(|reader| async move { reader.receipt(hash).await }).await;
        let failures: Vec<&String> = answers.iter().filter_map(|answer| answer.as_ref().err()).collect();
        if failures.len() == answers.len() {
            bail!("no provider read the receipt: {failures:?}");
        }
        Ok(agreed_receipt(answers))
    }

    /// `data` sent from `from` to `to` with `gas`, simulated at each provider's latest block: the return data once a
    /// strict majority of the providers' runs succeed, or the revert data of the first once a strict majority revert.
    /// Error cases:
    /// - neither outcome has a strict majority of the providers
    pub(crate) async fn simulate(
        &self,
        (from, to): (Address, Address),
        data: Bytes,
        gas: u64,
    ) -> anyhow::Result<Result<Bytes, Bytes>> {
        let data = &data;
        let answers = self.each(|reader| async move { reader.simulate((from, to), data.clone(), gas).await }).await;
        simulated(answers)
    }

    /// `read` of every provider, each failure named by its provider.
    async fn each<'a, T, F>(&'a self, read: impl Fn(&'a VaultRpc) -> F) -> Vec<Result<T, String>>
    where
        F: Future<Output = anyhow::Result<T>>,
    {
        join_all(self.quorum.providers.iter().map(|(name, reader)| {
            let read = read(reader);
            async move { read.await.map_err(|e| format!("{name}: {e:#}")) }
        }))
        .await
    }
}

/// Returns what the providers' `answers` to a transaction's broadcast come to. The transaction is taken once one
/// provider took it or already holds it.
/// Error cases:
/// - Every provider answered with a rejection. The error is `BroadcastRefused`, naming each rejection.
/// - No provider took the transaction, and some provider did not answer. Such a provider may hold the transaction, so
///   the error is not `BroadcastRefused`. It names the rejections and the providers that did not answer.
fn broadcast(answers: Vec<Result<Result<B256, String>, String>>) -> anyhow::Result<()> {
    let (mut refusals, mut failures) = (Vec::new(), Vec::new());
    for answer in answers {
        match answer {
            Ok(Ok(_)) => return Ok(()),
            Ok(Err(reason)) if held_already(&reason) => return Ok(()),
            Ok(Err(reason)) => refusals.push(reason),
            Err(failure) => failures.push(failure),
        }
    }
    if failures.is_empty() && !refusals.is_empty() {
        return Err(anyhow::Error::new(BroadcastRefused(refusals.join("; "))));
    }
    bail!("no provider took the transaction's broadcast, refused by {refusals:?} and unanswered by {failures:?}")
}

/// Returns whether `reason`, a provider's rejection of a transaction, says that the provider already holds the
/// transaction. A provider that is sent the transaction again says so.
fn held_already(reason: &str) -> bool {
    let reason = reason.to_ascii_lowercase();
    ["already known", "known transaction", "alreadyknown"].iter().any(|known| reason.contains(known))
}

/// The value more than half of `providers` answered, of the `values` those that answered gave.
fn majority<T: PartialEq + Copy>(values: &[T], providers: usize) -> Option<T> {
    values.iter().find(|value| values.iter().filter(|other| other == value).count() * 2 > providers).copied()
}

/// The median of `values`, the lower of the two middle ones for an even count, once more than half of `providers`
/// answered within a factor of two of it: no single provider sets it, and one that alone answers otherwise cannot
/// steer it while too few others answer.
fn agreed_median(mut values: Vec<u128>, providers: usize) -> Option<u128> {
    values.sort_unstable();
    let median = *values.get(values.len().checked_sub(1)? / 2)?;
    let near = values.iter().filter(|value| **value <= median.saturating_mul(2) && value.saturating_mul(2) >= median);
    (near.count() * 2 > providers).then_some(median)
}

/// The outcome a strict majority of the providers' runs `answers` share: the first's return data once a majority
/// succeed, or the first's revert data once a majority revert.
/// Error cases:
/// - neither outcome has a strict majority of the providers
fn simulated(answers: Vec<Result<Result<Bytes, Bytes>, String>>) -> anyhow::Result<Result<Bytes, Bytes>> {
    let ran: Vec<&Result<Bytes, Bytes>> = answers.iter().filter_map(|answer| answer.as_ref().ok()).collect();
    let succeeded: Vec<&Bytes> = ran.iter().filter_map(|run| run.as_ref().ok()).collect();
    let reverted: Vec<&Bytes> = ran.iter().filter_map(|run| run.as_ref().err()).collect();
    if succeeded.len() * 2 > answers.len() {
        return Ok(Ok(succeeded[0].clone()));
    }
    if reverted.len() * 2 > answers.len() {
        return Ok(Err(reverted[0].clone()));
    }
    bail!("no strict majority of the providers agrees on the call's outcome: {answers:?}")
}

/// The receipt a strict majority of the providers' `answers` show alike, by status and by each log's contract, topics
/// and data, which every provider gives the same; the first such.
fn agreed_receipt(answers: Vec<Result<Option<Receipt>, String>>) -> Option<Receipt> {
    let providers = answers.len();
    let receipts: Vec<Receipt> = answers.into_iter().filter_map(|answer| answer.ok().flatten()).collect();
    let alike = |a: &Receipt, b: &Receipt| {
        a.status == b.status
            && a.block_number == b.block_number
            && a.logs.len() == b.logs.len()
            && a.logs.iter().zip(&b.logs).all(|(x, y)| x.inner == y.inner)
    };
    receipts
        .iter()
        .find(|receipt| receipts.iter().filter(|other| alike(receipt, other)).count() * 2 > providers)
        .cloned()
}

/// The contract called and the input of each transaction a provider read.
type Inputs = Vec<(Option<Address>, Bytes)>;

/// Every distinct posting input the providers' `answers` hold, in order, and whether a strict majority of the providers
/// answered in full. One provider that shows an input is enough, as the caller checks it by its signatures; showing
/// that none is there takes that majority, so a provider that shows nothing, or only inputs that do not check, while
/// the others fail cannot pass for an absence.
/// Error cases:
/// - no provider answers
fn merged(answers: Vec<Result<Inputs, String>>) -> anyhow::Result<(Inputs, bool)> {
    let mut seen: Inputs = Vec::new();
    let mut failures = Vec::new();
    let providers = answers.len();
    for answer in answers {
        match answer {
            Ok(inputs) => {
                for input in inputs {
                    if !seen.contains(&input) {
                        seen.push(input);
                    }
                }
            }
            Err(failure) => failures.push(failure),
        }
    }
    if failures.len() == providers {
        bail!("no provider read the logs' transactions: {failures:?}");
    }
    Ok((seen, (providers - failures.len()) * 2 > providers))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nonce_is_the_value_a_strict_majority_of_the_providers_answers() {
        assert_eq!(majority(&[5u64, 5, 9], 3), Some(5), "one provider's other nonce is outvoted");
        assert_eq!(majority(&[5u64, 9], 3), None, "two of three disagreeing make no majority");
        assert_eq!(majority(&[5u64, 5], 3), Some(5), "two of three agreeing are a majority");
        assert_eq!(majority(&[5u64], 3), None, "one provider of three decides nothing");
    }

    #[test]
    fn a_fee_is_the_median_only_once_a_strict_majority_answers_near_it() {
        assert_eq!(agreed_median(vec![100, 0, 110], 3), Some(100), "one provider's zero is not taken");
        assert_eq!(agreed_median(vec![100, 1u128 << 100, 110], 3), Some(110), "nor its huge fee");
        assert_eq!(
            agreed_median(vec![100, 0], 3),
            None,
            "with one provider down, a liar and an honest one agree on nothing"
        );
        assert_eq!(agreed_median(vec![100, 150], 3), Some(100), "two near answers of three are a majority");
        assert_eq!(agreed_median(vec![100], 3), None, "one provider of three sets nothing");
        assert_eq!(agreed_median(vec![0, 0, 7], 3), Some(0), "a chain whose priority fee is zero");
        assert_eq!(agreed_median(Vec::new(), 3), None);
    }

    #[test]
    fn a_simulation_succeeds_or_reverts_only_as_a_strict_majority_of_the_providers_ran_it() {
        let (ok, revert) = (Ok(Bytes::from_static(b"ok")), Err(Bytes::from_static(b"revert")));
        let down = || Err::<Result<Bytes, Bytes>, String>("down".to_owned());
        assert_eq!(simulated(vec![Ok(ok.clone()), Ok(ok.clone()), Ok(revert.clone())]).unwrap(), ok);
        assert_eq!(simulated(vec![Ok(revert.clone()), Ok(revert.clone()), Ok(ok.clone())]).unwrap(), revert);
        assert!(
            simulated(vec![Ok(ok.clone()), Ok(revert.clone()), down()]).is_err(),
            "one lying provider decides nothing"
        );
        assert!(simulated(vec![Ok(revert), down(), down()]).is_err(), "nor does one that alone answers");
    }

    #[test]
    fn a_receipt_counts_only_once_a_strict_majority_of_the_providers_show_it_alike() {
        let status = |code: u64| Receipt {
            status: Some(alloy::primitives::U64::from(code)),
            logs: Vec::new(),
            block_number: None,
        };
        let agreed = |answers: Vec<Result<Option<Receipt>, String>>| agreed_receipt(answers).map(|r| r.succeeded());
        assert_eq!(agreed(vec![Ok(Some(status(1))), Ok(Some(status(1))), Ok(Some(status(0)))]), Some(true));
        assert_eq!(agreed(vec![Ok(Some(status(0))), Ok(None), Err("down".to_owned())]), None, "one provider's alone");
        assert_eq!(agreed(vec![Ok(Some(status(0))), Ok(Some(status(1))), Ok(None)]), None, "no majority alike");
    }

    #[test]
    fn the_postings_inputs_are_every_distinct_one_any_provider_reads_and_an_absence_takes_a_majority() {
        let one = (Some(Address::repeat_byte(1)), Bytes::from_static(b"one"));
        let two = (Some(Address::repeat_byte(1)), Bytes::from_static(b"two"));
        let down = || Err::<Inputs, String>("down".to_owned());
        let answers = vec![Ok(vec![one.clone()]), down(), Ok(vec![two.clone(), one.clone()])];
        assert_eq!(merged(answers).unwrap(), (vec![one.clone(), two], true), "a lying provider cannot hide an input");
        assert!(merged(vec![down(), down()]).is_err(), "no provider answered");
        let (none, conclusive) = merged(vec![Ok(Vec::new()), down(), down()]).unwrap();
        assert!(none.is_empty() && !conclusive, "one provider's none, while the others fail, is not an absence");
        let (none, conclusive) = merged(vec![Ok(Vec::new()), Ok(Vec::new()), down()]).unwrap();
        assert!(none.is_empty() && conclusive, "a majority's none is");
        let (found, conclusive) = merged(vec![Ok(vec![one.clone()]), down(), down()]).unwrap();
        assert!(found == [one] && !conclusive, "one provider's input stands, though it shows no absence if it fails");
    }

    #[test]
    fn a_broadcast_is_refused_only_once_every_provider_refused_it() {
        let refused = || Ok::<_, String>(Err::<B256, _>("insufficient funds for gas * price + value".to_owned()));
        let down = || Err::<Result<B256, String>, _>("down".to_owned());
        let refusal = broadcast(vec![refused(), refused()]).unwrap_err();
        assert!(refusal.is::<BroadcastRefused>(), "{refusal:#}");
        let mixed = broadcast(vec![refused(), down(), refused()]).unwrap_err();
        assert!(!mixed.is::<BroadcastRefused>(), "a provider that did not answer may hold it: {mixed:#}");
        assert!(format!("{mixed:#}").contains("insufficient funds"), "{mixed:#}");
        assert!(!broadcast(vec![down(), down()]).unwrap_err().is::<BroadcastRefused>());
        assert!(broadcast(vec![refused(), down(), Ok(Ok(B256::ZERO))]).is_ok(), "one took it");
        assert!(broadcast(vec![Ok(Err("already known".to_owned())), down()]).is_ok(), "one holds it");
    }

    #[test]
    fn a_refusal_saying_the_provider_holds_the_transaction_already_counts_as_taken() {
        assert!(held_already("already known"));
        assert!(held_already("ALREADY_EXISTS: AlreadyKnown"));
        assert!(held_already("known transaction: 0xab"));
        assert!(!held_already("nonce too low: next nonce 4, tx nonce 3"));
        assert!(!held_already("insufficient funds for gas * price + value"));
    }
}
