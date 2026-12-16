//! A client key that signs requests and operator commands under the harness's domain.

use engine_core::Engine;
use engine_core::auth::RequestAuth;
use engine_core::command::{AdminCommand, AdminRequest, Command, OrderRequest};
use engine_core::eip712::{self, B256, Eip712Domain, admin_hash, cancel_hash, order_hash, withdrawal_hash};
use engine_core::hybrid::{PqAuth, PqPublicKey, PqSignature, pq_message};
use engine_core::types::{AccountId, Millis, OrderId};
use k256::ecdsa::SigningKey;
use ml_dsa::{ExpandedSigningKey, MlDsa65, Seed};

use crate::common::{CHAIN_ID, OPERATOR_SEED, VAULT, f, start};

/// A client key, the account it controls, and the domain it signs under.
pub struct Client {
    pub key: SigningKey,
    pub account: AccountId,
    pub domain: Eip712Domain,
    /// The expiry every request this client signs carries.
    pub expires_at: Millis,
}

impl Client {
    /// A distinct key per `seed`, signing under the signed harness's domain, with requests that
    /// expire a minute after the harness starts.
    pub fn new(seed: u8) -> Self {
        let key = SigningKey::from_slice(&[seed; 32]).expect("a valid scalar");
        let account = eip712::address(key.verifying_key());
        Client { key, account, domain: eip712::domain(CHAIN_ID, VAULT), expires_at: start() + 60_000 }
    }

    /// `req` with this key's signature over it and `nonce`, whatever account it names.
    pub fn order(&self, nonce: u64, mut req: OrderRequest) -> Command {
        let hash = order_hash(&self.domain, &req, nonce, self.expires_at);
        req.auth = Some(self.auth(nonce, hash));
        Command::PlaceOrder(req)
    }

    /// The operator key the `V8` harness records.
    pub fn operator() -> Self {
        Client::new(OPERATOR_SEED)
    }

    /// `command` with this key's signature over it and `nonce`, as the operator sends it.
    pub fn admin(&self, nonce: u64, command: AdminCommand) -> Command {
        let hash = admin_hash(&self.domain, &command, nonce, self.expires_at);
        Command::SignedAdmin(Box::new(AdminRequest { command, auth: self.auth(nonce, hash) }))
    }

    /// `command` signed for `engine`: with the harness's ML-DSA-65 key's signature too once `engine` records the
    /// operator's ML-DSA-65 key id (`admin_hybrid`), with this key's alone before (`admin`).
    pub fn admin_for(&self, engine: &Engine, nonce: u64, command: AdminCommand) -> Command {
        match engine.operator().and_then(|operator| operator.pq_key_id) {
            Some(_) => self.admin_hybrid(nonce, command),
            None => self.admin(nonce, command),
        }
    }

    /// `admin`, with the harness's ML-DSA-65 key's signature beside this key's, as an operator whose ML-DSA-65 key
    /// id the log records sends it (`harness_pq`).
    pub fn admin_hybrid(&self, nonce: u64, command: AdminCommand) -> Command {
        self.admin_paired(nonce, command, OPERATOR_SEED)
    }

    /// `admin`, with the signature of the ML-DSA-65 key from `pq_seed` (`pq_key`) beside this key's, as the pair of
    /// an admin key the registry names sends it.
    pub fn admin_paired(&self, nonce: u64, command: AdminCommand, pq_seed: u8) -> Command {
        let hash = admin_hash(&self.domain, &command, nonce, self.expires_at);
        let auth = RequestAuth { pq: Some(pq_auth(pq_seed, hash)), ..self.auth(nonce, hash) };
        Command::SignedAdmin(Box::new(AdminRequest { command, auth }))
    }

    /// A signed cancel of `order_id` for this account.
    pub fn cancel(&self, nonce: u64, order_id: OrderId) -> Command {
        let hash = cancel_hash(&self.domain, self.account, order_id, nonce, self.expires_at);
        Command::CancelOrder { account: self.account, order_id, auth: Some(self.auth(nonce, hash)) }
    }

    /// A signed withdrawal of `amount` for this account.
    pub fn withdraw(&self, nonce: u64, amount: &str) -> Command {
        let hash = withdrawal_hash(&self.domain, self.account, f(amount), nonce, self.expires_at);
        Command::Withdraw { account: self.account, amount: f(amount), auth: Some(self.auth(nonce, hash)) }
    }

    /// A signed registration of `session_key` for this account until `session_expires_at`.
    pub fn register_session_key(&self, nonce: u64, session_key: AccountId, session_expires_at: Millis) -> Command {
        let hash = eip712::session_key_registration_hash(
            &self.domain,
            self.account,
            session_key,
            session_expires_at,
            nonce,
            self.expires_at,
        );
        Command::RegisterSessionKey {
            account: self.account,
            session_key,
            expires_at: session_expires_at,
            auth: Some(self.auth(nonce, hash)),
        }
    }

    /// A signed revocation of `session_key` for this account.
    pub fn revoke_session_key(&self, nonce: u64, session_key: AccountId) -> Command {
        let hash = eip712::session_key_revocation_hash(&self.domain, self.account, session_key, nonce, self.expires_at);
        Command::RevokeSessionKey { account: self.account, session_key, auth: Some(self.auth(nonce, hash)) }
    }

    /// This key's signature over `hash`, with `nonce` and this client's expiry, ECDSA alone.
    fn auth(&self, nonce: u64, hash: B256) -> RequestAuth {
        RequestAuth { nonce, expires_at: self.expires_at, signature: eip712::sign(&self.key, &hash), pq: None }
    }
}

/// The ML-DSA-65 key whose id the harness records for its operator before `V108`, whose seed is 32 bytes of
/// `OPERATOR_SEED`: the second half of every admin command the harness signs once an id is recorded, whichever
/// ECDSA key signs the first.
pub fn harness_pq() -> ExpandedSigningKey<MlDsa65> {
    pq_key(OPERATOR_SEED)
}

/// `harness_pq`'s public key.
pub fn harness_pq_public() -> PqPublicKey {
    pq_public(OPERATOR_SEED)
}

/// `harness_pq`'s signature over `engine.hybrid.v1 ‖ digest`, beside its key.
pub fn harness_pq_auth(digest: B256) -> PqAuth {
    pq_auth(OPERATOR_SEED, digest)
}

/// The ML-DSA-65 key whose seed is 32 bytes of `seed`.
pub fn pq_key(seed: u8) -> ExpandedSigningKey<MlDsa65> {
    ExpandedSigningKey::from_seed(&Seed::from([seed; 32]))
}

/// `pq_key(seed)`'s public key.
pub fn pq_public(seed: u8) -> PqPublicKey {
    PqPublicKey::from_bytes(&pq_key(seed).verifying_key().encode()).expect("an encoded key")
}

/// `pq_key(seed)`'s signature over `engine.hybrid.v1 ‖ digest`, beside its key.
pub fn pq_auth(seed: u8, digest: B256) -> PqAuth {
    let signature = pq_key(seed).sign_deterministic(&pq_message(digest), &[]).expect("an empty context");
    PqAuth { public_key: pq_public(seed), signature: PqSignature::from_bytes(&signature.encode()).expect("3309 bytes") }
}
