//! `engine admin`'s calls to a node's API: HTTP/1.1 over TLS pinned to the node's attested key. Each call is wrapped
//! to the encryption key that the node's attestation identifies beside the pinned TLS key (`engine_wire::wrap`), as a
//! client's requests are. A node with `api.require_wrapped` set therefore accepts the call.
//!
//! The pin already keeps a call private, because no party but the enclave holds the pinned key. A call therefore goes
//! unwrapped to a node whose attestation identifies no encryption key, which is the case for a release from before the
//! key. It also goes unwrapped to a node that answers the attestation with 404, such as a test's stand-in.

use anyhow::{Context, anyhow, bail, ensure};
use engine_core::auth::Operator;
use engine_core::bounds::check_command_bytes;
use engine_core::command::{AdminRequest, Command};
use engine_core::eip712::B256;
use engine_core::event::Event;
use engine_verify::Attestation;
use engine_wire::wrap::{EncryptionKey, Exchange, InnerAnswer, InnerRequest, WRAPPED_PATH, wrap};
use hpke::rand_core::UnwrapErr;
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::header::{CONTENT_TYPE, HOST};
use hyper::{Method, Request, StatusCode, Uri};
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;
use tokio::time::timeout;

use crate::admin::{CALL_TIMEOUT, input, tls};

/// A node's API: its `https://host:port` URL, and the hash its TLS key must have.
pub(crate) struct NodeApi {
    pub url: Uri,
    pub pin: [u8; 32],
}

/// What `GET /v1/operator` says of the operator in effect, as far as signing needs it.
#[derive(serde::Deserialize)]
struct OperatorRead {
    pq_key_id: Option<B256>,
}

/// `operator` as the node's log has it now, the identity every admin command is signed with: with its ML-DSA-65 key
/// id once the log records the operator's, and with none before, as the engine refuses an ML-DSA-65 half it expects
/// none of.
/// Error cases:
/// - see `call`
/// - the log records an id, and `operator` names none: the signer holds no ML-DSA-65 key file
pub(crate) async fn recorded_identity(node: &NodeApi, operator: &Operator) -> anyhow::Result<Operator> {
    let OperatorRead { pq_key_id } = call(node, Method::GET, "/v1/operator", None).await?;
    match (pq_key_id, operator.pq_key_id) {
        (None, _) => Ok(Operator { pq_key_id: None, ..*operator }),
        (Some(id), None) => bail!(
            "the log records the operator's ML-DSA-65 key {id}, which signs every command beside the ECDSA key: pass \
             --pq-key-file, or set OPERATOR_PQ_KEY_FILE"
        ),
        (Some(_), Some(_)) => Ok(*operator),
    }
}

/// Posts a signed admin request to the node and returns the events it produced, refusing first a request the node
/// would not sequence for its size.
/// Error cases:
/// - the request's command could take more than `MAX_COMMAND_BYTES` encoded (`check_command_bytes`)
/// - see `call`
pub(crate) async fn submit(node: &NodeApi, req: &AdminRequest) -> anyhow::Result<Vec<Event>> {
    check_command_bytes(&Command::SignedAdmin(Box::new(req.clone())))
        .map_err(|reason| anyhow!("{reason}; not sent"))?;
    call(node, Method::POST, "/v1/admin", Some(serde_json::to_string(req)?)).await
}

/// Makes one call to the node over TLS pinned to its key, wrapped to its encryption key when its attestation identifies
/// one, and parses its JSON reply. The attestation's read and the call share one `CALL_TIMEOUT`.
/// Error cases:
/// - the node URL is not an `https://host:port` URL: another scheme, or a path or query
/// - the node cannot be reached, its TLS key is not the pinned one, or the attestation's read and the call together
///   take longer than `CALL_TIMEOUT`
/// - the attestation answers with a status other than 200 or 404, does not decode, or identifies another TLS key than
///   the pinned one
/// - the wrapped request is rejected, or its answer does not open
/// - a status other than 200, reported with the node's error body
/// - a reply that is not the expected JSON
pub(crate) async fn call<T: DeserializeOwned>(
    node: &NodeApi,
    method: Method,
    path: &str,
    body: Option<String>,
) -> anyhow::Result<T> {
    authority(node)?;
    let target = format!("{method} {}{}", node.url, path.trim_start_matches('/'));
    let body = body.unwrap_or_default().into_bytes();
    let exchanges = async {
        match encryption_key(node).await? {
            Some(key) => wrapped(node, &key, method, path, body).await,
            None => exchange(node, method, path, body).await,
        }
    };
    let (status, reply) = timeout(CALL_TIMEOUT, exchanges)
        .await
        .with_context(|| format!("{target}: no answer within {CALL_TIMEOUT:?}"))?
        .with_context(|| target.clone())?;
    if status != StatusCode::OK {
        bail!("{target}: {status} {}", String::from_utf8_lossy(&reply));
    }
    serde_json::from_slice(&reply).with_context(|| format!("{target}: unexpected reply"))
}

/// Wraps `method` of `path` with `body` to `key`, and posts it to the wrapped route. Returns the status and body of the
/// answer that the wrapped answer carries.
/// Error cases:
/// - see `exchange`
/// - the wrapped request is rejected, or its answer does not open or is not an answer
async fn wrapped(
    node: &NodeApi,
    key: &EncryptionKey,
    method: Method,
    path: &str,
    body: Vec<u8>,
) -> anyhow::Result<(StatusCode, Bytes)> {
    let request =
        InnerRequest { method: method.to_string(), path: path.to_owned(), challenge: None, version: None, body };
    let (sealed, mut client) = wrap(key, Exchange::Request, &request.encode(), &mut UnwrapErr(getrandom::SysRng))?;
    let (status, answer) = exchange(node, Method::POST, WRAPPED_PATH, sealed).await?;
    if status != StatusCode::OK {
        bail!("the wrapped request was refused: {status} {}", String::from_utf8_lossy(&answer));
    }
    let inner = InnerAnswer::decode(&client.unwrap(&answer).context("the wrapped answer does not open")?)
        .context("the wrapped answer is not an answer")?;
    Ok((StatusCode::from_u16(inner.status)?, Bytes::from(inner.body)))
}

/// Returns the encryption key the node's attestation identifies, read over the pinned connection. The attestation
/// served there is the pinned enclave's, and its bundle binds the key beside the TLS key that the pin identifies.
/// `None` for a node whose attestation identifies no encryption key, as one of a release from before the key, or that
/// answers the attestation with 404, such as a test's stand-in.
/// Error cases:
/// - see `exchange`
/// - the attestation answers with a status other than 200 or 404
/// - the attestation does not decode, or its bundle identifies another TLS key than the pinned one
async fn encryption_key(node: &NodeApi) -> anyhow::Result<Option<EncryptionKey>> {
    let (status, reply) = exchange(node, Method::GET, "/v1/attestation", Vec::new()).await?;
    match status {
        StatusCode::OK => {}
        StatusCode::NOT_FOUND => return Ok(None),
        status => bail!("the attestation: {status} {}", String::from_utf8_lossy(&reply)),
    }
    let attestation: Attestation = serde_json::from_slice(&reply).context("the attestation does not parse")?;
    let bundle = attestation.served_bundle().context("the attestation's bundle")?;
    ensure!(
        bundle.tls_public_key_sha256 == node.pin,
        "the attestation names the TLS key 0x{}, not the pinned 0x{}",
        hex::encode(bundle.tls_public_key_sha256),
        hex::encode(node.pin)
    );
    Ok(bundle.encryption_key)
}

/// Returns the host and port of the node's URL.
/// Error cases:
/// - the URL is not an `https://host:port` URL: another scheme, or a path or query
fn authority(node: &NodeApi) -> anyhow::Result<&hyper::http::uri::Authority> {
    let url = &node.url;
    match (url.scheme_str(), url.authority(), url.path(), url.query()) {
        (Some("https"), Some(authority), "/", None) => Ok(authority),
        _ => bail!("the node URL must be https://host:port, not {url}"),
    }
}

/// Makes one HTTP/1.1 exchange with the node over TLS pinned to its key: the status and the body. The caller bounds
/// its time.
/// Error cases:
/// - the node URL is not an `https://host:port` URL: another scheme, or a path or query
/// - the node cannot be reached, or its TLS key is not the pinned one
async fn exchange(node: &NodeApi, method: Method, path: &str, body: Vec<u8>) -> anyhow::Result<(StatusCode, Bytes)> {
    let authority = authority(node)?;
    let content_type = if path == WRAPPED_PATH { "application/octet-stream" } else { "application/json" };
    let (host, port) = input::socket_target(authority);
    let stream = tls::connect(host, port, node.pin).await?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(HOST, authority.as_str())
        .header(CONTENT_TYPE, content_type)
        .body(Full::new(Bytes::from(body)))?;
    // The connection closes once the response is read and `sender` is dropped.
    let response = async move {
        let response = sender.send_request(request).await?;
        let status = response.status();
        anyhow::Ok((status, response.into_body().collect().await?.to_bytes()))
    };
    let (response, _) = tokio::join!(response, connection);
    response
}

#[cfg(test)]
mod tests {
    use engine_core::bounds::MAX_COMMAND_BYTES;
    use engine_core::command::AdminCommand;
    use k256::ecdsa::SigningKey;

    use super::*;
    use crate::admin::sign;
    use crate::test_support::dev_config;

    #[tokio::test]
    async fn a_request_too_large_to_sequence_is_not_sent() {
        // Nothing listens on the discard port, so a request that was sent would fail to connect instead.
        let node = NodeApi { url: "https://127.0.0.1:9".parse().unwrap(), pin: [0; 32] };
        let key = SigningKey::from_slice(&[0x42; 32]).unwrap();
        let command = AdminCommand::SetNotice { text: "x".repeat(MAX_COMMAND_BYTES) };
        let request = sign(&key, &dev_config().operator().unwrap(), command, 0, 1);
        let err = submit(&node, &request).await.unwrap_err().to_string();
        assert!(err.contains(&format!("over {MAX_COMMAND_BYTES}")) && err.contains("not sent"), "{err}");
    }
}
