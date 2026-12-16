//! A candidate's registration authorization on the scenarios' chain: both halves of its admin key over the digest
//! naming the pair, the ML-DSA-65 half's blob deployed into the vault verifier's key store first, with the registry
//! following a vault, whose verifier checks that half.

use alloy::primitives::{Address, Bytes, U64, U256};
use alloy::sol;
use alloy::sol_types::SolCall;
use serde_json::json;

use super::{Chain, Registration, registerCall};

sol! {
    function registrationCheck() external view returns (address);
    function authorizationNonce(address adminKey) external view returns (uint256);
    function registrationDigest(address candidate, address adminKey, bytes32 adminPqKeyId) external view returns (bytes32);
    function vault() external view returns (address);
    function setCustody(address vault_, address schedule_) external;
}

/// What `register` takes beside the registration's other fields: the admin key's ML-DSA-65 public key, its ECDSA
/// signature and its ML-DSA-65 signature.
pub(super) struct Authorization {
    pub(super) pq_key: Bytes,
    pub(super) signature: Bytes,
    pub(super) pq_signature: Bytes,
}

impl Authorization {
    /// `register`'s calldata for `registration`, which names this authorization's ML-DSA-65 key.
    pub(super) fn register(self, registration: Registration) -> Vec<u8> {
        registerCall { registration, signature: self.signature, pqSignature: self.pq_signature }.abi_encode()
    }
}

impl Chain {
    /// `admin_key`'s authorization of `candidate`, with its ML-DSA-65 twin (`PqKey::twin`), whose blob it deploys
    /// first. The digest is the one `engine admin sign-registration` signs, held to the one the registry's check reads.
    pub(super) async fn authorize_registration(
        &self,
        candidate: Address,
        admin_key: &k256::ecdsa::SigningKey,
    ) -> Authorization {
        self.follow_vault().await;
        let admin = Address::from(engine_core::eip712::address(admin_key.verifying_key()).0);
        let pq = crate::admin::PqKey::twin(admin_key);
        let wire = engine_wire::PqPublicKey::from_bytes(pq.public_key().as_bytes()).expect("1952 bytes");
        crate::checkpoints::scenario::store_key(&self.provider, self.accounts[0], self.key_store, &wire).await;
        let pair = (admin, pq.public_key().key_id());
        let nonce: U256 = self.view(self.registry, authorizationNonceCall { adminKey: admin }).await;
        let chain_id = self.provider.request::<_, U64>("eth_chainId", ()).await.unwrap().to::<u64>();
        let (separator, struct_hash) =
            crate::admin::registration_typed_hashes(chain_id, self.registry, candidate, pair, nonce.to::<u64>());
        let digest = crate::admin::ledger::typed_digest(separator, struct_hash);
        let check = self.view(self.registry, registrationCheckCall {}).await;
        let read = self.view(check, registrationDigestCall { candidate, adminKey: admin, adminPqKeyId: pair.1 }).await;
        assert_eq!(read, digest, "the registration digest is the registry's");
        Authorization {
            pq_key: Bytes::from(pq.public_key().as_bytes().to_vec()),
            signature: engine_core::eip712::sign(admin_key, &digest).to_vec().into(),
            pq_signature: pq.sign(digest).expect("AWS-LC signs").signature.as_bytes().to_vec().into(),
        }
    }

    /// Has a registry that follows no vault yet follow the chain's, with no schedule, as a deployment's timelock does
    /// before candidates register: the registry checks a registration's ML-DSA-65 half through that vault's
    /// verifier. The timelock's call is made at once, with no delay, so no block moves; a registry that follows a
    /// vault already, the chain's or a stand-in, is left as it is.
    async fn follow_vault(&self) {
        if !self.view(self.registry, vaultCall {}).await.is_zero() {
            return;
        }
        self.impersonate(self.governance).await;
        let custody = setCustodyCall { vault_: self.vault, schedule_: Address::ZERO };
        self.send(self.governance, self.registry, custody.abi_encode()).await;
        self.rpc("anvil_stopImpersonatingAccount", json!([self.governance])).await;
    }
}
