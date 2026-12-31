//! The defender tests' relayer. Its submissions act on the fake chain at once. Each lands `lands_after` later.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use alloy::primitives::{Address, B256};
use alloy::rpc::types::{Filter, Log};
use alloy::sol_types::SolCall;

use super::{Chain, RELAYER};
use crate::dispute::chain::{Refusal, Submits};
use crate::dispute::contract::{closeCall, defendReservedCall, outcome, stage, takeOverCall, timeoutCall};

/// The relayer's sends. Every send is refused while `refusing` is set. A reserved defence takes its challenge's slot.
/// Each send lands in the block after the latest, `lands_after` after it was submitted. Each submission takes a moment.
/// Two at once fail the test, since one account submits one at a time.
pub(super) struct Relayer {
    pub chain: Arc<Chain>,
    pub refusing: Mutex<bool>,
    /// The reserved defences opened.
    pub sent: Mutex<u32>,
    pub sending: AtomicBool,
    /// The games each timeout names, in order.
    pub timeouts: Mutex<Vec<u64>>,
    /// The challenges closed.
    pub closes: Mutex<Vec<u64>>,
    /// Notified at each timeout sent.
    pub moved: tokio::sync::Notify,
    pub lands_after: Mutex<Duration>,
    /// While `hold` is set, each submission waits for a permit of `held`.
    pub hold: AtomicBool,
    pub held: tokio::sync::Semaphore,
    /// The challenges whose reserved defences were submitted, in order.
    pub openings: Mutex<Vec<u64>>,
    /// The reserved games taken over, in order.
    pub takeovers: Mutex<Vec<u64>>,
    /// The take-overs submitted, refused ones included.
    pub takeover_attempts: Mutex<u32>,
}

impl Relayer {
    /// A relayer on `chain`, refusing every send while `refusing`.
    pub(super) fn new(chain: &Arc<Chain>, refusing: bool) -> Self {
        Self {
            chain: chain.clone(),
            refusing: Mutex::new(refusing),
            sent: Mutex::new(0),
            sending: AtomicBool::new(false),
            timeouts: Mutex::default(),
            closes: Mutex::default(),
            moved: tokio::sync::Notify::new(),
            lands_after: Mutex::default(),
            hold: AtomicBool::new(false),
            held: tokio::sync::Semaphore::new(0),
            openings: Mutex::default(),
            takeovers: Mutex::default(),
            takeover_attempts: Mutex::default(),
        }
    }
}

impl Submits for Relayer {
    fn sender(&self) -> Address {
        RELAYER
    }

    async fn pending_nonce(&self) -> anyhow::Result<u64> {
        Ok(0)
    }

    async fn submit(&self, _: Address, data: Vec<u8>, _: Option<u64>) -> anyhow::Result<B256> {
        assert!(!self.sending.swap(true, Ordering::SeqCst), "two submissions at once from one relayer");
        if self.hold.load(Ordering::SeqCst) {
            // A test that gives too few permits fails here, on paused time at once, rather than hanging.
            let permit = tokio::time::timeout(Duration::from_secs(3_600), self.held.acquire()).await;
            permit.expect("a permit to submit within an hour")?.forget();
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        self.sending.store(false, Ordering::SeqCst);
        let mut chain = self.chain.0.lock().unwrap();
        if data[..4] == takeOverCall::SELECTOR {
            *self.takeover_attempts.lock().unwrap() += 1;
        }
        if data[..4] == takeOverCall::SELECTOR && chain.another_takes_over {
            // Another process with the same relayer took the defence first, and the game refuses this one.
            (chain.head.defender, chain.taken_over_at) = (RELAYER, chain.head.due);
            return Err(Refusal("the take-over's transaction 0x04 reverted: NotStalled".to_owned()).into());
        }
        if data[..4] == takeOverCall::SELECTOR && chain.holder_moves_first {
            // The holder's move lands first: it is the challenger's move, and the game refuses the take-over.
            chain.head.challengerToMove = true;
            return Err(Refusal("the take-over's transaction 0x02 reverted: NotStalled".to_owned()).into());
        }
        if data[..4] == takeOverCall::SELECTOR && chain.takes_over_late {
            // The take-over lands once the move's time has run out, with the move still unmade, and may find the game
            // timed out against the defence.
            chain.time = chain.head.due;
            if chain.ends_lost {
                (chain.head.stage, chain.head.outcome) = (stage::OVER, outcome::CHALLENGER_WON);
            }
            return Err(Refusal("the take-over's transaction 0x03 reverted: NotStalled".to_owned()).into());
        }
        drop(chain);
        if *self.refusing.lock().unwrap() {
            return Err(Refusal("the move's transaction 0x01 reverted".to_owned()).into());
        }
        if data[..4] == timeoutCall::SELECTOR {
            self.timeouts.lock().unwrap().push(u64::try_from(timeoutCall::abi_decode(&data)?.game)?);
            self.moved.notify_one();
        }
        if data[..4] == closeCall::SELECTOR {
            self.closes.lock().unwrap().push(u64::try_from(closeCall::abi_decode(&data)?.id)?);
        }
        if data[..4] == defendReservedCall::SELECTOR {
            let id = u64::try_from(defendReservedCall::abi_decode(&data)?.id)?;
            *self.sent.lock().unwrap() += 1;
            self.openings.lock().unwrap().push(id);
            let mut game = self.chain.0.lock().unwrap();
            // Challenge 1's reserved game, 4, is the head the fake reads; the others' are kept by game.
            match id {
                1 => game.head.defender = RELAYER,
                _ => game.heads.entry(id * 4).or_default().defender = RELAYER,
            }
        }
        if data[..4] == takeOverCall::SELECTOR {
            let call = takeOverCall::abi_decode(&data)?;
            let game = u64::try_from(call.game)?;
            self.takeovers.lock().unwrap().push(game);
            let mut chain = self.chain.0.lock().unwrap();
            match game {
                4 => (chain.head.defender, chain.taken_over_at) = (call.to, chain.head.due),
                _ => chain.heads.entry(game).or_default().defender = call.to,
            }
        }
        Ok(B256::ZERO)
    }

    async fn landed(&self, _: B256) -> anyhow::Result<u64> {
        let lands_after = *self.lands_after.lock().unwrap();
        tokio::time::sleep(lands_after).await;
        Ok(self.chain.0.lock().unwrap().number + 1)
    }

    async fn logs(&self, _: Filter) -> anyhow::Result<Vec<Log>> {
        Ok(Vec::new())
    }
}
