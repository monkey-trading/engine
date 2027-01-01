//! This module holds the cloud prover's service account key and the access tokens it trades the key for.
//!
//! A service account key is a JSON file that holds the account's address, its RSA private key and the endpoint that
//! issues tokens. The side signs a short-lived assertion with the key, as RFC 7523 describes. The endpoint answers with
//! an access token for an hour. The assertion is Google's protocol, so its signature is RSA with SHA-256 alone. The
//! token only starts and deletes instances and moves the bucket's objects. A proof's inputs are public, and the vault
//! verifies the proof on chain. A holder of the token can therefore delay a proof, but cannot make a false one pass.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, anyhow, ensure};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::pki_types::pem::PemObject;
use serde::Deserialize;
use tokio::sync::Mutex;
use tokio::time::Instant;

/// The scopes that the token asks for. Compute Engine starts, reads and deletes instances, and Cloud Storage moves the
/// bucket's objects. The service account's roles limit what either scope allows.
const SCOPES: &str = "https://www.googleapis.com/auth/compute https://www.googleapis.com/auth/devstorage.read_write";
/// How long an assertion is valid for, the longest the endpoint accepts.
const ASSERTION_SECS: u64 = 3_600;
/// How long before its expiry a token is traded for a new one.
const REFRESH_MARGIN: Duration = Duration::from_secs(300);
/// The most bytes a token answer may hold.
const MAX_TOKEN_ANSWER: usize = 64 * 1024;
/// The longest a token is held, the hour that the endpoint issues tokens for. A longer lifetime in an answer counts as
/// an hour.
const MAX_TOKEN_SECS: u64 = 3_600;

/// The fields of a service account key that the side reads.
#[derive(Deserialize)]
struct KeyFile {
    client_email: String,
    private_key: String,
    token_uri: String,
}

/// A service account key, and the access token it was last traded for.
pub(super) struct ServiceKey {
    email: String,
    key: RsaKeyPair,
    token_uri: String,
    token: Mutex<Option<(String, Instant)>>,
}

impl std::fmt::Debug for ServiceKey {
    /// Writes the account's address, never the key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceKey").field("email", &self.email).finish_non_exhaustive()
    }
}

/// An access token answer.
#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    expires_in: u64,
}

impl ServiceKey {
    /// Returns the key that the JSON `json` holds. No error quotes the JSON or the key, since either could hold the
    /// private key.
    /// Error cases:
    /// - the JSON is not an object with `client_email`, `private_key` and `token_uri`
    /// - its private key is no PKCS #8 RSA key in PEM
    /// - its token endpoint is not HTTPS, outside a test
    pub(super) fn parse(json: &[u8]) -> anyhow::Result<Self> {
        let file: KeyFile = serde_json::from_slice(json).map_err(|_| {
            anyhow!("the service account key is not a JSON object with client_email, private_key and token_uri")
        })?;
        let der = PrivatePkcs8KeyDer::from_pem_slice(file.private_key.as_bytes())
            .map_err(|_| anyhow!("the service account key's private_key is no PKCS #8 key in PEM"))?;
        let key = RsaKeyPair::from_pkcs8(der.secret_pkcs8_der())
            .map_err(|_| anyhow!("the service account key's private_key is no RSA key"))?;
        ensure!(
            cfg!(test) || file.token_uri.starts_with("https://"),
            "the service account key's token endpoint {} is not HTTPS",
            file.token_uri
        );
        Ok(Self { email: file.client_email, key, token_uri: file.token_uri, token: Mutex::new(None) })
    }

    /// Returns an access token, traded for afresh once the last is within `REFRESH_MARGIN` of its expiry.
    /// Error cases:
    /// - the assertion cannot be signed, or the endpoint fails or answers with no token
    pub(super) async fn token(&self, client: &reqwest::Client) -> anyhow::Result<String> {
        let mut held = self.token.lock().await;
        if let Some((token, expires)) = held.as_ref()
            && Instant::now() + REFRESH_MARGIN < *expires
        {
            return Ok(token.clone());
        }
        let assertion = self.assertion()?;
        let body = format!("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion={assertion}");
        let response = client
            .post(&self.token_uri)
            .header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .context("asking for an access token")?;
        let status = response.status();
        let bytes = crate::standby::read_bounded(response, MAX_TOKEN_ANSWER, "an access token answer").await?;
        ensure!(status.is_success(), "the token endpoint answered {status}: {}", String::from_utf8_lossy(&bytes));
        // The answer holds the token, so a failure to decode it quotes nothing.
        let answer: TokenAnswer = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow!("the token answer is not a JSON object with access_token and expires_in"))?;
        let expires = Instant::now() + Duration::from_secs(answer.expires_in.min(MAX_TOKEN_SECS));
        *held = Some((answer.access_token.clone(), expires));
        Ok(answer.access_token)
    }

    /// Returns an assertion of the account, signed with its key. Its times come from the wall clock. On the trading
    /// server, trusted time keeps the enclave's wall clock within 100 ms of true time. A wrong clock only makes the
    /// endpoint reject the assertion. The side then gets no token and starts no proof.
    /// Error cases:
    /// - the wall clock reads before 1970, or the key cannot sign
    fn assertion(&self) -> anyhow::Result<String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).context("the wall clock reads before 1970")?.as_secs();
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let claims = serde_json::json!({
            "iss": self.email,
            "scope": SCOPES,
            "aud": self.token_uri,
            "iat": now,
            "exp": now + ASSERTION_SECS,
        });
        let claims = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?);
        let signed = format!("{header}.{claims}");
        let mut signature = vec![0; self.key.public_modulus_len()];
        self.key
            .sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), signed.as_bytes(), &mut signature)
            .map_err(|e| anyhow!("signing the assertion: {e}"))?;
        Ok(format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key whose JSON is a string, as when an operator quotes the key's file before encoding it, is rejected with an
    /// error that quotes none of it. So is a key whose private key is not PEM.
    #[test]
    fn a_malformed_key_is_rejected_without_quoting_it() {
        let secret = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\n-----END PRIVATE KEY-----\n";
        let object = serde_json::json!({ "client_email": "a@p.iam.gserviceaccount.com", "private_key": secret,
            "token_uri": "https://oauth2.googleapis.com/token" });
        let quoted = serde_json::to_vec(&object.to_string()).unwrap();
        for json in [quoted, serde_json::to_vec(&object).unwrap()] {
            let error = format!("{:#}", ServiceKey::parse(&json).unwrap_err());
            assert!(!error.contains("MIIE") && !error.contains("PRIVATE KEY"), "the error quotes the key: {error}");
        }
    }
}
