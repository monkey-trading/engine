//! The engine's verifier for browsers, built for WebAssembly with wasm-bindgen. A page verifies the
//! node's attestation, then every signed response and stream frame it relies on, with the code
//! `engine verify-attestation`, `engine verify-response`, and `engine verify-frames` run:
//! `engine_verify` and `engine_wire`. The attestation names the enclave's hybrid identity, its
//! address and ML-DSA-65 key: a response verifies only with both signatures under it, and a stream
//! frame with its ECDSA signature and, within its deadline on the page's monotonic clock, an ML-DSA
//! chain point after it. Inputs are the bodies and header values exactly as received; a failed check
//! throws its message as a string.

use anyhow::Context as _;
use engine_verify::{Attestation, AttestationBundle, Bundles, RelayedCollateral, ReleaseManifest};
use engine_wire::{Connection, Deployment, PqPublicKey, Received, SentRequest, Signer};
use wasm_bindgen::prelude::*;

/// What an attestation proves: the enclave whose signed answers the page then accepts.
#[wasm_bindgen]
pub struct VerifiedAttestation {
    /// True only for a mock attestation read by `verifyMockAttestation`, where nothing proves an
    /// enclave; a page that accepts one says so on screen.
    #[wasm_bindgen(readonly)]
    pub mock: bool,
    /// The release manifest that admitted the quote; absent for a mock.
    #[wasm_bindgen(readonly, getter_with_clone, js_name = releaseName)]
    pub release_name: Option<String>,
    /// The release's name for the node's configuration file; absent for a mock.
    #[wasm_bindgen(readonly, getter_with_clone, js_name = configName)]
    pub config_name: Option<String>,
    /// `0x` and 40 lower-case hex digits: the address that signs the enclave's answers.
    #[wasm_bindgen(readonly, getter_with_clone, js_name = enclaveAddress)]
    pub enclave_address: String,
    /// The enclave's ML-DSA-65 public key in base64, which `ExpectedSigner` takes; absent for a v1
    /// bundle, of a release from before the hybrid identity.
    #[wasm_bindgen(readonly, getter_with_clone, js_name = pqPublicKey)]
    pub pq_public_key: Option<String>,
    /// `0x` and 64 hex digits: the PQ key id, keccak-256 of that key, which the bundle binds; absent
    /// for a v1 bundle.
    #[wasm_bindgen(readonly, getter_with_clone, js_name = pqKeyId)]
    pub pq_key_id: Option<String>,
    /// `0x` and 64 hex digits: SHA-256 of the API TLS key's DER SubjectPublicKeyInfo.
    #[wasm_bindgen(readonly, getter_with_clone, js_name = tlsPublicKeySha256)]
    pub tls_public_key_sha256: String,
    /// The first Unix millisecond at which every date check passes; absent for a mock. Dates are
    /// checked in whole seconds, so `nowMs` verifies exactly from `validFromMs` to `validUntilMs`.
    #[wasm_bindgen(readonly, js_name = validFromMs)]
    pub valid_from_ms: Option<f64>,
    /// The last Unix millisecond at which every date check passes; absent for a mock. A clock
    /// outside the window, such as the node's signed time, would not have given this verdict.
    #[wasm_bindgen(readonly, js_name = validUntilMs)]
    pub valid_until_ms: Option<f64>,
}

/// Who must have signed an answer, for which deployment, and the challenge the request carried.
#[wasm_bindgen]
pub struct ExpectedSigner {
    signer: Signer,
    deployment: Deployment,
    challenge: [u8; 32],
}

/// What a verified response's signature vouches for besides its body.
#[wasm_bindgen]
pub struct VerifiedResponse {
    #[wasm_bindgen(readonly)]
    pub status: u16,
    /// The node's time when it answered, in Unix milliseconds.
    #[wasm_bindgen(readonly, js_name = timeMs)]
    pub time_ms: f64,
    /// The log head's seq when it answered.
    #[wasm_bindgen(readonly, js_name = headSeq)]
    pub head_seq: u64,
}

/// Checks one signed stream connection's frames in the order received, and which of them an ML-DSA
/// chain point has confirmed. A page may show a frame once `verifyFrame` returns it, and holds it as
/// final once `confirmed` reaches it. Once a frame fails, or the page's `check` finds the oldest
/// unconfirmed frame past its deadline, every later call fails too, and the page closes the
/// connection.
#[wasm_bindgen]
pub struct FrameVerifier {
    inner: engine_wire::FrameVerifier,
}

#[wasm_bindgen]
impl ExpectedSigner {
    /// `signer` and `pqPublicKey` are the verified attestation's `enclaveAddress` and `pqPublicKey`,
    /// `chainId` and `vault` the deployment's, and `challenge` the 64 hex digits the request or
    /// connection sent. A response then verifies only with both of its signatures.
    /// Error cases:
    /// - an address is not `0x` and 40 hex digits, the key is not base64 of an ML-DSA-65 key, or the
    ///   challenge is not 64 hex digits
    #[wasm_bindgen(constructor)]
    pub fn new(
        signer: &str,
        pq_public_key: &str,
        chain_id: u64,
        vault: &str,
        challenge: &str,
    ) -> Result<ExpectedSigner, String> {
        let pq = PqPublicKey::from_base64(pq_public_key).map_err(|err| err.to_string())?;
        Self::with(Signer::hybrid(address(signer, "signer")?, pq), chain_id, vault, challenge)
    }

    /// The alpha deployment's signer, whose releases attest v1 bundles: its responses verify with
    /// ECDSA alone. Only a page configured for the alpha takes this path; nothing an attestation or
    /// a response carries selects it, and every other deployment's page builds `new ExpectedSigner`.
    /// Error cases:
    /// - as `new`, but for the key
    #[wasm_bindgen(js_name = classicalOnly)]
    pub fn classical_only(signer: &str, chain_id: u64, vault: &str, challenge: &str) -> Result<ExpectedSigner, String> {
        Self::with(Signer::classical_only(address(signer, "signer")?), chain_id, vault, challenge)
    }
}

impl ExpectedSigner {
    /// `signer`, for the deployment of `chain_id` and `vault`, under `challenge`.
    /// Error cases:
    /// - the vault is not `0x` and 40 hex digits, or the challenge is not 64 hex digits
    fn with(signer: Signer, chain_id: u64, vault: &str, challenge: &str) -> Result<ExpectedSigner, String> {
        Ok(Self {
            signer,
            deployment: Deployment { chain_id, vault: address(vault, "vault")? },
            challenge: engine_wire::parse_challenge(challenge)
                .ok_or_else(|| "the challenge is not 64 hex digits, without 0x".to_owned())?,
        })
    }
}

#[wasm_bindgen]
impl FrameVerifier {
    /// A verifier for the connection that `GET` of `pathAndQuery`, exactly as sent, opened with
    /// `expected`'s challenge, from a server whose heartbeat interval is `heartbeatIntervalMs`, or
    /// 5,000, the longest a server runs, when it is not given. Frames verify under `expected`'s identity:
    /// ECDSA on every frame and ML-DSA at its chain points, which only the alpha's
    /// `ExpectedSigner.classicalOnly` does without.
    #[wasm_bindgen(constructor)]
    pub fn new(expected: &ExpectedSigner, path_and_query: &str, heartbeat_interval_ms: Option<u32>) -> FrameVerifier {
        let connection = Connection::new(expected.challenge, path_and_query);
        let heartbeat = heartbeat_interval_ms.map_or(engine_wire::MAX_HEARTBEAT_INTERVAL_MS, u64::from);
        let inner =
            engine_wire::FrameVerifier::new(expected.signer.clone(), expected.deployment, connection, heartbeat);
        Self { inner }
    }

    /// Checks the connection's next frame, its JSON text as received at `nowMs` on the page's monotonic
    /// clock (`performance.now()`), and returns its message: the unsigned stream's frame, as JSON text.
    /// Error cases:
    /// - `nowMs` is not a finite number of zero or more
    /// - see `engine_wire::FrameVerifier::verify_text`
    #[wasm_bindgen(js_name = verifyFrame)]
    pub fn verify_frame(&mut self, frame: &str, now_ms: f64) -> Result<String, String> {
        let now = monotonic(now_ms)?;
        self.inner.verify_text(frame, now).map(|frame| frame.msg).map_err(|err| err.to_string())
    }

    /// Checks a bare chain point, its JSON text as received at `nowMs`, which a server sends when its
    /// trusted time halts its frames and before a message of 64 KiB or more: the point confirms the last
    /// frame and every frame before it. A
    /// page routes a message to this by its top-level `type`, `point`.
    /// Error cases:
    /// - `nowMs` is not a finite number of zero or more
    /// - see `engine_wire::FrameVerifier::confirm_text`
    #[wasm_bindgen(js_name = confirmPoint)]
    pub fn confirm_point(&mut self, point: &str, now_ms: f64) -> Result<(), String> {
        let now = monotonic(now_ms)?;
        self.inner.confirm_text(point, now).map(|_| ()).map_err(|err| err.to_string())
    }

    /// Checks at `nowMs` that the oldest unconfirmed frame is within its deadline, failing the
    /// connection once it is not; a page calls it on a timer, so a connection that falls silent while it
    /// holds an unconfirmed frame fails too.
    /// Error cases:
    /// - `nowMs` is not a finite number of zero or more
    /// - see `engine_wire::FrameVerifier::check`
    pub fn check(&mut self, now_ms: f64) -> Result<(), String> {
        self.inner.check(monotonic(now_ms)?).map_err(|err| err.to_string())
    }

    /// The last frame an ML-DSA chain point has confirmed, with every frame before it, or for the
    /// alpha's identity the last verified; `undefined` before one.
    #[wasm_bindgen(getter)]
    pub fn confirmed(&self) -> Option<u64> {
        self.inner.confirmed()
    }

    /// The offset of the newest log message a chain point confirmed, `<seq>:<index>`: once the connection
    /// ends, the page resumes the stream after it (`after=`) and takes what the new connection sends in
    /// place of what it showed after it; `undefined` before one.
    #[wasm_bindgen(getter, js_name = confirmedOffset)]
    pub fn confirmed_offset(&self) -> Option<String> {
        self.inner.confirmed_offset().map(str::to_owned)
    }

    /// The first frame verified since the last chain point, which a connection that ends here leaves
    /// unconfirmed with every frame after it; `undefined` when there is none.
    #[wasm_bindgen(getter, js_name = unconfirmedFrom)]
    pub fn unconfirmed_from(&self) -> Option<u64> {
        self.inner.unconfirmed().map(|(first, _)| first)
    }
}

/// Verifies the attestation `/v1/attestation` served against the release manifests' TOML texts, with
/// the collateral `/v1/attestation/collateral` served, checking every date at `nowMs`, and pinning
/// the chain to the vendor roots plus `extraRootPem` when given (a test or private chain only). A
/// v1 bundle, which binds no ML-DSA key, verifies only with `alphaClassical` true, which a page
/// passes for the alpha deployment alone. A mock quote never verifies.
/// Error cases:
/// - `nowMs` is not a finite number, or an input does not parse
/// - see `engine_verify::verify_attestation`
#[wasm_bindgen(js_name = verifyAttestation)]
pub fn verify_attestation(
    attestation: &str,
    manifests: Vec<String>,
    collateral: &str,
    now_ms: f64,
    extra_root_pem: Option<String>,
    alpha_classical: Option<bool>,
) -> Result<VerifiedAttestation, String> {
    let bundles = if alpha_classical == Some(true) { Bundles::AlphaClassical } else { Bundles::Hybrid };
    let verify = || -> anyhow::Result<VerifiedAttestation> {
        anyhow::ensure!(now_ms.is_finite(), "nowMs is not a finite number");
        let releases = manifests
            .iter()
            .enumerate()
            .map(|(index, text)| ReleaseManifest::from_toml(text).with_context(|| format!("parsing manifest {index}")))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let collateral = RelayedCollateral::from_json(collateral.as_bytes())?;
        // Certificate and list dates are whole seconds: the window below covers every millisecond
        // of its first and last second.
        let now = (now_ms / 1000.0).floor() as i64;
        let verified = engine_verify::verify_attestation(
            &parse_attestation(attestation)?,
            &releases,
            &collateral,
            extra_root_pem.as_deref(),
            now,
            bundles,
        )
        .map_err(|e| engine_verify::naming_alpha_setting(e, "alphaClassical"))?;
        let (pq_public_key, pq_key_id) = pq_fields(verified.pq_public_key.as_ref());
        Ok(VerifiedAttestation {
            mock: false,
            release_name: Some(verified.release_name),
            config_name: Some(verified.config_name),
            enclave_address: hex0x(&verified.enclave_address),
            pq_public_key,
            pq_key_id,
            tls_public_key_sha256: hex0x(&verified.tls_public_key_sha256),
            valid_from_ms: Some(verified.validity.from as f64 * 1000.0),
            valid_until_ms: Some(verified.validity.until as f64 * 1000.0 + 999.0),
        })
    };
    verify().map_err(|err| format!("{err:#}"))
}

/// Reads a mock attestation, for a development node only: the result says `mock`, and no release,
/// configuration, or time window vouches for it. A page calls this only in a development build and
/// shows that the attestation is a mock.
/// Error cases:
/// - the attestation does not parse
/// - see `engine_verify::verify_mock_attestation`
#[wasm_bindgen(js_name = verifyMockAttestation)]
pub fn verify_mock_attestation(attestation: &str) -> Result<VerifiedAttestation, String> {
    let read = || -> anyhow::Result<VerifiedAttestation> {
        let bundle: AttestationBundle = engine_verify::verify_mock_attestation(&parse_attestation(attestation)?)?;
        let (pq_public_key, pq_key_id) = pq_fields(bundle.pq_public_key.as_ref());
        Ok(VerifiedAttestation {
            mock: true,
            release_name: None,
            config_name: None,
            enclave_address: hex0x(&bundle.enclave_address),
            pq_public_key,
            pq_key_id,
            tls_public_key_sha256: hex0x(&bundle.tls_public_key_sha256),
            valid_from_ms: None,
            valid_until_ms: None,
        })
    };
    read().map_err(|err| format!("{err:#}"))
}

/// Verifies a response as `expected`'s answer to the request sent: its method, path and query, and
/// body exactly as sent; the status; the values of `X-Engine-Signature`, `X-Engine-Signature-PQ`,
/// `X-Engine-Time`, `X-Engine-Seq`, and `X-Engine-Challenge` (`null` or `undefined` when absent); and
/// the body as received. A response without a signature is never relied on, nor one without its
/// ML-DSA signature unless `expected` is classical-only.
/// Error cases:
/// - see `engine_wire::verify_received`
#[wasm_bindgen(js_name = verifyResponse)]
#[allow(clippy::too_many_arguments)]
pub fn verify_response(
    expected: &ExpectedSigner,
    method: &str,
    path_and_query: &str,
    request_body: &[u8],
    status: u16,
    signature: Option<String>,
    pq_signature: Option<String>,
    time: Option<String>,
    seq: Option<String>,
    challenge: Option<String>,
    body: &[u8],
) -> Result<VerifiedResponse, String> {
    let request = SentRequest { method, path_and_query, body: request_body };
    let received = Received {
        status,
        signature: signature.as_deref(),
        pq_signature: pq_signature.as_deref(),
        time: time.as_deref(),
        seq: seq.as_deref(),
        challenge: challenge.as_deref(),
        body,
    };
    let verified =
        engine_wire::verify_received(&expected.signer, &expected.deployment, &expected.challenge, &request, &received)
            .map_err(|err| err.to_string())?;
    Ok(VerifiedResponse { status: verified.status, time_ms: verified.time_ms as f64, head_seq: verified.head_seq })
}

/// `now_ms`, a page's monotonic clock reading, in whole milliseconds.
/// Error cases:
/// - it is not a finite number of zero or more
fn monotonic(now_ms: f64) -> Result<u64, String> {
    // A finite, non-negative f64 converts by truncation, saturating above u64's range.
    (now_ms.is_finite() && now_ms >= 0.0).then_some(now_ms as u64).ok_or_else(|| "nowMs is not a monotonic time".into())
}

/// Parses the attestation JSON.
/// Error cases:
/// - the text is not the attestation's JSON shape
fn parse_attestation(text: &str) -> anyhow::Result<Attestation> {
    serde_json::from_str(text).context("parsing the attestation")
}

/// Parses a `0x`-prefixed address of 40 hex digits in either case.
/// Error cases:
/// - no `0x` prefix, or not 40 hex digits after it
fn address(text: &str, what: &str) -> Result<[u8; 20], String> {
    let mut bytes = [0; 20];
    text.strip_prefix("0x")
        .and_then(|hex| hex::decode_to_slice(hex, &mut bytes).ok())
        .ok_or_else(|| format!("the {what} is not 0x and 40 hex digits"))?;
    Ok(bytes)
}

/// `0x` and the lower-case hex of `bytes`.
fn hex0x(bytes: &[u8]) -> String {
    format!("0x{}", hex::encode(bytes))
}

/// An attested ML-DSA-65 key as a page reads it: base64, and its id as `0x` hex.
fn pq_fields(key: Option<&PqPublicKey>) -> (Option<String>, Option<String>) {
    (key.map(PqPublicKey::to_base64), key.map(|key| hex0x(&key.key_id())))
}

#[cfg(test)]
mod tests;
