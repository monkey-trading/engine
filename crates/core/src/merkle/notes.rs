//! The senior notes' leaves, from `V95` (`notes`):
//! - each holding is a position leaf at `NOTES_MARKET`, its claim as the quantity at entry 0, which its account's
//!   leaf counts in `openPositions`, and a leaf of kind 41, keyed by the account, hashing the holding's JSON;
//! - each queued redemption is a leaf of kind 42, keyed by its ticket, hashing its JSON;
//! - `NOTES_MARKET`'s market leaf, written at every root once the notes are initialised, is marked at a note's
//!   value, in USD, with the claims as its client quantity, no client cost, and as its state hash the keccak-256
//!   of the JSON of the notes' terms, any waiting change, claims, donations, next ticket and epochs accrued.
//!
//! So the vault's exit, which pays an account its balance plus each position's `(mark - entry) * qty`, pays a
//! holding its claim at a note's value.

use std::collections::BTreeSet;

use alloy_primitives::B256;
use serde::Serialize;

use crate::Fixed;
use crate::account::Position;
use crate::engine::Engine;
use crate::market::QuoteCurrency;
use crate::merkle::tree::LeafUpdate;
use crate::merkle::tree::value::LeafValue;
use crate::merkle::{MarketLeaf, json_hash, keccak, market_key, position_hash, position_key};
use crate::notes::{NOTES_MARKET, NoteTerms, WaitingTerms};
use crate::types::{AccountId, MarketId};

const NOTE_HOLDING: u8 = 41;
const NOTE_REDEMPTION: u8 = 42;

/// What the notes' market leaf's state hash covers.
#[derive(Serialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
struct NotesRest<'a> {
    terms: &'a NoteTerms,
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting: &'a Option<WaitingTerms>,
    claims: Fixed,
    donated: Fixed,
    next_ticket: u64,
    accrued_epochs: u64,
}

/// The key of `account`'s holding leaf.
pub fn note_holding_key(account: AccountId) -> B256 {
    keccak(&[&[NOTE_HOLDING], &account.0])
}

/// The key of the leaf of the redemption queued under `ticket`.
pub fn note_redemption_key(ticket: u64) -> B256 {
    keccak(&[&[NOTE_REDEMPTION], &ticket.to_be_bytes()])
}

impl Engine {
    /// The position `account`'s notes are in the state tree: its claim at entry 0.
    pub(crate) fn note_position(&self, account: AccountId) -> Option<Position> {
        let holding = self.notes.as_ref()?.holdings.get(&account)?;
        Some(Position { qty: holding.claim, entry: Fixed::ZERO })
    }

    /// The leaf writes of the holdings `holders` and redemptions `tickets`, those changed since the last root.
    pub(super) fn note_leaves(&self, holders: &BTreeSet<AccountId>, tickets: &BTreeSet<u64>) -> Vec<LeafUpdate> {
        let notes = self.notes.as_ref();
        let holdings = holders.iter().flat_map(|&account| {
            let position =
                self.note_position(account).map(|position| (position_hash(&position), LeafValue::Position(position)));
            let holding = notes.and_then(|notes| notes.holdings.get(&account)).map(json_hash);
            [
                LeafUpdate::valued(position_key(account, NOTES_MARKET), position),
                LeafUpdate::hashed(note_holding_key(account), holding),
            ]
        });
        let queue = tickets.iter().map(|&ticket| {
            let queued = notes.and_then(|notes| notes.queue.get(&ticket)).map(json_hash);
            LeafUpdate::hashed(note_redemption_key(ticket), queued)
        });
        holdings.chain(queue).collect()
    }

    /// The notes' market leaf as the state is now, once the notes are initialised; every root writes it, as a
    /// note's value moves with every price.
    pub(crate) fn notes_market_leaf(&self) -> Option<MarketLeaf> {
        self.notes_market_leaf_marked(None)
    }

    /// The notes' market leaf, marked at `mark` where given, a step's witness's mark for a state whose house NAV no
    /// unit has moved (`NoteValueInputs`), and else at a note's value now, which reads every market.
    fn notes_market_leaf_marked(&self, mark: Option<Fixed>) -> Option<MarketLeaf> {
        let notes = self.notes.as_ref()?;
        let rest = NotesRest {
            terms: &notes.terms,
            waiting: &notes.waiting,
            claims: notes.claims,
            donated: notes.donated,
            next_ticket: notes.next_ticket,
            accrued_epochs: notes.accrued_epochs,
        };
        Some(MarketLeaf {
            mark: Some(mark.unwrap_or_else(|| self.note_value())),
            quote_currency: QuoteCurrency::Usd,
            fx_mark: None,
            client_qty: notes.claims,
            client_cost: Fixed::ZERO,
            state_hash: json_hash(&rest),
        })
    }

    /// The write of the notes' market leaf, once the notes are initialised, marked at `mark` where given
    /// (`notes_market_leaf_marked`).
    pub(super) fn notes_market_update(&self, mark: Option<Fixed>) -> Option<LeafUpdate> {
        let leaf = self.notes_market_leaf_marked(mark)?;
        Some(LeafUpdate::valued(market_key(NOTES_MARKET), Some((leaf.value_hash(), LeafValue::Market(leaf)))))
    }

    /// What a note's value reads, once the notes are initialised, of the markets held: house cash, the house's
    /// deposits awaiting finality, the claims, and each market's clients' unrealised PnL at its mark. A step's engine
    /// holds the markets its witness gives, and a unit changes no other, so a unit that leaves these as they were
    /// leaves a note's value, and the notes' market leaf's mark, as they were.
    pub(crate) fn note_value_inputs(&self) -> Option<NoteValueInputs> {
        let notes = self.notes.as_ref()?;
        let markets = (*self.markets)
            .iter()
            .map(|(id, market)| (*id, market.clients_upnl_at_mark(market.client_qty, market.client_cost)))
            .collect();
        Some(NoteValueInputs {
            house_cash: self.house_cash,
            unfinalised: self.unfinalised_house_deposits,
            claims: notes.claims,
            markets,
        })
    }
}

/// What a note's value reads beside the markets a step's witness leaves out (`Engine::note_value_inputs`).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NoteValueInputs {
    house_cash: Fixed,
    unfinalised: Fixed,
    claims: Fixed,
    markets: Vec<(MarketId, Option<Fixed>)>,
}

impl NoteValueInputs {
    /// Whether a note's value reads house NAV: while there are claims.
    pub(crate) fn reads_nav(&self) -> bool {
        self.claims.is_positive()
    }
}
