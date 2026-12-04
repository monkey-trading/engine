//! The beacon node's API: the finalized block's header, a block's header by its root, a state's fork, the fork
//! schedule and the state. All come from a node the host reaches, so none is trusted. A header counts only once its
//! root matches the EIP-4788 entry the Ethereum quorum reads, the fork only once the state names it, the
//! state only once it hashes to the header's `state_root`, and `SeedRelay` checks them again on chain.
//! Each read is bounded in time and size, TLS trusts only the roots compiled into this binary, and errors
//! never carry the URL, which may hold a key. The fork schedule, unlike the rest, has nothing to check it against:
//! see `fork_watch`.

use std::time::Duration;

use alloy::primitives::{B256, FixedBytes};
use anyhow::{Context, anyhow, ensure};
use reqwest::Url;
use reqwest::header::ACCEPT;
use reqwest::{Certificate, Client, Response, redirect};
use serde::Deserialize;
use tokio::time::timeout;

use crate::config::{SeedRelaySection, redact};
use crate::seed_relay::BeaconBlockHeader;
use crate::seed_relay::fork_watch::ScheduledFork;

/// The most a header or fork answer may hold.
const MAX_JSON_BYTES: usize = 64 * 1024;
/// The most a state may hold: a mainnet Fulu state is about 340 MB.
pub(crate) const MAX_STATE_BYTES: usize = 1 << 30;

/// Reads headers and states from one beacon node.
pub(crate) struct BeaconApi {
    http: Client,
    base: Url,
    redactions: Vec<String>,
    timeout: Duration,
    state_timeout: Duration,
}

#[derive(Deserialize)]
struct HeaderAnswer {
    data: HeaderData,
}

#[derive(Deserialize)]
struct HeaderData {
    header: SignedHeader,
}

#[derive(Deserialize)]
struct SignedHeader {
    message: BeaconBlockHeader,
}

#[derive(Deserialize)]
struct ScheduleAnswer {
    data: Vec<ScheduleEntry>,
}

/// One fork of the schedule; the beacon API writes its epoch as a decimal string.
#[derive(Deserialize)]
struct ScheduleEntry {
    current_version: FixedBytes<4>,
    epoch: String,
}

#[derive(Deserialize)]
struct ForkAnswer {
    data: ForkData,
}

#[derive(Deserialize)]
struct ForkData {
    current_version: FixedBytes<4>,
}

impl BeaconApi {
    /// Builds the client without a request.
    /// Error cases:
    /// - the URL is not delivered or does not parse, or the TLS roots or client do not build
    pub(crate) fn new(cfg: &SeedRelaySection) -> anyhow::Result<Self> {
        let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .map(|cert| Certificate::from_der(cert))
            .collect::<Result<Vec<_>, _>>()
            .context("loading the beacon API's TLS roots")?;
        let http = Client::builder()
            .user_agent(concat!("engine-seed-relay/", env!("CARGO_PKG_VERSION")))
            .tls_certs_only(roots)
            .no_proxy()
            // A redirect would leave the origin the attested config fixes, carrying any key with it.
            .redirect(redirect::Policy::none())
            .connect_timeout(cfg.rpc_timeout)
            .build()
            .context("building the beacon API client")?;
        Ok(Self {
            http,
            base: cfg.beacon_api.expose()?,
            redactions: cfg.beacon_api.redactions()?,
            timeout: cfg.rpc_timeout,
            state_timeout: cfg.state_timeout,
        })
    }

    /// The finalized block's header.
    /// Error cases:
    /// - the request fails, times out, answers other than 200, or answers more than 64 KiB or not a
    ///   header
    pub(crate) async fn finalized_header(&self) -> anyhow::Result<BeaconBlockHeader> {
        self.header("finalized").await.context("the finalized header")
    }

    /// The header of the block whose root is `root`, as the beacon node gives it: its caller checks that
    /// it hashes to `root`.
    /// Error cases:
    /// - as `finalized_header`
    pub(crate) async fn block_header(&self, root: B256) -> anyhow::Result<BeaconBlockHeader> {
        self.header(&root.to_string()).await.with_context(|| format!("the header of block {root}"))
    }

    /// The `fork.current_version` of the state after the block at `slot`, as the beacon node names it,
    /// read without the state.
    /// Error cases:
    /// - the request fails, times out, answers other than 200, or answers more than 64 KiB or not a fork
    pub(crate) async fn state_fork(&self, slot: u64) -> anyhow::Result<[u8; 4]> {
        let url = self.url(&format!("eth/v1/beacon/states/{slot}/fork"));
        let read = self.read(self.http.get(url), self.timeout, MAX_JSON_BYTES).await;
        let body = read.with_context(|| format!("the fork of the state at slot {slot}"))?;
        let answer: ForkAnswer = serde_json::from_slice(&body).context("decoding a state's fork")?;
        Ok(answer.data.current_version.0)
    }

    /// The forks the beacon node schedules, in the order it lists them.
    /// Error cases:
    /// - the request fails, times out, answers other than 200, or answers more than 64 KiB or not a schedule
    pub(crate) async fn fork_schedule(&self) -> anyhow::Result<Vec<ScheduledFork>> {
        let url = self.url("eth/v1/config/fork_schedule");
        let body = self.read(self.http.get(url), self.timeout, MAX_JSON_BYTES).await.context("the fork schedule")?;
        let answer: ScheduleAnswer = serde_json::from_slice(&body).context("decoding the fork schedule")?;
        answer
            .data
            .into_iter()
            .map(|entry| {
                let epoch = entry.epoch.parse().with_context(|| format!("a fork's epoch {:?}", entry.epoch))?;
                Ok(ScheduledFork { version: entry.current_version.0, epoch })
            })
            .collect()
    }

    /// The header the beacon API names by `id`, a root or `finalized`.
    /// Error cases:
    /// - as `finalized_header`
    async fn header(&self, id: &str) -> anyhow::Result<BeaconBlockHeader> {
        let url = self.url(&format!("eth/v1/beacon/headers/{id}"));
        let body = self.read(self.http.get(url), self.timeout, MAX_JSON_BYTES).await?;
        let answer: HeaderAnswer = serde_json::from_slice(&body).context("decoding a header")?;
        Ok(answer.data.header.message)
    }

    /// The state after the block at `slot`, serialized; the beacon node must name it a Fulu or a Gloas
    /// state.
    /// Error cases:
    /// - the request fails, takes longer than `state_timeout`, answers other than 200, names another
    ///   fork, or answers more than `MAX_STATE_BYTES`
    pub(crate) async fn state(&self, slot: u64) -> anyhow::Result<Vec<u8>> {
        let url = self.url(&format!("eth/v2/debug/beacon/states/{slot}"));
        let request = self.http.get(url).header(ACCEPT, "application/octet-stream");
        let read = async {
            let response = self.send(request).await?;
            let version = response.headers().get("eth-consensus-version").and_then(|v| v.to_str().ok());
            // A fork's state needs a node release that reads it, and a relay that accepts its version.
            ensure!(
                matches!(version, Some("fulu" | "gloas")),
                "the beacon node serves a {version:?} state; this node reads Fulu and Gloas states only"
            );
            self.body(response, MAX_STATE_BYTES).await
        };
        timeout(self.state_timeout, read)
            .await
            .map_err(|_| anyhow!("the state at slot {slot} took longer than {:?}", self.state_timeout))?
            .with_context(|| format!("the state at slot {slot}"))
    }

    /// `path` under the configured base, keeping the base's query, where a delivered key may sit.
    fn url(&self, path: &str) -> Url {
        let mut url = self.base.clone();
        let joined = format!("{}/{path}", url.path().trim_end_matches('/'));
        url.set_path(&joined);
        url
    }

    /// The body of a request that must answer within `deadline` and with at most `limit` bytes.
    /// Error cases:
    /// - see `send` and `body`, or the deadline passes
    async fn read(
        &self,
        request: reqwest::RequestBuilder,
        deadline: Duration,
        limit: usize,
    ) -> anyhow::Result<Vec<u8>> {
        timeout(deadline, async { self.body(self.send(request).await?, limit).await })
            .await
            .map_err(|_| anyhow!("the beacon API took longer than {deadline:?}"))?
    }

    /// Sends a request, refusing an answer other than 200.
    /// Error cases:
    /// - the transport fails or the status is not 200
    async fn send(&self, request: reqwest::RequestBuilder) -> anyhow::Result<Response> {
        let response = request
            .send()
            .await
            .map_err(|e| anyhow!("the beacon API failed: {}", redact(&e.to_string(), &self.redactions)))?;
        ensure!(response.status() == reqwest::StatusCode::OK, "the beacon API answered {}", response.status());
        Ok(response)
    }

    /// Reads at most `limit` bytes of a body.
    /// Error cases:
    /// - the transport fails mid-body, or the body is longer than `limit`
    async fn body(&self, mut response: Response, limit: usize) -> anyhow::Result<Vec<u8>> {
        // The length the node declares, never past `limit`, saves regrowing a state's buffer.
        let declared = response.content_length().map_or(0, |length| usize::try_from(length).unwrap_or(limit));
        let mut bytes = Vec::with_capacity(declared.min(limit));
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| anyhow!("reading the beacon API: {}", redact(&e.to_string(), &self.redactions)))?
        {
            ensure!(bytes.len() + chunk.len() <= limit, "the beacon API answered more than {limit} bytes");
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::get;
    use tokio::net::TcpListener;

    use super::*;

    /// The section for a beacon node at `beacon_api`.
    fn cfg(beacon_api: &str) -> SeedRelaySection {
        toml::from_str(&format!(
            "chain_id = 1\nrpc_url = 'http://127.0.0.1:4'\n\
             relayer = '0x2222222222222222222222222222222222222222'\n\
             beacon_api = '{beacon_api}'\n\
             relay = '0x4444444444444444444444444444444444444444'\n\
             receiver = '0x5555555555555555555555555555555555555555'\n\
             poll_interval = '60s'\nrpc_timeout = '10s'\nstate_timeout = '300s'\nresend_after = '1h'\n\
             l2_max_fee_per_gas = '0.1'\nmin_balance = '0.05'\nproviders = []"
        ))
        .unwrap()
    }

    /// A beacon node stand-in answering every route with `status`, `body` and, when given, the
    /// consensus version header.
    async fn serving(status: u16, version: Option<&'static str>, body: &'static [u8]) -> BeaconApi {
        let app = Router::new().fallback(move || async move {
            let mut response = (StatusCode::from_u16(status).unwrap(), body).into_response();
            if let Some(version) = version {
                response.headers_mut().insert("eth-consensus-version", version.parse().unwrap());
            }
            response
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        BeaconApi::new(&cfg(&url)).unwrap()
    }

    /// A key may sit in the base URL's path or its query; every route keeps both.
    #[test]
    fn routes_keep_the_base_path_and_query() {
        let mut cfg = cfg("https://beacon.example/node/?api_key={beacon_key}");
        cfg.beacon_api.deliver_test_key("K");
        let api = BeaconApi::new(&cfg).unwrap();
        assert_eq!(
            api.url("eth/v1/beacon/headers/finalized").as_str(),
            "https://beacon.example/node/eth/v1/beacon/headers/finalized?api_key=K"
        );
        assert_eq!(
            api.url("eth/v2/debug/beacon/states/7").as_str(),
            "https://beacon.example/node/eth/v2/debug/beacon/states/7?api_key=K"
        );
    }

    #[tokio::test]
    async fn a_state_not_named_fulu_or_gloas_is_refused_with_the_message_the_runbook_routes_on() {
        for version in [Some("deneb"), Some("heze"), None] {
            let error = serving(200, version, b"state").await.state(7).await.unwrap_err();
            let message = format!("{error:#}");
            assert!(message.contains("this node reads Fulu and Gloas states only"), "{version:?}: {message}");
        }
        for version in ["fulu", "gloas"] {
            assert_eq!(serving(200, Some(version), b"state").await.state(7).await.unwrap(), b"state");
        }
    }

    #[tokio::test]
    async fn a_block_header_is_read_at_its_root_under_the_base_path() {
        let header = BeaconBlockHeader {
            slot: 7,
            proposer_index: 1,
            parent_root: B256::repeat_byte(1),
            state_root: B256::repeat_byte(2),
            body_root: B256::repeat_byte(3),
        };
        let root = header.root();
        let message = format!(
            r#"{{"slot":"7","proposer_index":"1","parent_root":"{}","state_root":"{}","body_root":"{}"}}"#,
            header.parent_root, header.state_root, header.body_root
        );
        let body = format!(r#"{{"data":{{"root":"{root}","header":{{"message":{message}}}}}}}"#);
        let app = Router::new().route(&format!("/node/eth/v1/beacon/headers/{root}"), get(move || async move { body }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/node/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = BeaconApi::new(&cfg(&url)).unwrap();
        assert_eq!(api.block_header(root).await.unwrap(), header);
        let other = api.block_header(B256::repeat_byte(9)).await.unwrap_err();
        assert!(format!("{other:#}").contains("the beacon API answered 404"), "{other:#}");
    }

    #[tokio::test]
    async fn a_states_fork_is_read_at_its_slot_under_the_base_path() {
        let body = r#"{"data":{"previous_version":"0x90000075","current_version":"0x90000076","epoch":"353024"}}"#;
        let app = Router::new().route("/node/eth/v1/beacon/states/7/fork", get(move || async move { body }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/node/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = BeaconApi::new(&cfg(&url)).unwrap();
        assert_eq!(api.state_fork(7).await.unwrap(), [0x90, 0, 0, 0x76]);
        let other = api.state_fork(8).await.unwrap_err();
        assert!(format!("{other:#}").contains("the beacon API answered 404"), "{other:#}");
    }

    #[tokio::test]
    async fn the_fork_schedule_is_read_with_its_epochs_as_numbers_and_a_bad_epoch_is_refused() {
        let body = r#"{"data":[{"previous_version":"0x00000000","current_version":"0x06000000","epoch":"411392"},{"previous_version":"0x06000000","current_version":"0x07000000","epoch":"18446744073709551615"}]}"#;
        let app = Router::new().route("/node/eth/v1/config/fork_schedule", get(move || async move { body }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/node/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let schedule = BeaconApi::new(&cfg(&url)).unwrap().fork_schedule().await.unwrap();
        assert_eq!(
            schedule,
            [
                ScheduledFork { version: [6, 0, 0, 0], epoch: 411_392 },
                ScheduledFork { version: [7, 0, 0, 0], epoch: u64::MAX },
            ]
        );
        let bad = r#"{"data":[{"previous_version":"0x00000000","current_version":"0x06000000","epoch":"soon"}]}"#;
        let app = Router::new().route("/eth/v1/config/fork_schedule", get(move || async move { bad }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let error = BeaconApi::new(&cfg(&url)).unwrap().fork_schedule().await.unwrap_err();
        assert!(format!("{error:#}").contains("a fork's epoch"), "{error:#}");
    }

    #[tokio::test]
    async fn an_answer_other_than_200_is_refused() {
        let api = serving(503, Some("fulu"), b"{}").await;
        for error in [api.state(7).await.unwrap_err(), api.finalized_header().await.unwrap_err()] {
            assert!(format!("{error:#}").contains("the beacon API answered 503"), "{error:#}");
        }
    }

    #[tokio::test]
    async fn a_body_one_byte_over_its_cap_is_refused_and_one_at_it_is_read() {
        let api = serving(200, None, b"123456789").await;
        let get = || api.http.get(api.url("body"));
        let at = api.body(api.send(get()).await.unwrap(), 9).await.unwrap();
        assert_eq!(at, b"123456789");
        let error = api.body(api.send(get()).await.unwrap(), 8).await.unwrap_err();
        assert!(format!("{error:#}").contains("the beacon API answered more than 8 bytes"), "{error:#}");
    }
}
