//! Sub-accounts, from `V94`: an owner's wallet opens up to [`MAX_SUB_ACCOUNTS`], each an ordinary account
//! with its own cash, positions and margin, so a close-out in one never touches another.
//!
//! A sub-account's address is the CREATE2 address its owner's clone takes from the recorded
//! [`SubAccountFactory`] (`contracts/src/SubAccountFactory.sol`), which pays only the owner: the vault, which
//! pays an account's own address, pays a sub-account's exit claim there, deployed or not. The node records the
//! factory once, with `SetSubAccountFactory`, from its configuration. Neither the operator's signature nor a vote
//! can apply that command.
//!
//! The owner opens each sub-account with an `AccessOpenSubAccount` request signed by the owner, at the owner's
//! next free index. The engine screens the owner for that request. The owner's key signs for a sub-account, with
//! the sub-account as the signed `account`, on the sub-account's own nonce sequence (`auth`); a session key acts
//! only for the account it was registered for. A sub-account is screened and checked for a declaration as its
//! owner (`Engine::standing_account`). Each transfer between the owner's accounts is an `AccessTransferFunds`
//! request signed by the owner, and the engine screens the owner for it too. A transfer moves the owner's cash
//! between its accounts, at most what the source could withdraw, and a sub-account's withdrawal is refused: its
//! cash leaves through the owner's main account. From `V98` its volume tier, toxicity score and emissions are its
//! owner's too (`standing`).

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::Fixed;
use crate::access::AccessEvidence;
use crate::auth::{RequestAuth, RequestScope};
use crate::eip712::{Eip712Domain, open_sub_account_hash, transfer_hash};
use crate::engine::Engine;
use crate::event::{Event, Events, Reject};
use crate::merkle::keccak;
use crate::protocol::ProtocolVersion;
use crate::types::AccountId;

mod standing;

/// How many sub-accounts one owner may open: indexes 0 to 9.
pub const MAX_SUB_ACCOUNTS: u8 = 10;
/// The least a transfer moves: 1 USDC.
pub const MIN_TRANSFER: Fixed = Fixed::ONE;
/// The EIP-1167 minimal clone's init code before the implementation's address.
const CLONE_PREFIX: [u8; 20] = *b"\x3d\x60\x2d\x80\x60\x0a\x3d\x39\x81\xf3\x36\x3d\x3d\x37\x3d\x3d\x3d\x36\x3d\x73";
/// The EIP-1167 minimal clone's init code after the implementation's address.
const CLONE_SUFFIX: [u8; 15] = *b"\x5a\xf4\x3d\x82\x80\x3e\x90\x3d\x91\x60\x2b\x57\xfd\x5b\xf3";

/// The factory sub-account addresses derive from, as the node records it from its config once the custody
/// quorum has read it at a final block: its address and the keccak-256 of the init code its clones deploy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SubAccountFactory {
    pub factory: AccountId,
    pub init_code_hash: B256,
}

/// A sub-account's link to its owner, by the index its address derives from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SubAccount {
    pub owner: AccountId,
    pub index: u8,
}

/// An owner's request to open its sub-account `index`, as it signs and posts it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct OpenSubAccountRequest {
    /// The owner.
    pub account: AccountId,
    pub index: u8,
    pub auth: RequestAuth,
}

/// An owner's request to move `amount` of cash from `account` to `to`, two of its accounts, as it signs and
/// posts it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TransferRequest {
    /// The account the cash leaves.
    pub account: AccountId,
    pub to: AccountId,
    pub amount: Fixed,
    pub auth: RequestAuth,
}

/// The owner `account` opened its sub-account `index` at `sub_account`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct SubAccountOpened {
    pub account: AccountId,
    pub sub_account: AccountId,
    pub index: u8,
}

/// An open request from `account` the engine refused.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct SubAccountRejected {
    pub account: AccountId,
    pub index: u8,
    pub reason: Reject,
}

/// `amount` of cash left `account` for `to`, another account of its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct FundsTransferred {
    pub account: AccountId,
    pub to: AccountId,
    pub amount: Fixed,
}

/// `amount` of cash reached `account` from `from`, another account of its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct FundsReceived {
    pub account: AccountId,
    pub from: AccountId,
    pub amount: Fixed,
}

/// A transfer from `account` the engine refused.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub struct TransferRejected {
    pub account: AccountId,
    pub to: AccountId,
    pub amount: Fixed,
    pub reason: Reject,
}

impl SubAccountFactory {
    /// The address of `owner`'s sub-account `index` (see `sub_account_address`).
    pub fn address(&self, owner: AccountId, index: u8) -> AccountId {
        sub_account_address(self.factory, self.init_code_hash, owner, u64::from(index))
    }
}

impl Engine {
    /// The recorded sub-account factory, absent until the node records one.
    pub fn sub_account_factory(&self) -> Option<SubAccountFactory> {
        self.sub_account_factory
    }

    /// `account`'s link to its owner, if it is a sub-account.
    pub fn sub_account(&self, account: AccountId) -> Option<SubAccount> {
        self.sub_accounts.get(&account).copied()
    }

    /// The account whose screening and declaration stand for `account`: its owner if it is a sub-account,
    /// and itself otherwise. An owner is never a sub-account, so one step reaches it.
    pub fn standing_account(&self, account: AccountId) -> AccountId {
        self.sub_accounts.get(&account).map_or(account, |sub| sub.owner)
    }

    /// `owner`'s sub-accounts, by index. Indexes open in order, so the first absent one ends them.
    pub fn sub_accounts_of(&self, owner: AccountId) -> Vec<(u8, AccountId)> {
        self.linked_sub_accounts(owner).collect()
    }

    /// `owner`'s sub-accounts, by index: from the hot index once it is built, and otherwise each address derived as
    /// it is read, none while no factory is recorded or no sub-account is linked.
    pub(crate) fn linked_sub_accounts(&self, owner: AccountId) -> impl Iterator<Item = (u8, AccountId)> + '_ {
        let indexed =
            self.hot_indexes.as_ref().map(|indexes| indexes.sub_accounts.get(&owner).map_or(&[][..], Vec::as_slice));
        let factory = self.sub_account_factory.filter(|_| indexed.is_none() && !self.sub_accounts.is_empty());
        let derived = factory.into_iter().flat_map(move |factory| {
            (0..MAX_SUB_ACCOUNTS)
                .map(move |index| (index, factory.address(owner, index)))
                .take_while(move |(_, address)| self.sub_accounts.get(address).is_some_and(|sub| sub.owner == owner))
        });
        indexed.into_iter().flatten().copied().chain(derived)
    }

    /// Records the sub-account factory, once, from `V94`.
    /// Error cases:
    /// - before `V94`, or once a factory is recorded
    /// - a zero factory address or init-code hash
    pub(crate) fn set_sub_account_factory(&mut self, factory: &SubAccountFactory) -> Result<(), String> {
        if self.protocol_version < ProtocolVersion::V94 {
            return Err(format!("sub-accounts need protocol {:?}", ProtocolVersion::V94));
        }
        if self.sub_account_factory.is_some() {
            return Err("the sub-account factory is already recorded".into());
        }
        if factory.factory == AccountId([0; 20]) || factory.init_code_hash == B256::ZERO {
            return Err("the sub-account factory is a nonzero address and init-code hash".into());
        }
        self.sub_account_factory = Some(*factory);
        Ok(())
    }

    /// Authorises and screens an owner's request, then opens its sub-account at the next index, emitting
    /// `SubAccountOpened`, or the rejection. A request whose signature and nonce pass uses its nonce even
    /// if it is then refused.
    pub(crate) fn open_sub_account(
        &mut self,
        request: &OpenSubAccountRequest,
        evidence: &AccessEvidence,
        events: &mut Events,
    ) {
        let (account, index) = (request.account, request.index);
        events.push(match self.try_open_sub_account(request, evidence) {
            Ok(sub_account) => Event::SubAccountOpened(SubAccountOpened { account, sub_account, index }),
            Err(reason) => Event::SubAccountRejected(SubAccountRejected { account, index, reason }),
        });
    }

    /// Opens the owner's sub-account `request.index` and returns its address.
    /// Error cases:
    /// - `SubAccountsUnavailable`: before `V94`, spending no nonce, or with no factory recorded
    /// - the signature, nonce or request expiry fails, or a session key signed it (see `Engine::authorise`)
    /// - access screening refuses the owner, or it has not declared
    /// - `SubAccountRefused`: the owner is itself a sub-account
    /// - `NotCredited`: the owner was never credited
    /// - `TooManySubAccounts`: the owner has `MAX_SUB_ACCOUNTS`
    /// - `SubAccountIndex`: another index than the owner's next
    fn try_open_sub_account(
        &mut self,
        request: &OpenSubAccountRequest,
        evidence: &AccessEvidence,
    ) -> Result<AccountId, Reject> {
        if self.protocol_version < ProtocolVersion::V94 {
            return Err(Reject::SubAccountsUnavailable);
        }
        let (owner, index) = (request.account, request.index);
        let hash = |domain: &Eip712Domain, auth: &RequestAuth| {
            open_sub_account_hash(domain, owner, index, auth.nonce, auth.expires_at)
        };
        self.authorise(owner, Some(&request.auth), RequestScope::Keys, hash)?;
        let domain = self.access_domain().expect("an authorised request has a domain");
        self.check_access(Some(owner), None, hash(&domain, &request.auth), Some(evidence), false, true)
            .map_err(|reason| Reject::Access { reason })?;
        let factory = self.sub_account_factory.ok_or(Reject::SubAccountsUnavailable)?;
        if self.sub_accounts.contains_key(&owner) {
            return Err(Reject::SubAccountRefused);
        }
        if !self.accounts.contains_key(&owner) {
            return Err(Reject::NotCredited);
        }
        let opened = self.sub_accounts_of(owner).len();
        let expected = u8::try_from(opened).expect("at most MAX_SUB_ACCOUNTS indexes");
        if expected == MAX_SUB_ACCOUNTS {
            return Err(Reject::TooManySubAccounts { max: MAX_SUB_ACCOUNTS });
        }
        if index != expected {
            return Err(Reject::SubAccountIndex { expected });
        }
        let sub_account = factory.address(owner, index);
        // A derived address that owns sub-accounts or is already linked would make an owner a sub-account; it
        // takes a keccak-256 collision.
        if self.sub_accounts.contains_key(&sub_account) || !self.sub_accounts_of(sub_account).is_empty() {
            return Err(Reject::SubAccountRefused);
        }
        self.sub_accounts.insert(sub_account, SubAccount { owner, index });
        if let Some(indexes) = self.hot_indexes.as_mut() {
            indexes.sub_accounts.entry(owner).or_default().push((index, sub_account));
        }
        // Deposits to the address before it opened wait for a declaration, which the owner's now stands for.
        self.index_declaration(sub_account);
        Ok(sub_account)
    }

    /// Authorises and screens an owner's transfer, then moves the cash, emitting `FundsTransferred` for the
    /// source and `FundsReceived` for the destination, or the rejection. A request whose signature and
    /// nonce pass uses its nonce even if it is then refused.
    pub(crate) fn transfer_funds(&mut self, request: &TransferRequest, evidence: &AccessEvidence, events: &mut Events) {
        let (account, to, amount) = (request.account, request.to, request.amount);
        if let Err(reason) = self.try_transfer_funds(request, evidence) {
            events.push(Event::TransferRejected(TransferRejected { account, to, amount, reason }));
            return;
        }
        events.push(Event::FundsTransferred(FundsTransferred { account, to, amount }));
        events.push(Event::FundsReceived(FundsReceived { account: to, from: account, amount }));
    }

    /// Moves `request.amount` from `request.account` to `request.to`.
    /// Error cases:
    /// - `SubAccountsUnavailable`: before `V94`, spending no nonce, or with no factory recorded
    /// - the signature, nonce or request expiry fails, or a session key signed it (see `Engine::authorise`)
    /// - access screening refuses the owner, or it has not declared
    /// - `TransferTarget`: `to` is the source itself or no account of the source's owner
    /// - `InvalidAmount` or `BelowMinimumTransfer`: an amount out of range, or below `MIN_TRANSFER`
    /// - `InsufficientFunds`: more than the source could withdraw (`Engine::withdrawable`), which leaves its
    ///   unfinalised principal and its initial requirement where they are
    fn try_transfer_funds(&mut self, request: &TransferRequest, evidence: &AccessEvidence) -> Result<(), Reject> {
        if self.protocol_version < ProtocolVersion::V94 {
            return Err(Reject::SubAccountsUnavailable);
        }
        let (from, to, amount) = (request.account, request.to, request.amount);
        let hash = |domain: &Eip712Domain, auth: &RequestAuth| {
            transfer_hash(domain, from, to, amount, auth.nonce, auth.expires_at)
        };
        self.authorise(from, Some(&request.auth), RequestScope::Funds, hash)?;
        let domain = self.access_domain().expect("an authorised request has a domain");
        self.check_access(Some(from), None, hash(&domain, &request.auth), Some(evidence), false, true)
            .map_err(|reason| Reject::Access { reason })?;
        if self.sub_account_factory.is_none() {
            return Err(Reject::SubAccountsUnavailable);
        }
        if to == from || self.standing_account(to) != self.standing_account(from) {
            return Err(Reject::TransferTarget);
        }
        if !amount.is_valid_input() {
            return Err(Reject::InvalidAmount);
        }
        if amount < MIN_TRANSFER {
            return Err(Reject::BelowMinimumTransfer { minimum: MIN_TRANSFER });
        }
        let available = self.withdrawable(from);
        if amount > available {
            return Err(Reject::InsufficientFunds { available });
        }
        self.accounts.get_mut(&from).expect("an account with funds available exists").balance -= amount;
        self.accounts.entry(to).or_default().balance += amount;
        Ok(())
    }
}

/// The address of `owner`'s sub-account `index` under `factory`, whose clones deploy init code hashing to
/// `init_code_hash`: `CREATE2(factory, keccak256(abi.encode(owner, uint256(index))), init_code_hash)`, the
/// low 20 bytes of `keccak256(0xff ++ factory ++ salt ++ init_code_hash)`.
pub fn sub_account_address(factory: AccountId, init_code_hash: B256, owner: AccountId, index: u64) -> AccountId {
    let mut encoded = [0u8; 64];
    encoded[12..32].copy_from_slice(&owner.0);
    encoded[56..].copy_from_slice(&index.to_be_bytes());
    let salt = keccak(&[&encoded]);
    let address = keccak(&[&[0xff], &factory.0, salt.as_slice(), init_code_hash.as_slice()]);
    AccountId(address[12..].try_into().expect("a keccak-256 digest's low 20 bytes"))
}

/// The keccak-256 of the EIP-1167 minimal clone's init code for `implementation`, which
/// `SubAccountFactory.cloneInitCodeHash` returns.
pub fn clone_init_code_hash(implementation: AccountId) -> B256 {
    keccak(&[&CLONE_PREFIX, &implementation.0, &CLONE_SUFFIX])
}

#[cfg(test)]
mod tests;
