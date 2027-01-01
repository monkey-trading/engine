//! This module is a stand-in, on loopback, for the parts of Google's token endpoint, Compute Engine, Cloud Storage and
//! an instance's metadata server that the cloud prover uses.
//!
//! An instance that the stand-in creates runs its startup script with `bash`, as Container-Optimized OS would, with
//! the script's metadata, storage and Docker pointing at the stand-in and the command the test names. A test can make
//! the stand-in reject a machine type, as Compute Engine rejects one when a zone has no capacity left. It can also make
//! insertions, deletions, reads of an instance and reads of an object fail, slow insertions and the reads of a proof's
//! parts, keep an idle instance's prover from starting, stop an instance, list every instance whatever a list's filter
//! says, and issue tokens of a short lifetime. Like Compute Engine with the G2 and C3 machine types, it rejects a boot
//! disk of no type.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use tokio::net::TcpListener;

/// The stand-in's address, and its state.
#[derive(Clone)]
pub(crate) struct StandIn {
    pub url: String,
    /// A service account key's JSON, whose assertions the stand-in's token endpoint accepts.
    pub key_json: Arc<Vec<u8>>,
    state: Arc<Mutex<Stand>>,
}

/// What an instance runs when the stand-in creates it.
#[derive(Clone)]
pub(crate) enum Runner {
    /// Its startup script, with `docker` as its Docker command and its work directory under `work`.
    Script { docker: PathBuf, work: PathBuf },
    /// Nothing. The instance runs until it is deleted.
    Idle,
}

/// The stand-in's state.
struct Stand {
    /// The public key, in PKCS #1 DER, that every assertion must be signed with.
    public_key: Vec<u8>,
    runner: Runner,
    /// Each object, by its bucket and name.
    objects: BTreeMap<(String, String), Vec<u8>>,
    /// Each instance, by its zone and name.
    instances: BTreeMap<(String, String), Instance>,
    /// The machine types to reject, each with how many insertions are left to reject.
    rejections: BTreeMap<String, usize>,
    /// The machine types whose idle instances never start their prover.
    silent: BTreeSet<String>,
    /// How many reads of an instance are left to fail with 503.
    failing_reads: usize,
    /// How many reads of an object are left to fail with 503.
    failing_object_reads: usize,
    /// Whether a list returns every instance, whatever its filter says.
    ignores_filter: bool,
    /// The machine types whose insertions fail with 503, each with how many are left to fail.
    failing_inserts: BTreeMap<String, usize>,
    /// How many deletions are left to fail with 503.
    failing_deletes: usize,
    /// The lifetime, in seconds, of each token the endpoint issues.
    token_secs: u64,
    /// The machine types whose insertions answer only after a wait, each with the wait.
    slow_inserts: BTreeMap<String, std::time::Duration>,
    /// How long a read of an object under a proof's `parts/` waits before it answers.
    slow_part_reads: std::time::Duration,
    /// Every insertion asked for, as its zone and machine type.
    insertions: Vec<(String, String)>,
    /// How many instances the stand-in has created, which numbers each one's directory, so an instance of a name used
    /// before starts in a directory of its own.
    created: usize,
    tokens: usize,
}

/// An instance the stand-in created.
struct Instance {
    /// Its labels, as the insertion gave them.
    labels: Value,
    metadata: BTreeMap<String, String>,
    /// The task running its startup script, which its deletion stops.
    task: Option<tokio::task::AbortHandle>,
    /// Whether the instance powered itself off.
    stopped: bool,
}

/// Returns a new service account key's RSA public key and the key's JSON, as Google issues it, with `token_uri` as its
/// token endpoint.
pub(crate) fn service_key(token_uri: &str) -> (Vec<u8>, Vec<u8>) {
    use aws_lc_rs::encoding::AsDer;
    use aws_lc_rs::signature::KeyPair as _;
    let key = aws_lc_rs::rsa::KeyPair::generate(aws_lc_rs::rsa::KeySize::Rsa2048).expect("an RSA key");
    let der: aws_lc_rs::encoding::Pkcs8V1Der<'_> = key.as_der().expect("the key's PKCS #8 DER");
    let body = base64::engine::general_purpose::STANDARD.encode(der.as_ref());
    let lines: Vec<&str> = body.as_bytes().chunks(64).map(|line| std::str::from_utf8(line).expect("base64")).collect();
    let pem = format!("-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n", lines.join("\n"));
    let key_json = json!({
        "type": "service_account",
        "client_email": "prover@p.iam.gserviceaccount.com",
        "private_key": pem,
        "token_uri": token_uri,
    });
    (key.public_key().as_ref().to_vec(), serde_json::to_vec(&key_json).expect("the key's JSON"))
}

impl StandIn {
    /// Starts a stand-in whose instances run `runner`, with a service account key of its own, `key_json`.
    pub(crate) async fn start(runner: Runner) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a loopback port");
        let url = format!("http://{}", listener.local_addr().expect("the port's address"));
        let (public_key, key_json) = service_key(&format!("{url}/token"));
        let key_json = Arc::new(key_json);
        let stand = Stand {
            public_key,
            runner,
            objects: BTreeMap::new(),
            instances: BTreeMap::new(),
            rejections: BTreeMap::new(),
            silent: BTreeSet::new(),
            failing_reads: 0,
            failing_object_reads: 0,
            ignores_filter: false,
            failing_inserts: BTreeMap::new(),
            failing_deletes: 0,
            token_secs: 3_600,
            slow_inserts: BTreeMap::new(),
            slow_part_reads: std::time::Duration::ZERO,
            insertions: Vec::new(),
            created: 0,
            tokens: 0,
        };
        let this = Self { url, key_json, state: Arc::new(Mutex::new(stand)) };
        let app = Router::new().fallback(answer).layer(DefaultBodyLimit::disable()).with_state(this.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        this
    }

    /// Rejects the next `times` insertions of `machine_type`, in any zone.
    pub(crate) fn reject(&self, machine_type: &str, times: usize) {
        self.lock().rejections.insert(machine_type.to_owned(), times);
    }

    /// Keeps the idle instances of `machine_type` from starting their prover.
    pub(crate) fn silence(&self, machine_type: &str) {
        self.lock().silent.insert(machine_type.to_owned());
    }

    /// Fails the next `times` reads of an instance with 503.
    pub(crate) fn fail_instance_reads(&self, times: usize) {
        self.lock().failing_reads = times;
    }

    /// Fails the next `times` reads of an object with 503.
    pub(crate) fn fail_object_reads(&self, times: usize) {
        self.lock().failing_object_reads = times;
    }

    /// Makes every list return every instance, whatever its filter says.
    pub(crate) fn ignore_filter(&self) {
        self.lock().ignores_filter = true;
    }

    /// Fails the next `times` insertions of `machine_type` with 503, creating nothing.
    pub(crate) fn fail_inserts(&self, machine_type: &str, times: usize) {
        self.lock().failing_inserts.insert(machine_type.to_owned(), times);
    }

    /// Fails the next `times` deletions of an instance that exists with 503, deleting nothing.
    pub(crate) fn fail_deletes(&self, times: usize) {
        self.lock().failing_deletes = times;
    }

    /// Makes every insertion of `machine_type` wait `wait` before it answers. An insertion whose caller gives up first
    /// creates nothing, as the wait ends with the caller's connection.
    pub(crate) fn delay_inserts(&self, machine_type: &str, wait: std::time::Duration) {
        self.lock().slow_inserts.insert(machine_type.to_owned(), wait);
    }

    /// Makes every read of an object under a proof's `parts/` wait `wait` before it answers.
    pub(crate) fn delay_part_reads(&self, wait: std::time::Duration) {
        self.lock().slow_part_reads = wait;
    }

    /// Issues each token from now on for `secs` seconds.
    pub(crate) fn token_lifetime(&self, secs: u64) {
        self.lock().token_secs = secs;
    }

    /// Marks the instance `name` in `zone` terminated, as when the cloud stops it for its host's maintenance.
    pub(crate) fn stop(&self, zone: &str, name: &str) {
        if let Some(instance) = self.lock().instances.get_mut(&(zone.to_owned(), name.to_owned())) {
            instance.stopped = true;
        }
    }

    /// Writes `bytes` to the object `name` in `bucket`.
    pub(crate) fn put_object(&self, bucket: &str, name: &str, bytes: &[u8]) {
        self.lock().objects.insert((bucket.to_owned(), name.to_owned()), bytes.to_vec());
    }

    /// Returns the names of the instances running.
    pub(crate) fn instances(&self) -> Vec<String> {
        self.lock().instances.keys().map(|(_, name)| name.clone()).collect()
    }

    /// Returns every insertion asked for, as its zone and machine type.
    pub(crate) fn insertions(&self) -> Vec<(String, String)> {
        self.lock().insertions.clone()
    }

    /// Returns how many access tokens the token endpoint issued.
    pub(crate) fn tokens(&self) -> usize {
        self.lock().tokens
    }

    /// Creates the instance `name` in `zone` with the side's label `prefix` and the run's label `run`, running
    /// nothing, as a run that stopped would have left it.
    pub(crate) fn leave_instance(&self, zone: &str, name: &str, prefix: &str, run: &str) {
        let labels = json!({ "engine-prover": prefix, "engine-prover-run": run });
        let instance = Instance { labels, metadata: BTreeMap::new(), task: None, stopped: false };
        self.lock().instances.insert((zone.to_owned(), name.to_owned()), instance);
    }

    /// Returns the object `name` in `bucket`.
    pub(crate) fn object(&self, bucket: &str, name: &str) -> Option<Vec<u8>> {
        self.lock().objects.get(&(bucket.to_owned(), name.to_owned())).cloned()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Stand> {
        self.state.lock().expect("the stand-in's lock")
    }
}

/// Answers every request by its method and path.
async fn answer(State(stand_in): State<StandIn>, method: Method, uri: Uri, body: Bytes) -> Response {
    let path = uri.path().to_owned();
    let query = uri.query().unwrap_or_default().to_owned();
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (method, parts.as_slice()) {
        (Method::POST, ["token"]) => token(&stand_in, &body),
        (Method::POST, ["compute", "v1", "projects", _, "zones", zone, "instances"]) => {
            let machine_type = serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|body| Some(body["machineType"].as_str()?.rsplit('/').next()?.to_owned()));
            let wait = machine_type.and_then(|machine_type| stand_in.lock().slow_inserts.get(&machine_type).copied());
            if let Some(wait) = wait {
                tokio::time::sleep(wait).await;
            }
            insert(&stand_in, zone, &body)
        }
        (Method::GET, ["compute", "v1", "projects", _, "aggregated", "instances"]) => list(&stand_in, &query),
        (Method::GET, ["compute", "v1", "projects", _, "zones", zone, "instances", name]) => {
            let mut stand = stand_in.lock();
            if stand.failing_reads > 0 {
                stand.failing_reads -= 1;
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            match stand.instances.get(&(zone.to_string(), name.to_string())) {
                Some(instance) => {
                    let status = if instance.stopped { "TERMINATED" } else { "RUNNING" };
                    json_answer(json!({ "name": name, "status": status }))
                }
                None => StatusCode::NOT_FOUND.into_response(),
            }
        }
        (Method::DELETE, ["compute", "v1", "projects", _, "zones", zone, "instances", name]) => {
            let mut stand = stand_in.lock();
            let key = (zone.to_string(), name.to_string());
            if stand.failing_deletes > 0 && stand.instances.contains_key(&key) {
                stand.failing_deletes -= 1;
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            match stand.instances.remove(&key) {
                Some(instance) => {
                    if let Some(task) = instance.task {
                        task.abort();
                    }
                    json_answer(json!({ "name": format!("delete-{name}"), "status": "DONE" }))
                }
                None => StatusCode::NOT_FOUND.into_response(),
            }
        }
        (Method::POST, ["upload", "storage", "v1", "b", bucket, "o"]) => {
            let name = query.split('&').find_map(|pair| pair.strip_prefix("name=")).map(decode).unwrap_or_default();
            stand_in.lock().objects.insert((bucket.to_string(), name.clone()), body.to_vec());
            json_answer(json!({ "name": name }))
        }
        (Method::GET, ["storage", "v1", "b", bucket, "o", name]) => {
            let wait = {
                let mut stand = stand_in.lock();
                if stand.failing_object_reads > 0 {
                    stand.failing_object_reads -= 1;
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                stand.slow_part_reads
            };
            let name = decode(name);
            if name.contains("/parts/") && !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
            match stand_in.object(bucket, &name) {
                Some(bytes) => Response::new(Body::from(bytes)),
                None => StatusCode::NOT_FOUND.into_response(),
            }
        }
        (Method::GET, ["metadata", zone, name, "computeMetadata", "v1", "instance", rest @ ..]) => {
            metadata(&stand_in, zone, name, rest)
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Issues an access token for an assertion signed with the stand-in's key.
fn token(stand_in: &StandIn, body: &[u8]) -> Response {
    let body = String::from_utf8_lossy(body);
    let Some(assertion) = body.split('&').find_map(|pair| pair.strip_prefix("assertion=")) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some((signed, signature)) = assertion.rsplit_once('.') else { return StatusCode::BAD_REQUEST.into_response() };
    let signature = URL_SAFE_NO_PAD.decode(signature).unwrap_or_default();
    let mut stand = stand_in.lock();
    let key = aws_lc_rs::signature::UnparsedPublicKey::new(
        &aws_lc_rs::signature::RSA_PKCS1_2048_8192_SHA256,
        stand.public_key.clone(),
    );
    if key.verify(signed.as_bytes(), &signature).is_err() {
        return (StatusCode::UNAUTHORIZED, "the assertion's signature does not verify").into_response();
    }
    stand.tokens += 1;
    json_answer(json!({ "access_token": format!("token-{}", stand.tokens), "expires_in": stand.token_secs }))
}

/// Creates an instance, unless its machine type is to be rejected, its insertion is to fail or its boot disk has no
/// type, and starts its runner. An idle instance writes its start marker at once, as a prover that started would,
/// unless its machine type is silent.
fn insert(stand_in: &StandIn, zone: &str, body: &[u8]) -> Response {
    let Ok(body) = serde_json::from_slice::<Value>(body) else { return StatusCode::BAD_REQUEST.into_response() };
    let name = body["name"].as_str().unwrap_or_default().to_owned();
    let machine_type =
        body["machineType"].as_str().unwrap_or_default().rsplit('/').next().unwrap_or_default().to_owned();
    let labels = body["labels"].clone();
    let metadata: BTreeMap<String, String> = body["metadata"]["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| Some((item["key"].as_str()?.to_owned(), item["value"].as_str()?.to_owned())))
        .collect();
    if body["disks"][0]["initializeParams"]["diskType"].as_str().is_none() {
        let error =
            json!({ "error": { "errors": [{ "reason": "invalid", "message": "pd-standard is not supported" }] } });
        return (StatusCode::BAD_REQUEST, json_answer(error)).into_response();
    }
    let mut stand = stand_in.lock();
    stand.insertions.push((zone.to_owned(), machine_type.clone()));
    if let Some(left) = stand.failing_inserts.get_mut(&machine_type)
        && *left > 0
    {
        *left -= 1;
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if let Some(left) = stand.rejections.get_mut(&machine_type)
        && *left > 0
    {
        *left -= 1;
        let error = json!({ "errors": [{
            "code": "ZONE_RESOURCE_POOL_EXHAUSTED",
            "message": format!("The zone '{zone}' does not have enough resources available for {machine_type}."),
        }]});
        return json_answer(json!({ "name": format!("insert-{name}"), "status": "DONE", "error": error }));
    }
    let key = (zone.to_owned(), name.clone());
    if stand.instances.contains_key(&key) {
        return StatusCode::CONFLICT.into_response();
    }
    stand.created += 1;
    let task = match &stand.runner {
        Runner::Idle => {
            if !stand.silent.contains(&machine_type) {
                let bucket = metadata.get("engine-prover-bucket").cloned().unwrap_or_default();
                let prefix = metadata.get("engine-prover-prefix").cloned().unwrap_or_default();
                stand.objects.insert((bucket, format!("{prefix}/{name}/started")), name.clone().into_bytes());
            }
            None
        }
        Runner::Script { docker, work } => {
            let script = metadata.get("startup-script").cloned().unwrap_or_default();
            let dir = work.join(format!("{name}-{}", stand.created));
            let run = run_script(script, stand_in.url.clone(), (zone.to_owned(), name.clone()), docker.clone(), dir);
            Some(tokio::spawn(run).abort_handle())
        }
    };
    stand.instances.insert(key, Instance { labels, metadata, task, stopped: false });
    json_answer(json!({ "name": format!("insert-{name}"), "status": "DONE" }))
}

/// Lists the instances in every zone whose `engine-prover` label matches the query's filter, grouped by zone, as
/// Compute Engine's aggregated list does. The filter is `labels.engine-prover = "<prefix>"`. A stand-in that ignores
/// filters lists every instance.
fn list(stand_in: &StandIn, query: &str) -> Response {
    let filter = query.split('&').find_map(|pair| pair.strip_prefix("filter=")).map(decode).unwrap_or_default();
    let wanted = filter.strip_prefix("labels.engine-prover = \"").and_then(|rest| rest.strip_suffix('"'));
    let stand = stand_in.lock();
    let mut zones: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for ((zone, name), instance) in &stand.instances {
        if stand.ignores_filter || instance.labels["engine-prover"].as_str() == wanted {
            let zone_url = format!("https://compute.googleapis.com/compute/v1/projects/p/zones/{zone}");
            let listed = json!({ "name": name, "zone": zone_url, "labels": instance.labels });
            zones.entry(format!("zones/{zone}")).or_default().push(listed);
        }
    }
    let items: serde_json::Map<String, Value> =
        zones.into_iter().map(|(zone, instances)| (zone, json!({ "instances": instances }))).collect();
    json_answer(json!({ "items": items }))
}

/// Answers an instance's metadata server: an attribute, or the instance's access token.
fn metadata(stand_in: &StandIn, zone: &str, name: &str, rest: &[&str]) -> Response {
    let stand = stand_in.lock();
    let Some(instance) = stand.instances.get(&(zone.to_owned(), name.to_owned())) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match rest {
        ["name"] => Response::new(Body::from(name.to_owned())),
        ["attributes", key] => match instance.metadata.get(*key) {
            Some(value) => Response::new(Body::from(value.clone())),
            None => StatusCode::NOT_FOUND.into_response(),
        },
        ["service-accounts", "default", "token"] => {
            json_answer(json!({ "access_token": "instance-token", "expires_in": 3600, "token_type": "Bearer" }))
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Runs an instance's startup script `script` with `bash`, its metadata and storage at the stand-in at `url`, as the
/// instance `name` in `zone`, its Docker command `docker` and its work directory `work`.
async fn run_script(script: String, url: String, (zone, name): (String, String), docker: PathBuf, work: PathBuf) {
    std::fs::create_dir_all(&work).expect("the instance's directory");
    let path = work.join("startup.sh");
    std::fs::write(&path, script).expect("the startup script");
    let status = tokio::process::Command::new("bash")
        .arg(&path)
        .env("METADATA_URL", format!("{url}/metadata/{zone}/{name}/computeMetadata/v1"))
        .env("STORAGE_URL", &url)
        .env("ENGINE_PROVER_WORK", work.join("work"))
        .env("HOME_OVERRIDE", work.join("home"))
        .env("DOCKER", docker)
        .kill_on_drop(true)
        .status()
        .await;
    if !status.as_ref().is_ok_and(|status| status.success()) {
        eprintln!("the startup script of {name} ended with {status:?}");
    }
}

/// Returns `json` as a JSON answer.
fn json_answer(json: Value) -> Response {
    ([(axum::http::header::CONTENT_TYPE, "application/json")], json.to_string()).into_response()
}

/// Returns `text` with each `%XX` decoded.
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("00");
                out.push(u8::from_str_radix(hex, 16).unwrap_or(b'?'));
                i += 3;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
