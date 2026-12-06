//! The standby's config: what it follows and how it watches for its promotion.

use std::time::Duration;

use serde::Deserialize;

/// Standby mode: follow the operator in effect and take over when the registry promotes this
/// node's candidate after the liveness timeout.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StandbySection {
    /// The operator in effect's API origin, for its `/v1/stream`; the archive is read from
    /// `mirrors` first and the operator itself last, since the operator may be dead exactly when
    /// the archive matters. Every origin must serve the same public bytes.
    pub operator: String,
    /// Archive mirrors (#48's) to backfill and refresh from, tried in order before `operator`.
    #[serde(default)]
    pub mirrors: Vec<String>,
    /// The enclave address the operator's verified attestation names; every stream frame verifies
    /// against it, so the host that carries the connection authenticates nothing.
    pub enclave: engine_core::types::AccountId,
    /// The id of the ML-DSA-65 key the same verified attestation names, as `engine verify-attestation`
    /// prints it: keccak-256 of the key, which each stint takes from the operator's attestation and
    /// holds to this id. The stream's chain points verify under it. A promotion, which moves the
    /// vault's signer to another key, needs the new operator's id here. Every deployment's standby
    /// names one but the alpha's (`alpha_classical`).
    #[serde(default)]
    pub pq_key_id: Option<engine_core::eip712::B256>,
    /// Follow with ECDSA alone: true only for a standby of the alpha deployment, whose releases attest no
    /// ML-DSA key. Nothing the operator serves selects it.
    #[serde(default)]
    pub alpha_classical: bool,
    /// How often the vault and registry are polled for this candidate's promotion.
    #[serde(default = "StandbySection::default_poll_interval", with = "humantime_serde")]
    pub poll_interval: Duration,
    /// Accept the operator's self-signed or private-CA TLS certificate. Development only: the
    /// enclave-keyed frame signatures remain the authenticity boundary; a production build
    /// refuses this.
    #[serde(default)]
    pub danger_accept_invalid_certs: bool,
}

impl StandbySection {
    fn default_poll_interval() -> Duration {
        Duration::from_secs(30)
    }
}
