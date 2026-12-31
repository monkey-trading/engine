//! A fake chain for tests of the calls that post a bond or a deposit.

use std::sync::Mutex;

use alloy::primitives::{Address, U256};
use alloy::rpc::types::{Filter, Log};
use alloy::sol_types::{SolCall, SolValue};
use anyhow::{Context, bail};

use crate::dispute::chain::{Due, Reads, Sends};
use crate::dispute::contract::{bondOfCall, escrowCall};

/// A fake `Reads` and `Sends` for tests of the calls that post a bond or a deposit. The replay game at `game` returns
/// `escrow` as its bond escrow. The escrow returns each kind's bond from `bonds`, indexed by the kind's number. Every
/// other read fails, so a test fails when the code reads a bond anywhere but the game's escrow. The fake records each
/// read that it answers in `read`, as the contract's address and the call's signature. It records each call sent in
/// `sent`, as the contract's address, the call's bytes and its deadline, and answers that the call landed in block 2.
pub(crate) struct BondChain {
    pub game: Address,
    pub escrow: Address,
    pub bonds: [U256; 3],
    pub read: Mutex<Vec<(Address, &'static str)>>,
    pub sent: Mutex<Vec<(Address, Vec<u8>, Due)>>,
}

impl BondChain {
    /// A fake whose game at `game` returns `escrow`, whose escrow returns `bonds`, and which has read and sent nothing.
    pub(crate) fn new(game: Address, escrow: Address, bonds: [U256; 3]) -> Self {
        Self { game, escrow, bonds, read: Mutex::default(), sent: Mutex::default() }
    }
}

impl Reads for BondChain {
    fn time(&self) -> u64 {
        0
    }

    fn number(&self) -> u64 {
        0
    }

    async fn view<C: SolCall + Send>(&self, to: Address, call: C) -> anyhow::Result<C::Return> {
        let data = call.abi_encode();
        let out = if to == self.game && escrowCall::abi_decode(&data).is_ok() {
            self.escrow.abi_encode()
        } else if let Ok(call) = bondOfCall::abi_decode(&data)
            && to == self.escrow
        {
            self.bonds[usize::from(call.kind)].abi_encode()
        } else {
            bail!("an unexpected read of {to}")
        };
        self.read.lock().unwrap().push((to, C::SIGNATURE));
        C::abi_decode_returns(&out).context("decoding a read")
    }
}

impl Sends for BondChain {
    fn sender(&self) -> Address {
        Address::repeat_byte(0x99)
    }

    async fn send(&self, to: Address, data: Vec<u8>, due: Due) -> anyhow::Result<u64> {
        self.sent.lock().unwrap().push((to, data, due));
        Ok(2)
    }

    async fn logs(&self, _: Filter) -> anyhow::Result<Vec<Log>> {
        Ok(Vec::new())
    }
}
