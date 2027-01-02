//! Whole-USDC withdrawal reservations and immutable payouts, processed in public FIFO order.
//!
//! These rules apply in protocol version `V22` and later. A withdrawal request's amount is rounded toward zero to a
//! whole number of USDC base units, each 0.000001 USDC. An accepted request takes that amount out of the account's
//! trading cash at once and joins the back of the queue (`Engine::reserve_withdrawal`). Any remainder below one base
//! unit stays in the account's cash.
//!
//! The engine stores the physical cash that no approval has taken yet in `withdrawal_cash`. The queue approves
//! its head request first. An approval covers only part of the head request when `withdrawal_cash` is short. In
//! protocol version `V34` and later, the queue approves no part below `MIN_WITHDRAWAL`, 10 USDC, unless that part
//! settles the request. The head then waits for more cash. Each
//! approval takes the account's next payout nonce and becomes an immutable payout leaf. In protocol versions up to
//! `V21`, a withdrawal is approved at once, with no queue (`funds`).

use std::ops::Bound::{Excluded, Unbounded};

use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::engine::Engine;
use crate::event::{Event, Events};
use crate::merkle::withdrawal_approval_key;
use crate::protocol::ProtocolVersion;
use crate::types::AccountId;

/// A protocol work bound: one command creates at most this many approval leaves and payouts.
pub const MAX_WITHDRAWAL_APPROVALS_PER_COMMAND: usize = 16;
/// A query work bound: each page examines at most this many requests plus one continuation probe.
pub const MAX_WITHDRAWAL_QUEUE_PAGE_SIZE: usize = 200;
/// From `V34`, the least a request reserves and the queue approves short of a request's remainder:
/// 10 USDC, the vault's deposit floor.
pub const MIN_WITHDRAWAL: Fixed = Fixed::from_int(10);
/// One USDC base unit (six decimals) in the engine's nine-decimal representation.
const USDC_BASE_UNIT_RAW: i128 = 1_000;

/// A fully reserved request, ordered by its sequence, with any approved parts removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct QueuedWithdrawal {
    pub account: AccountId,
    pub amount: Fixed,
    pub remaining: Fixed,
    pub requested_seq: u64,
    /// Contiguous enqueue order, including completed requests; only FIFO heads can leave the queue.
    #[serde(default, skip_serializing_if = "crate::merkle::state::is_zero")]
    pub ticket: u64,
}

/// A bounded global scan, optionally filtered by account, with exact global one-based positions.
#[derive(Debug)]
pub struct WithdrawalQueuePage<'a> {
    pub queue: Vec<(u64, &'a QueuedWithdrawal)>,
    /// Resume after this scanned request, even when the account filter returned an empty page.
    pub next: Option<u64>,
}

/// An immutable payout. Its leaf binds the recipient, exact USDC amount, nonce and approval seq.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WithdrawalApproval {
    pub account: AccountId,
    pub amount: Fixed,
    pub nonce: u64,
    pub approved_seq: u64,
}

impl WithdrawalApproval {
    /// The exact amount to sign and transfer, in whole USDC base units.
    pub fn amount_usdc(&self) -> u128 {
        usdc_amount(self.amount).expect("an approval contains whole nonnegative USDC base units")
    }
}

impl Engine {
    /// Reserved requests in public FIFO order, oldest first. Approved parts are no longer queued.
    pub fn withdrawal_queue(&self) -> impl DoubleEndedIterator<Item = &QueuedWithdrawal> {
        self.withdrawal_queue.values()
    }

    /// Seeks past `after`, scans `limit` requests, then filters by account. Limits clamp to 1..=200;
    /// continue with `next` even after an empty filtered page. Reads at most `limit + 1` entries.
    pub fn withdrawal_queue_page(
        &self,
        account: Option<AccountId>,
        after: Option<u64>,
        limit: usize,
    ) -> WithdrawalQueuePage<'_> {
        let limit = limit.clamp(1, MAX_WITHDRAWAL_QUEUE_PAGE_SIZE);
        let head_ticket = self.withdrawal_head_ticket();
        let mut requests = self.withdrawal_queue.range((after.map_or(Unbounded, Excluded), Unbounded));
        let mut queue = Vec::new();
        let mut last_scanned = None;
        for (&seq, request) in requests.by_ref().take(limit) {
            last_scanned = Some(seq);
            if account.is_none_or(|account| account == request.account) {
                queue.push((request.ticket - head_ticket + 1, request));
            }
        }
        let next = if requests.next().is_some() { last_scanned } else { None };
        WithdrawalQueuePage { queue, next }
    }

    /// Looks up a queued request's current global one-based position without scanning predecessors.
    pub fn withdrawal_queue_position(&self, requested_seq: u64) -> Option<u64> {
        let request = self.withdrawal_queue.get(&requested_seq)?;
        Some(request.ticket - self.withdrawal_head_ticket() + 1)
    }

    /// The head ticket in constant time: from `V119` the committed head, before it derived, as only heads leave a
    /// contiguous FIFO ticket range.
    fn withdrawal_head_ticket(&self) -> u64 {
        if let Some(custody) = &self.custody_indexes {
            return custody.withdrawal_head;
        }
        let queued = u64::try_from(self.withdrawal_queue.len()).expect("queue length fits its u64 ticket space");
        self.withdrawal_next_ticket - queued
    }

    /// All immutable approvals, in leaf-key order. Custody evidence determines which remain unpaid.
    pub fn withdrawal_approvals(&self) -> impl Iterator<Item = &WithdrawalApproval> {
        self.withdrawal_approvals.values()
    }

    /// The immutable payout for an account and its payout nonce, if approved under V22.
    pub fn withdrawal_approval(&self, account: AccountId, nonce: u64) -> Option<&WithdrawalApproval> {
        self.withdrawal_approvals.get(&withdrawal_approval_key(account, nonce))
    }

    /// Conserved unapproved physical cash, or `None` before V22. Only its positive whole-USDC
    /// portion is payable; a negative legacy gap must be covered before further approvals. It grows
    /// only with deposit principal once final (a legacy or mock credit at once) and house capital.
    pub fn withdrawal_cash(&self) -> Option<Fixed> {
        self.withdrawal_cash
    }

    /// Debits the entire reservation from trading cash before any part can be approved.
    pub(crate) fn reserve_withdrawal(&mut self, account: AccountId, amount: Fixed, events: &mut Events) {
        let requested_seq = self.last_seq.expect("a withdrawal is sequenced");
        self.accounts.get_mut(&account).expect("a funded withdrawal has an account").balance -= amount;
        let ticket = self.withdrawal_next_ticket;
        self.withdrawal_next_ticket = ticket.checked_add(1).expect("enqueue tickets cannot exhaust before seqs");
        let queued = QueuedWithdrawal { account, amount, remaining: amount, requested_seq, ticket };
        assert!(self.withdrawal_queue.insert(requested_seq, queued).is_none(), "one withdrawal request per seq");
        if let Some(custody) = &mut self.custody_indexes {
            custody.tickets.insert(ticket, requested_seq);
        }
        events.push(Event::WithdrawalQueued { account, amount, requested_seq });
    }

    /// Approves the FIFO head, partially when physical cash is short; from V34 a part below `MIN_WITHDRAWAL` waits
    /// unless it settles the request. A command approves at most `MAX_WITHDRAWAL_APPROVALS_PER_COMMAND` heads
    /// (`machine`). Trading changes ledger ownership but never manufactures physical payout capacity. From `V119`
    /// the head is read by its ticket from the committed head. Returns whether it approved one.
    pub(crate) fn approve_withdrawal_head(&mut self, events: &mut Events) -> bool {
        let Some((requested_seq, head)) = self.withdrawal_head() else { return false };
        let cash = self.withdrawal_cash.expect("V22 initializes physical cash on activation");
        let amount = head.remaining.min(whole_usdc(cash.max(Fixed::ZERO)));
        if !amount.is_positive() {
            return false;
        }
        // A part below the minimum waits for more cash unless it settles the request.
        if self.protocol_version >= ProtocolVersion::V34 && amount < head.remaining && amount < MIN_WITHDRAWAL {
            return false;
        }
        let acct = self.accounts.get_mut(&head.account).expect("a queued account exists");
        acct.withdrawal_nonce = acct.withdrawal_nonce.checked_add(1).expect("payout nonce cannot exhaust");
        let approval = WithdrawalApproval {
            account: head.account,
            amount,
            nonce: acct.withdrawal_nonce,
            approved_seq: self.last_seq.expect("approval follows a command"),
        };
        let key = withdrawal_approval_key(approval.account, approval.nonce);
        assert!(self.withdrawal_approvals.insert(key, approval).is_none(), "payout nonces are unique");
        self.withdrawal_cash = Some(cash - amount);
        let remaining = head.remaining - amount;
        if remaining.is_zero() {
            self.withdrawal_queue.remove(&requested_seq);
            if let Some(custody) = &mut self.custody_indexes {
                custody.tickets.remove(&head.ticket);
                custody.withdrawal_head += 1;
            }
        } else {
            self.withdrawal_queue.get_mut(&requested_seq).expect("the FIFO head exists").remaining = remaining;
        }
        events.push(Event::WithdrawalApproved { account: approval.account, amount, nonce: approval.nonce });
        events.push(Event::WithdrawalQueueUpdated { account: approval.account, requested_seq, remaining });
        true
    }

    /// The queue's head request and its seq: from `V119` the request at the committed head ticket, before it the
    /// least seq, which is the same request, as seqs and tickets both rise.
    fn withdrawal_head(&self) -> Option<(u64, QueuedWithdrawal)> {
        let Some(custody) = &self.custody_indexes else {
            return self.withdrawal_queue.first_key_value().map(|(seq, head)| (*seq, *head));
        };
        if custody.withdrawal_head == self.withdrawal_next_ticket {
            return None;
        }
        // Each reservation indexes its ticket and only the head leaves, so the queue runs from the head without a gap.
        let seq = *custody.tickets.get(&custody.withdrawal_head).expect("a non-empty queue indexes its head ticket");
        Some((seq, *self.withdrawal_queue.get(&seq).expect("a ticket names a queued request")))
    }
}

/// Whole USDC base units exactly representing `amount`, or `None` for negatives or precision loss.
pub fn usdc_amount(amount: Fixed) -> Option<u128> {
    if amount.raw() % USDC_BASE_UNIT_RAW != 0 {
        return None;
    }
    u128::try_from(amount.raw() / USDC_BASE_UNIT_RAW).ok()
}

/// An exact engine amount from whole USDC base units, or `None` if it exceeds the representation.
pub fn from_usdc(amount: u128) -> Option<Fixed> {
    i128::try_from(amount).ok()?.checked_mul(USDC_BASE_UNIT_RAW).map(Fixed::from_raw)
}

/// Rounds toward zero to whole USDC base units; positive request dust stays in account cash.
pub(crate) fn whole_usdc(amount: Fixed) -> Fixed {
    Fixed::from_raw(amount.raw() / USDC_BASE_UNIT_RAW * USDC_BASE_UNIT_RAW)
}
