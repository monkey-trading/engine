//! The fake chain's reads and sends, as the prover makes them through the quorum.

use super::*;

impl WatchChain for Fake {
    async fn observe(&self) -> anyhow::Result<Observed> {
        Ok(self.now())
    }

    async fn checkpoints(&self, _: u64, _: u64, _: BlockRef) -> anyhow::Result<(Vec<PostedCheckpoint>, BlockRef)> {
        unreachable!("the prover walks no events")
    }

    async fn header(&self, _: u64) -> anyhow::Result<BlockRef> {
        unreachable!("the prover reads no header")
    }

    async fn signers(&self, _: BlockRef, _: u64) -> anyhow::Result<BTreeSet<AccountId>> {
        unreachable!("the prover reads signers by epoch")
    }

    async fn stored(&self, _: BlockRef, _: u64) -> anyhow::Result<crate::checkpoints::store::StoredCheckpoint> {
        unreachable!("the prover reads no stored checkpoint")
    }

    async fn head_verdict(
        &self,
        _: BlockRef,
        _: (u64, (u64, B256)),
        _: Option<&engine_wire::PqPublicKey>,
    ) -> anyhow::Result<crate::watch::chain::HeadVerdict> {
        unreachable!("the prover checks no head")
    }

    async fn view(&self, at: BlockRef, label: &'static str, to: Address, data: Bytes) -> anyhow::Result<Bytes> {
        self.reads.lock().unwrap().push((label, at.number));
        if let Some(scripted) = self.views_at.lock().unwrap().get(&(to, data.clone(), at.number)) {
            return Ok(scripted.clone());
        }
        if let Some(scripted) = self.views.lock().unwrap().get(&(to, data.clone())) {
            return Ok(scripted.clone());
        }
        let landed = self.landed.lock().unwrap();
        let within = |block: u64| block <= at.number;
        if let Ok(call) = commitmentsCall::abi_decode(&data) {
            let recorded = landed.commitments.get(&call.commitment).filter(|(_, block)| within(*block));
            return Ok(U256::from(recorded.map_or(0, |(recorded, _)| *recorded)).abi_encode().into());
        }
        if let Ok(call) = strikesCall::abi_decode(&data) {
            let struck = landed.struck.get(&call.epoch).is_some_and(|block| within(*block));
            return Ok(U256::from(u8::from(struck)).abi_encode().into());
        }
        if rewardsCall::abi_decode(&data).is_ok() {
            let held = landed.rewards.iter().rev().find(|(block, _)| within(*block)).map(|(_, reward)| *reward);
            let (recipient, committed, settles, amount) = held.unwrap_or((Address::ZERO, 0, 0, U256::ZERO));
            let member = if recipient.is_zero() { Address::ZERO } else { MEMBER };
            return Ok((recipient, committed, member, settles, Address::ZERO, amount).abi_encode_params().into());
        }
        if paidCall::abi_decode(&data).is_ok() {
            return Ok(landed.paid_at.is_some_and(within).abi_encode().into());
        }
        if let Ok(call) = verifyCall::abi_decode(&data) {
            let key = self.pq_keys.lock().unwrap().get(&call.keyId).cloned();
            let pq = engine_wire::encode_pq_signature(&call.signature);
            let holds = key.is_some_and(|key| engine_wire::verify_pq(&key, &call.digest.0, &pq).is_ok());
            let verdict = if holds { verifyCall::SELECTOR } else { [0xff; 4] };
            return Ok(alloy::primitives::FixedBytes::<4>::from(verdict).abi_encode().into());
        }
        // Any other read is the contract's zero state.
        Ok(Bytes::from(vec![0; 192]))
    }

    async fn next_block_number(&self, at: BlockRef) -> anyhow::Result<u64> {
        Ok(self.contract_number.lock().unwrap().unwrap_or(at.number + 1))
    }

    async fn balance(&self, _: BlockRef, _: Address) -> anyhow::Result<U256> {
        Ok(*self.balance.lock().unwrap())
    }

    async fn emitting_inputs(&self, _: &Filter, _: Address) -> anyhow::Result<(Vec<(Option<Address>, Bytes)>, bool)> {
        Ok((self.inputs.lock().unwrap().clone(), *self.conclusive.lock().unwrap()))
    }

    async fn mined_nonce(&self, at: BlockRef, _: Address) -> anyhow::Result<u64> {
        Ok(self.mined(at.number))
    }

    async fn estimate_gas(&self, _: (Address, Address), _: Bytes) -> anyhow::Result<u64> {
        anyhow::ensure!(
            !*self.no_estimate.lock().unwrap(),
            "no strict majority of the providers agrees on an estimate"
        );
        Ok(100_000)
    }

    async fn fees(&self) -> anyhow::Result<(u128, u128)> {
        Ok((10_000_000, 0))
    }

    async fn send_raw(&self, raw: &Bytes) -> anyhow::Result<()> {
        let decoded = TxEnvelope::decode_2718(&mut raw.as_ref()).expect("a typed transaction");
        let TxEnvelope::Eip1559(signed) = &decoded else { panic!("an EIP-1559 transaction") };
        let tx = signed.tx();
        let TxKind::Call(to) = tx.to else { panic!("a call") };
        let taken = Taken {
            hash: *signed.hash(),
            nonce: tx.nonce,
            to,
            input: tx.input.clone(),
            raw: raw.clone(),
            max_fee: tx.max_fee_per_gas,
            gas: tx.gas_limit,
            accepted: !*self.refuses.lock().unwrap(),
        };
        self.taken.lock().unwrap().push(taken.clone());
        if !taken.accepted {
            anyhow::bail!("every provider refused the transaction");
        }
        if *self.lands.lock().unwrap() {
            self.flush();
        }
        Ok(())
    }

    async fn receipt(&self, hash: B256) -> anyhow::Result<Option<Receipt>> {
        if let Some(forged) = self.forged_receipts.lock().unwrap().get(&hash) {
            return Ok(Some(forged.clone()));
        }
        if *self.hides_receipts.lock().unwrap() {
            return Ok(None);
        }
        let receipt = self.landed.lock().unwrap().receipts.get(&hash).cloned();
        let misreports = *self.misreports.lock().unwrap();
        Ok(receipt.map(|receipt| if misreports { Receipt { status: Some(U64::ZERO), ..receipt } } else { receipt }))
    }

    async fn simulate(&self, _: (Address, Address), data: Bytes, _: u64) -> anyhow::Result<Result<Bytes, Bytes>> {
        match &*self.reverts.lock().unwrap() {
            Some((input, revert)) if *input == data => Ok(Err(revert.clone())),
            _ => Ok(Ok(Bytes::new())),
        }
    }
}
