//! This module calls the parts of Compute Engine's and Cloud Storage's JSON APIs that the cloud prover uses. It
//! inserts, reads, lists and deletes instances, and waits for their operations. It uploads and downloads the bucket's
//! objects. Every answer is read up to a limit before it is decoded.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::Value;

use crate::dispute::prove::cloud::auth::ServiceKey;

/// How long one call may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// The most bytes a JSON answer may hold. A list of the side's own instances is far smaller.
const MAX_JSON: usize = 4 << 20;
/// The most bytes an object the side downloads may hold, the parts' own limit.
pub(super) const MAX_OBJECT: usize = 1 << 20;
/// How long an operation may take to end, as an instance's creation or deletion.
const OPERATION_WAIT: Duration = Duration::from_secs(300);
/// How often an operation is read while it runs.
const OPERATION_POLL: Duration = Duration::from_secs(2);
/// The most pages of a list of instances that the side reads. A page holds up to 500 instances, far more than a side
/// starts.
const MAX_PAGES: usize = 16;

/// Where the APIs are served. The stand-in in the tests serves both on loopback.
#[derive(Clone, Debug)]
pub(crate) struct Endpoints {
    pub compute: String,
    pub storage: String,
}

impl Endpoints {
    /// Returns Google's own endpoints.
    pub(crate) fn google() -> Self {
        Self {
            compute: "https://compute.googleapis.com".to_owned(),
            storage: "https://storage.googleapis.com".to_owned(),
        }
    }
}

/// A client of the APIs for one project and bucket.
pub(super) struct Api {
    pub client: reqwest::Client,
    pub endpoints: Endpoints,
    pub key: Arc<ServiceKey>,
    pub project: String,
    pub bucket: String,
}

/// An instance's state, as Compute Engine reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum InstanceState {
    /// The instance is starting.
    Starting,
    Running,
    /// The instance stopped, or is stopping, before the side deleted it.
    Stopped(String),
    /// No such instance exists.
    Gone,
}

/// The outcome of an insertion.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Inserted {
    /// The cloud created the instance.
    Created,
    /// The cloud rejected the instance, as when the zone has no capacity left. Or the side cannot tell whether the
    /// cloud created it, as when a call fails. The string says why.
    NotCreated(String),
}

/// An object that holds more bytes than its download's limit. It stays too large however often it is read, so a proof
/// whose object is too large is proved again rather than read again.
#[derive(Debug)]
pub(super) struct TooLarge(String);

impl std::fmt::Display for TooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TooLarge {}

/// An instance that a list found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Listed {
    /// The instance's name.
    pub name: String,
    /// The instance's zone, such as `us-central1-a`.
    pub zone: String,
    /// The value of its `engine-prover` label, the prefix of the side that started it.
    pub prefix: String,
    /// The value of its `engine-prover-run` label, which identifies the run of the side that started it.
    pub run: String,
}

/// An operation's state.
#[derive(Deserialize)]
struct Operation {
    name: String,
    status: String,
    #[serde(default)]
    error: Option<Value>,
}

impl Api {
    /// Returns a client for HTTPS to the APIs, on the node's TLS provider, with a time limit on each call.
    /// Error cases:
    /// - the TLS configuration cannot be built
    pub(super) fn client() -> anyhow::Result<reqwest::Client> {
        let tls = crate::feeds::venue::tls_config()?;
        reqwest::Client::builder()
            .use_preconfigured_tls((*tls).clone())
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .context("building the cloud prover's HTTP client")
    }

    /// Inserts the instance `body` in `zone`, and waits until the cloud has created it or rejected it. Every name the
    /// side gives is new, so an instance of the same name counts as a rejection. A failed call, or an operation that
    /// does not end in time, leaves the outcome unknown. The caller then deletes the instance by its name, in case the
    /// cloud created it.
    pub(super) async fn insert(&self, zone: &str, body: &Value) -> Inserted {
        let url = format!("{}/compute/v1/projects/{}/zones/{zone}/instances", self.endpoints.compute, self.project);
        let (status, answer) = match self.call(Method::POST, &url, Some(body)).await {
            Ok(answered) => answered,
            Err(e) => return Inserted::NotCreated(format!("the insertion failed: {e:#}")),
        };
        if !status.is_success() {
            return Inserted::NotCreated(format!("{status}: {}", error_of(&answer)));
        }
        let Ok(operation) = serde_json::from_value::<Operation>(answer) else {
            return Inserted::NotCreated("the insertion answered no operation".to_owned());
        };
        match self.finished(zone, operation).await {
            Ok(None) => Inserted::Created,
            Ok(Some(error)) => Inserted::NotCreated(error),
            Err(e) => Inserted::NotCreated(format!("{e:#}")),
        }
    }

    /// Waits for the zone operation `operation` to end, and returns its error, if any. A failed read of the operation
    /// is tried again until the wait ends.
    /// Error cases:
    /// - the operation does not end within `OPERATION_WAIT`
    async fn finished(&self, zone: &str, mut operation: Operation) -> anyhow::Result<Option<String>> {
        let deadline = tokio::time::Instant::now() + OPERATION_WAIT;
        let url = format!(
            "{}/compute/v1/projects/{}/zones/{zone}/operations/{}",
            self.endpoints.compute, self.project, operation.name
        );
        let mut last = String::new();
        loop {
            if operation.status == "DONE" {
                return Ok(operation.error.map(|error| error_of(&serde_json::json!({ "error": error }))));
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "operation {} did not end in {OPERATION_WAIT:?}{last}",
                operation.name
            );
            tokio::time::sleep(OPERATION_POLL).await;
            match self.call(Method::GET, &url, None).await {
                Ok((status, answer)) if status.is_success() => match serde_json::from_value(answer) {
                    Ok(read) => operation = read,
                    Err(_) => last = "; the operation's last read did not decode".to_owned(),
                },
                Ok((status, answer)) => last = format!("; its last read answered {status}: {}", error_of(&answer)),
                Err(e) => last = format!("; its last read failed: {e:#}"),
            }
        }
    }

    /// Returns the state of the instance `name` in `zone`.
    /// Error cases:
    /// - the read fails
    pub(super) async fn state(&self, zone: &str, name: &str) -> anyhow::Result<InstanceState> {
        let url = self.instance_url(zone, name);
        let (status, answer) = self.call(Method::GET, &url, None).await?;
        if status == StatusCode::NOT_FOUND {
            return Ok(InstanceState::Gone);
        }
        ensure!(status.is_success(), "reading {name} answered {status}: {}", error_of(&answer));
        let state = answer.get("status").and_then(Value::as_str).unwrap_or_default();
        Ok(match state {
            "PROVISIONING" | "STAGING" | "PENDING" => InstanceState::Starting,
            "RUNNING" => InstanceState::Running,
            other => InstanceState::Stopped(other.to_owned()),
        })
    }

    /// Deletes the instance `name` in `zone`, and waits until the deletion ends. An instance already gone counts as
    /// deleted.
    /// Error cases:
    /// - the call fails, the deletion's operation ends with an error, or it does not end within `OPERATION_WAIT`
    pub(super) async fn delete(&self, zone: &str, name: &str) -> anyhow::Result<()> {
        let (status, answer) = self.call(Method::DELETE, &self.instance_url(zone, name), None).await?;
        if status == StatusCode::NOT_FOUND {
            return Ok(());
        }
        ensure!(status.is_success(), "deleting {name} answered {status}: {}", error_of(&answer));
        let operation: Operation = serde_json::from_value(answer).context("the deletion answered no operation")?;
        if let Some(error) = self.finished(zone, operation).await? {
            bail!("deleting {name} failed: {error}");
        }
        Ok(())
    }

    /// Returns every instance in the project, in any zone, whose `engine-prover` label is `label`. The filter quotes the
    /// label's value, so that a hyphen in it is not read as part of the filter's syntax.
    /// Error cases:
    /// - a read fails, or the list runs past `MAX_PAGES` pages
    pub(super) async fn labelled(&self, label: &str) -> anyhow::Result<Vec<Listed>> {
        let base = format!(
            "{}/compute/v1/projects/{}/aggregated/instances?filter=labels.engine-prover%20%3D%20%22{label}%22",
            self.endpoints.compute, self.project
        );
        let mut listed = Vec::new();
        let mut page: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let url = match &page {
                None => base.clone(),
                Some(token) => format!("{base}&pageToken={}", encode(token)),
            };
            let (status, answer) = self.call(Method::GET, &url, None).await?;
            ensure!(status.is_success(), "listing the instances answered {status}: {}", error_of(&answer));
            let zones = answer.get("items").and_then(Value::as_object).into_iter().flatten();
            for instance in zones.filter_map(|(_, zone)| zone.get("instances")?.as_array()).flatten() {
                let text = |value: Option<&Value>| value.and_then(Value::as_str).unwrap_or_default().to_owned();
                let zone = text(instance.get("zone"));
                listed.push(Listed {
                    name: text(instance.get("name")),
                    zone: zone.rsplit('/').next().unwrap_or_default().to_owned(),
                    prefix: text(instance.get("labels").and_then(|labels| labels.get("engine-prover"))),
                    run: text(instance.get("labels").and_then(|labels| labels.get("engine-prover-run"))),
                });
            }
            page = answer.get("nextPageToken").and_then(Value::as_str).map(str::to_owned);
            if page.is_none() {
                return Ok(listed);
            }
        }
        bail!("the list of instances runs past {MAX_PAGES} pages")
    }

    /// Writes `bytes` to the bucket's object `name`.
    /// Error cases:
    /// - the call fails
    pub(super) async fn upload(&self, name: &str, bytes: Vec<u8>) -> anyhow::Result<()> {
        let url = format!(
            "{}/upload/storage/v1/b/{}/o?uploadType=media&name={}",
            self.endpoints.storage,
            self.bucket,
            encode(name)
        );
        let token = self.key.token(&self.client).await?;
        let response = self
            .client
            .post(&url)
            .bearer_auth(token)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(bytes)
            .send()
            .await
            .with_context(|| format!("uploading {name}"))?;
        let status = response.status();
        let answer = crate::standby::read_bounded(response, MAX_JSON, "an upload's answer").await?;
        ensure!(status.is_success(), "uploading {name} answered {status}: {}", String::from_utf8_lossy(&answer));
        Ok(())
    }

    /// Returns the bucket's object `name`, of at most `limit` bytes, or none when there is no such object.
    /// Error cases:
    /// - the call fails
    /// - the object holds more than `limit` bytes, as `TooLarge`
    pub(super) async fn download(&self, name: &str, limit: usize) -> anyhow::Result<Option<Vec<u8>>> {
        let url = format!("{}/storage/v1/b/{}/o/{}?alt=media", self.endpoints.storage, self.bucket, encode(name));
        let token = self.key.token(&self.client).await?;
        let mut response =
            self.client.get(&url).bearer_auth(token).send().await.with_context(|| format!("downloading {name}"))?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            let bytes = crate::standby::read_bounded(response, MAX_JSON, name).await.unwrap_or_default();
            bail!("downloading {name} answered {status}: {}", String::from_utf8_lossy(&bytes));
        }
        let too_large = || TooLarge(format!("the object {name} holds more than {limit} bytes"));
        if response.content_length().is_some_and(|declared| declared > limit as u64) {
            return Err(too_large().into());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.with_context(|| format!("downloading {name}"))? {
            if bytes.len().saturating_add(chunk.len()) > limit {
                return Err(too_large().into());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(Some(bytes))
    }

    /// Returns the URL of the instance `name` in `zone`.
    fn instance_url(&self, zone: &str, name: &str) -> String {
        format!("{}/compute/v1/projects/{}/zones/{zone}/instances/{name}", self.endpoints.compute, self.project)
    }

    /// Makes a call with an access token and an optional JSON body, and returns its status and its JSON answer. An
    /// answer that is no JSON reads as its text.
    /// Error cases:
    /// - the token cannot be had, the call fails, or the answer is larger than `MAX_JSON`
    async fn call(&self, method: Method, url: &str, body: Option<&Value>) -> anyhow::Result<(StatusCode, Value)> {
        let token = self.key.token(&self.client).await?;
        let mut request = self.client.request(method.clone(), url).bearer_auth(token);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.with_context(|| format!("{method} {url}"))?;
        let status = response.status();
        let bytes = crate::standby::read_bounded(response, MAX_JSON, "a cloud API answer").await?;
        let answer = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        Ok((status, answer))
    }
}

/// Returns the error an answer carries: the codes and messages of a Compute Engine error, or the answer as given.
fn error_of(answer: &Value) -> String {
    let Some(error) = answer.get("error") else { return answer.to_string() };
    let errors = error.get("errors").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let named: Vec<String> = errors
        .iter()
        .map(|e| {
            let code = e.get("code").or_else(|| e.get("reason")).and_then(Value::as_str).unwrap_or("error");
            format!("{code}: {}", e.get("message").and_then(Value::as_str).unwrap_or_default())
        })
        .collect();
    match named.is_empty() {
        true => error.to_string(),
        false => named.join("; "),
    }
}

/// Returns `name` with every byte but a letter, a digit, `-`, `.`, `_` and `~` percent-encoded, as an object's name
/// in a URL needs.
pub(super) fn encode(name: &str) -> String {
    name.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => char::from(byte).to_string(),
            other => format!("%{other:02X}"),
        })
        .collect()
}
