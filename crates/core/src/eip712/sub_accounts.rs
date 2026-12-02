//! The request types an owner signs for its sub-accounts, from `V94` (`sub_accounts`), under the same
//! domain as every client request.

use alloy_primitives::{Address, B256};
use alloy_sol_types::{Eip712Domain, SolStruct};

use crate::Fixed;
use crate::types::{AccountId, Millis};

/// The structs an owner signs, named apart from the engine's own types.
mod typed {
    use alloy_sol_types::sol;

    sol! {
        /// `Command::AccessOpenSubAccount`: the owner opens its sub-account `index`.
        struct OpenSubAccount {
            address account;
            uint64 nonce;
            int64 expiresAt;
            uint8 index;
        }

        /// `Command::AccessTransferFunds`: `amount` leaves `account` for `to`, another account of its owner.
        struct TransferFunds {
            address account;
            uint64 nonce;
            int64 expiresAt;
            address to;
            int128 amount;
        }
    }
}

/// The digest an owner signs to open its sub-account `index` with `nonce`, until `expires_at`.
pub fn open_sub_account_hash(
    domain: &Eip712Domain,
    owner: AccountId,
    index: u8,
    nonce: u64,
    expires_at: Millis,
) -> B256 {
    typed::OpenSubAccount { account: Address::from(owner.0), nonce, expiresAt: expires_at, index }
        .eip712_signing_hash(domain)
}

/// The digest an owner signs to move `amount` from `account` to `to` with `account`'s `nonce`, until
/// `expires_at`.
pub fn transfer_hash(
    domain: &Eip712Domain,
    account: AccountId,
    to: AccountId,
    amount: Fixed,
    nonce: u64,
    expires_at: Millis,
) -> B256 {
    typed::TransferFunds {
        account: Address::from(account.0),
        nonce,
        expiresAt: expires_at,
        to: Address::from(to.0),
        amount: amount.raw(),
    }
    .eip712_signing_hash(domain)
}
