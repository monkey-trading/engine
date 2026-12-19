//! `engine admin`'s calls to a node's API: HTTP/1.1 over TLS pinned to the node's attested key.

use anyhow::{Context, anyhow, bail};
use engine_core::auth::Operator;
use engine_core::bounds::check_command_bytes;
use engine_core::command::{AdminRequest, Command};
use engine_core::eip712::B256;
use engine_core::event::Event;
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

/// Makes one HTTP/1.1 call to the node over TLS pinned to its key, and parses its JSON reply.
/// Error cases:
/// - the node URL is not an `https://host:port` URL: another scheme, or a path or query
/// - the node cannot be reached, its TLS key is not the pinned one, or it does not answer within
///   `CALL_TIMEOUT`
/// - a status other than 200, reported with the node's error body
/// - a reply that is not the expected JSON
pub(crate) async fn call<T: DeserializeOwned>(
    node: &NodeApi,
    method: Method,
    path: &str,
    body: Option<String>,
) -> anyhow::Result<T> {
    let url = &node.url;
    let (Some("https"), Some(authority), "/", None) = (url.scheme_str(), url.authority(), url.path(), url.query())
    else {
        bail!("the node URL must be https://host:port, not {url}");
    };
    let target = format!("{method} {url}{}", path.trim_start_matches('/'));
    let exchange = async {
        let (host, port) = input::socket_target(authority);
        let stream = tls::connect(host, port, node.pin).await?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(HOST, authority.as_str())
            .header(CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(body.unwrap_or_default())))?;
        // The connection closes once the response is read and `sender` is dropped.
        let response = async move {
            let response = sender.send_request(request).await?;
            let status = response.status();
            anyhow::Ok((status, response.into_body().collect().await?.to_bytes()))
        };
        let (response, _) = tokio::join!(response, connection);
        response
    };
    let (status, reply) = timeout(CALL_TIMEOUT, exchange)
        .await
        .with_context(|| format!("{target}: no answer within {CALL_TIMEOUT:?}"))?
        .with_context(|| target.clone())?;
    if status != StatusCode::OK {
        bail!("{target}: {status} {}", String::from_utf8_lossy(&reply));
    }
    serde_json::from_slice(&reply).with_context(|| format!("{target}: unexpected reply"))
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
