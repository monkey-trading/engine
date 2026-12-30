use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use tokio::time::Instant;

use super::stand_in::{Runner, StandIn};
use super::*;
use crate::dispute::prove::parts::tests::fixture_dir;
use crate::test_support::{capture_alerts, capture_alerts_and_resolutions};

/// The program hash of the prover image the tests name.
const PROGRAM: B256 = B256::repeat_byte(0x9a);
/// The GPU machine type, which a test makes the stand-in reject, and the CPU one.
const GPU: &str = "g2-standard-48";
const CPU: &str = "c3-standard-88";
/// The side's prefix in every test.
const PREFIX: &str = "engine-prover";

/// Writes a stand-in for Docker into `dir`, and returns its path. `image inspect` finds the image. `run` with `parts`
/// copies the verifier's fixture proof into the work directory's `parts`. Any other `run` writes a proof file, unless
/// the step's input starts with `fail`, which makes it fail. Each call's arguments are appended to `calls`.
fn docker(dir: &Path) -> PathBuf {
    let path = dir.join("docker");
    let script = format!(
        r#"#!/bin/sh
echo "$*" >> '{calls}'
[ "$1" = image ] && exit 0
work=
previous=
for argument in "$@"; do
  [ "$previous" = --volume ] && work=${{argument%%:*}}
  previous=$argument
done
case " $* " in
  *" parts "*) cp '{fixture}'/*.bin '{fixture}'/meta.json "$work/parts/" ;;
  *) if [ "$(head -c 4 "$work/input")" = fail ]; then echo "the prover ran out of memory" >&2; exit 3; fi
     echo proof > "$work/proof" ;;
esac
"#,
        calls = dir.join("calls").display(),
        fixture = fixture_dir().display(),
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// A stand-in, a backend over it, the backend's gauge of instances and the test's directory.
struct Cloudy {
    stand_in: StandIn,
    cloud: Cloud,
    instances: Gauge,
    dir: PathBuf,
}

/// Starts a stand-in whose instances run `runner`, and returns it with a backend over it whose placements try the GPU
/// machine type first and the CPU one second. The backend's key is a file in a scratch directory named `name`.
async fn cloudy(name: &str, runner: impl FnOnce(&Path) -> Runner) -> Cloudy {
    cloudy_booting(name, runner, "30s").await
}

/// As `cloudy`, with a boot timeout of `boot_timeout`.
async fn cloudy_booting(name: &str, runner: impl FnOnce(&Path) -> Runner, boot_timeout: &str) -> Cloudy {
    let dir = crate::test_support::scratch_dir(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let stand_in = StandIn::start(runner(&dir)).await;
    std::fs::write(dir.join("key.json"), stand_in.key_json.as_slice()).unwrap();
    let section = format!(
        "backend = 'cloud'\nproject = 'p'\nbucket = 'proofs'\ncredentials = {{ file = '{key}' }}\n\
         instance_service_account = 'instance@p.iam.gserviceaccount.com'\nwork_dir = '{work}'\n\
         boot_timeout = '{boot_timeout}'\nname_prefix = '{PREFIX}'\n\
         [[images]]\nprogram = '{PROGRAM}'\nimage = 'r/prover@sha256:aa'\n\
         [[placements]]\nzone = 'zone-a'\nmachine_type = '{GPU}'\ngpu = true\nhourly_usd = 4.0\n\
         [[placements]]\nzone = 'zone-a'\nmachine_type = '{CPU}'\nhourly_usd = 3.6\n",
        key = dir.join("key.json").display(),
        work = dir.join("work").display(),
    );
    let crate::config::ProverSection::Cloud(section) = toml::from_str(&section).unwrap() else { panic!("cloud") };
    let endpoints = Endpoints { compute: stand_in.url.clone(), storage: stand_in.url.clone() };
    let instances = Gauge::default();
    let cloud = Cloud::new(&section, endpoints, None, instances.clone()).unwrap();
    Cloudy { stand_in, cloud, instances, dir }
}

/// A stand-in whose instances run the startup script with the stand-in for Docker.
fn scripted(dir: &Path) -> Runner {
    Runner::Script { docker: docker(dir), work: dir.join("instances") }
}

/// Returns the step whose proof the fixture holds, with an input that starts with `input`.
fn fixture_step(input: &[u8]) -> Arc<Step> {
    let statement = Proof::read(&fixture_dir()).unwrap().statement;
    Arc::new(Step { input: input.to_vec(), statement })
}

/// Returns a limit `secs` seconds from now, which nothing moves.
fn limit(secs: u64) -> Limit {
    tokio::sync::watch::channel(Instant::now() + Duration::from_secs(secs)).1
}

/// Returns the object `name` under the fixture proof's prefix.
fn object_name(name: &str) -> String {
    format!("{PREFIX}/{}/{name}", hex::encode(keccak256(fixture_step(b"").statement.as_slice())))
}

/// Waits until `done` holds of the stand-in, or fails after ten seconds. A deletion that a drop spawned may still be on
/// its way.
async fn until(stand_in: &StandIn, what: &str, done: impl Fn(&StandIn) -> bool) {
    for _ in 0..100 {
        if done(stand_in) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{what}: instances {:?}", stand_in.instances());
}

/// Waits until the stand-in holds no instance.
async fn until_none_running(stand_in: &StandIn) {
    until(stand_in, "instances still running", |stand_in| stand_in.instances().is_empty()).await;
}

/// A rejected GPU machine type gives way to the CPU one under Warning `prover_fallback`. The instance runs its startup
/// script, which proves the input with the image's guest of the program asked for. It uploads the parts and its status
/// under its own prefix, and writes its name to the proof's `done` object. A `done` object that names an instance
/// whose parts are gone counts for nothing. The backend reads the parts back with the step's statement and deletes the
/// instance. A second proof of the step reads the parts back from the work directory, and a third, with the work
/// directory gone, from the bucket, with no instance.
#[tokio::test(flavor = "multi_thread")]
async fn a_rejected_gpu_type_falls_back_to_the_cpu_one_and_the_proof_deletes_its_instance() {
    let (guard, mut alerts) = capture_alerts();
    let Cloudy { stand_in, cloud, instances, dir } = cloudy("cloud-prover-proves", scripted).await;
    stand_in.reject(GPU, 1);
    stand_in.put_object("proofs", &object_name("done"), b"engine-prover-whose-parts-are-gone");
    let step = fixture_step(b"the step's input");
    let proof = cloud.prove(Arc::clone(&step), PROGRAM, limit(60)).await.unwrap();
    assert_eq!((proof.statement.clone(), proof.transcript.len(), proof.queries.len()), (step.statement.clone(), 7, 62));
    let tried = [("zone-a".to_owned(), GPU.to_owned()), ("zone-a".to_owned(), CPU.to_owned())];
    assert_eq!(stand_in.insertions(), tried, "the GPU type first, then the CPU type");
    until_none_running(&stand_in).await;
    assert_eq!(instances.get(), 0);
    let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
    assert!(calls.contains(&format!("--program {PROGRAM}")), "the guest is held to the program: {calls}");
    let done = String::from_utf8(stand_in.object("proofs", &object_name("done")).unwrap()).unwrap();
    assert!(done.starts_with(&format!("{PREFIX}-")), "done holds the instance's name: {done}");
    assert_eq!(stand_in.object("proofs", &object_name(&format!("{done}/status"))), Some(b"0".to_vec()));
    let raised = std::iter::from_fn(|| alerts.try_recv().ok()).any(|alert| alert["alert"] == "prover_fallback");
    assert!(raised, "the fallback pages Warning");
    drop(guard);
    cloud.prove(Arc::clone(&step), PROGRAM, limit(60)).await.unwrap();
    std::fs::remove_dir_all(dir.join("work")).unwrap();
    cloud.prove(step, PROGRAM, limit(60)).await.unwrap();
    assert_eq!(stand_in.insertions().len(), 2, "read back with no instance");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A proof that fails is an error that quotes its log, and its instance is deleted all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_proof_says_why_and_deletes_its_instance() {
    let Cloudy { stand_in, cloud, instances, dir } = cloudy("cloud-prover-fails", scripted).await;
    // The stand-in's instances have no GPU driver to install, so the proof runs on the CPU type.
    stand_in.reject(GPU, 1);
    let failed = cloud.prove(fixture_step(b"fail"), PROGRAM, limit(60)).await.unwrap_err();
    assert!(format!("{failed:#}").contains("ran out of memory"), "{failed:#}");
    until_none_running(&stand_in).await;
    assert_eq!(instances.get(), 0);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A proof that fails on the GPU type tries the CPU type first next time. The stand-in's instances have no GPU
/// driver, so the GPU type's proof fails installing it.
#[tokio::test(flavor = "multi_thread")]
async fn a_proof_that_failed_on_a_placement_tries_the_others_first() {
    let Cloudy { stand_in, cloud, dir, .. } = cloudy("cloud-prover-placement-failed", scripted).await;
    let step = fixture_step(b"the step's input");
    let failed = cloud.prove(Arc::clone(&step), PROGRAM, limit(60)).await.unwrap_err();
    assert!(format!("{failed:#}").contains("cos-extensions"), "{failed:#}");
    cloud.prove(step, PROGRAM, limit(60)).await.unwrap();
    let tried = [("zone-a".to_owned(), GPU.to_owned()), ("zone-a".to_owned(), CPU.to_owned())];
    assert_eq!(stand_in.insertions(), tried, "the CPU type first after the GPU type failed");
    until_none_running(&stand_in).await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An insertion that answers 503 may or may not have created the instance. The backend deletes the instance by its
/// name and tries the next placement.
#[tokio::test(flavor = "multi_thread")]
async fn an_insertion_that_fails_gives_way_to_the_next_placement() {
    let Cloudy { stand_in, cloud, instances, dir } = cloudy("cloud-prover-insert-fails", scripted).await;
    stand_in.fail_inserts(GPU, 1);
    cloud.prove(fixture_step(b"the step's input"), PROGRAM, limit(60)).await.unwrap();
    let tried = [("zone-a".to_owned(), GPU.to_owned()), ("zone-a".to_owned(), CPU.to_owned())];
    assert_eq!(stand_in.insertions(), tried);
    until_none_running(&stand_in).await;
    until(&stand_in, "the gauge counts no instance", |_| instances.get() == 0).await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// When the cloud rejects every placement, the proof fails under Critical `prover_unplaced`, and no instance runs.
#[tokio::test(flavor = "multi_thread")]
async fn every_placement_rejected_pages_and_starts_nothing() {
    let (_guard, mut alerts) = capture_alerts();
    let Cloudy { stand_in, cloud, instances, dir } = cloudy("cloud-prover-unplaced", |_| Runner::Idle).await;
    stand_in.reject(GPU, 1);
    stand_in.reject(CPU, 1);
    let failed = cloud.prove(fixture_step(b"input"), PROGRAM, limit(60)).await.unwrap_err();
    assert!(failed.to_string().contains("no cloud prover instance starts"), "{failed:#}");
    let raised = std::iter::from_fn(|| alerts.try_recv().ok()).any(|alert| alert["alert"] == "prover_unplaced");
    assert!(raised, "no placement pages Critical");
    assert!(stand_in.instances().is_empty());
    until(&stand_in, "the gauge counts no instance", |_| instances.get() == 0).await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An instance that stops before it reports, as when the cloud stops it for its host's maintenance, fails the proof at
/// once, with no wait for the limit.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_that_stops_before_it_reports_fails_the_proof() {
    let Cloudy { stand_in, cloud, dir, .. } = cloudy("cloud-prover-stops", |_| Runner::Idle).await;
    let proving = tokio::spawn(cloud.prove(fixture_step(b"input"), PROGRAM, limit(600)));
    until(&stand_in, "the proof's instance runs", |stand_in| stand_in.instances().len() == 1).await;
    let name = stand_in.instances().remove(0);
    stand_in.stop("zone-a", &name);
    let failed = tokio::time::timeout(Duration::from_secs(60), proving).await.unwrap().unwrap().unwrap_err();
    assert!(failed.to_string().contains("reads TERMINATED before it reported"), "{failed:#}");
    until_none_running(&stand_in).await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A proof that runs past its limit deletes its instance, and so does a proof whose task is dropped, as when the node
/// stops. The sweep deletes every instance with the side's prefix that no proof of this run owns, in any zone, and
/// leaves another side's instance and an instance a live proof owns alone.
#[tokio::test(flavor = "multi_thread")]
async fn no_instance_outlives_its_proof_across_a_limit_a_drop_or_a_restart() {
    let Cloudy { stand_in, cloud, instances, dir } = cloudy("cloud-prover-outlives", |_| Runner::Idle).await;
    let late = cloud.prove(fixture_step(b"input"), PROGRAM, limit(2)).await.unwrap_err();
    assert!(late.to_string().contains("past its limit"), "{late:#}");
    until_none_running(&stand_in).await;
    let proving = tokio::spawn(cloud.prove(fixture_step(b"input"), PROGRAM, limit(600)));
    until(&stand_in, "the proof's instance runs", |stand_in| stand_in.instances().len() == 1).await;
    let live = stand_in.instances();
    stand_in.leave_instance("zone-b", "engine-prover-left-by-an-earlier-run", PREFIX, "00000000");
    stand_in.leave_instance("zone-a", "watcher-0123456789abcdef", "watcher", "00000000");
    let api = cloud.inner.api.as_ref().unwrap();
    assert_eq!(cloud.sweep_once(api).await.unwrap(), 1, "the earlier run's instance");
    let mut kept = [live[0].clone(), "watcher-0123456789abcdef".to_owned()];
    kept.sort();
    assert_eq!(stand_in.instances(), kept, "the live proof's instance and the other side's are left alone");
    proving.abort();
    until(&stand_in, "only the other side's instance is left", |stand_in| stand_in.instances().len() == 1).await;
    until(&stand_in, "the gauge counts no instance", |_| instances.get() == 0).await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A deletion that fails pages Warning `prover_cleanup_failed`, and the instance is still counted. The next sweep
/// deletes it, since no proof owns it.
#[tokio::test]
async fn a_failed_deletion_pages_and_the_sweep_deletes_the_instance() {
    let (_guard, mut alerts) = capture_alerts();
    let Cloudy { stand_in, cloud, instances, dir } = cloudy("cloud-prover-delete-fails", scripted).await;
    stand_in.reject(GPU, 1);
    stand_in.fail_deletes(1);
    cloud.prove(fixture_step(b"the step's input"), PROGRAM, limit(60)).await.unwrap();
    let mut paged = false;
    for _ in 0..100 {
        paged |= std::iter::from_fn(|| alerts.try_recv().ok()).any(|alert| alert["alert"] == "prover_cleanup_failed");
        if paged {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(paged, "the failed deletion pages Warning");
    assert_eq!((stand_in.instances().len(), instances.get()), (1, 1), "the instance is left and counted");
    let api = cloud.inner.api.as_ref().unwrap();
    assert_eq!(cloud.sweep_once(api).await.unwrap(), 1);
    assert_eq!((stand_in.instances().len(), instances.get()), (0, 0));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A backend whose key is a delivered secret that no bundle delivered proves nothing, and says which secret is
/// missing. A secret that is not base64 pages Warning `prover_key_unusable`, and is named without being quoted. The
/// image of another program is not the backend's.
#[tokio::test]
async fn a_missing_key_or_program_proves_nothing_and_says_why() {
    let (_guard, mut alerts) = capture_alerts();
    let Cloudy { stand_in, dir, .. } = cloudy("cloud-prover-missing", |_| Runner::Idle).await;
    let section = format!(
        "backend = 'cloud'\nproject = 'p'\nbucket = 'proofs'\ncredentials = {{ secret = 'gcp_prover' }}\n\
         instance_service_account = 'i@p.iam.gserviceaccount.com'\nwork_dir = '{}'\nname_prefix = '{PREFIX}'\n\
         [[images]]\nprogram = '{PROGRAM}'\nimage = 'r/prover@sha256:aa'\n\
         [[placements]]\nzone = 'zone-a'\nmachine_type = '{CPU}'\nhourly_usd = 3.6\n",
        dir.join("work").display()
    );
    let crate::config::ProverSection::Cloud(section) = toml::from_str(&section).unwrap() else { panic!("cloud") };
    let endpoints = Endpoints { compute: stand_in.url.clone(), storage: stand_in.url.clone() };
    let mut unusable =
        || std::iter::from_fn(|| alerts.try_recv().ok()).any(|alert| alert["alert"] == "prover_key_unusable");
    assert!(!unusable(), "the stand-in's key file is usable");
    let cloud = Cloud::new(&section, endpoints.clone(), Some(&Values::new()), Gauge::default()).unwrap();
    assert!(!unusable(), "a secret that no bundle delivered pages secret_missing instead");
    assert_eq!(cloud.programs().await.unwrap(), [PROGRAM]);
    let missing = cloud.prove(fixture_step(b"input"), PROGRAM, limit(60)).await.unwrap_err();
    assert!(missing.to_string().contains("gcp_prover"), "{missing:#}");
    let other = cloud.prove(fixture_step(b"input"), B256::repeat_byte(0x9b), limit(60)).await.unwrap_err();
    assert!(other.to_string().contains("no prover image"), "{other:#}");
    let name: crate::config::SecretName = "gcp_prover".to_owned().try_into().unwrap();
    let values = Values::from([(name, crate::config::SecretValue::test("not-base64!secret-text"))]);
    let cloud = Cloud::new(&section, endpoints, Some(&values), Gauge::default()).unwrap();
    assert!(unusable(), "a delivered secret that is not a key pages");
    let garbled = format!("{:#}", cloud.prove(fixture_step(b"input"), PROGRAM, limit(60)).await.unwrap_err());
    assert!(garbled.contains("is not base64") && !garbled.contains("secret-text"), "{garbled}");
    assert!(stand_in.insertions().is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A token with less than five minutes left is traded for afresh at each call. A token with more left is reused. A
/// lifetime longer than an hour counts as an hour.
#[tokio::test]
async fn the_access_token_is_reused_until_it_nears_its_expiry() {
    let Cloudy { stand_in, cloud, dir, .. } = cloudy("cloud-prover-token", |_| Runner::Idle).await;
    let api = cloud.inner.api.as_ref().unwrap();
    stand_in.token_lifetime(60);
    api.download("engine-prover/none", 16).await.unwrap();
    api.download("engine-prover/none", 16).await.unwrap();
    assert_eq!(stand_in.tokens(), 2, "a token near its expiry is traded for afresh");
    stand_in.token_lifetime(u64::MAX);
    api.download("engine-prover/none", 16).await.unwrap();
    api.download("engine-prover/none", 16).await.unwrap();
    assert_eq!(stand_in.tokens(), 3, "a token with time left is reused");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Failed reads of the instance below `READ_FAILURES` in a row do not end a proof.
#[tokio::test(flavor = "multi_thread")]
async fn failed_reads_below_the_limit_do_not_end_a_proof() {
    let Cloudy { stand_in, cloud, dir, .. } = cloudy("cloud-prover-reads-fail", scripted).await;
    stand_in.reject(GPU, 1);
    stand_in.fail_instance_reads(5);
    cloud.prove(fixture_step(b"the step's input"), PROGRAM, limit(60)).await.unwrap();
    until_none_running(&stand_in).await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `READ_FAILURES` failed reads in a row end the proof, and its instance is deleted.
#[tokio::test(flavor = "multi_thread")]
async fn as_many_failed_reads_in_a_row_as_the_limit_end_the_proof() {
    let Cloudy { stand_in, cloud, dir, .. } = cloudy("cloud-prover-reads-end", |_| Runner::Idle).await;
    stand_in.fail_instance_reads(READ_FAILURES as usize);
    let failed = cloud.prove(fixture_step(b"input"), PROGRAM, limit(60)).await.unwrap_err();
    assert!(failed.to_string().contains("reads in a row failed"), "{failed:#}");
    until_none_running(&stand_in).await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An instance whose prover does not start within the boot timeout gives way to the next placement under Warning
/// `prover_fallback`, and is deleted.
#[tokio::test(flavor = "multi_thread")]
async fn a_prover_that_does_not_start_in_time_gives_way_to_the_next_placement() {
    let (_guard, mut alerts) = capture_alerts();
    let Cloudy { stand_in, cloud, dir, .. } = cloudy_booting("cloud-prover-boot", |_| Runner::Idle, "2s").await;
    stand_in.silence(GPU);
    let late = cloud.prove(fixture_step(b"input"), PROGRAM, limit(8)).await.unwrap_err();
    assert!(late.to_string().contains("past its limit"), "the idle CPU instance never reports: {late:#}");
    let tried = [("zone-a".to_owned(), GPU.to_owned()), ("zone-a".to_owned(), CPU.to_owned())];
    assert_eq!(stand_in.insertions(), tried, "the GPU type first, then the CPU type");
    let raised = std::iter::from_fn(|| alerts.try_recv().ok()).any(|alert| alert["alert"] == "prover_fallback");
    assert!(raised, "the fallback pages Warning");
    until_none_running(&stand_in).await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A limit that another game moves later keeps the proof going past the limit it started with, until the moved limit
/// passes. The clock is paused, so each move and each timer reads exactly.
#[tokio::test(start_paused = true)]
async fn a_moved_limit_holds_until_it_passes() {
    let (moves, limit) = tokio::sync::watch::channel(Instant::now() + Duration::from_secs(2));
    let waiting = tokio::spawn(past(limit));
    tokio::time::sleep(Duration::from_secs(1)).await;
    moves.send(Instant::now() + Duration::from_secs(600)).unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!waiting.is_finished(), "the moved limit holds");
    tokio::time::sleep(Duration::from_secs(598)).await;
    assert!(waiting.is_finished(), "the moved limit passes");
}

/// When every placement fails and the proof's limit passes with no attempt running, as when its game has stopped
/// asking, the proof's `prover_unplaced` and `prover_fallback` still resolve. Only one task waits for the limit,
/// however many attempts fail.
#[tokio::test]
async fn placement_alerts_resolve_when_the_limit_passes_between_attempts() {
    let (_guard, mut alerts, mut resolved) = capture_alerts_and_resolutions();
    let Cloudy { stand_in, cloud, dir, .. } = cloudy("cloud-prover-expires", |_| Runner::Idle).await;
    stand_in.reject(GPU, 2);
    stand_in.reject(CPU, 2);
    let (_moves, limit) = tokio::sync::watch::channel(Instant::now() + Duration::from_secs(2));
    for _ in 0..2 {
        let failed = cloud.prove(fixture_step(b"input"), PROGRAM, limit.clone()).await.unwrap_err();
        assert!(failed.to_string().contains("no cloud prover instance starts"), "{failed:#}");
    }
    let names = |alerts: &mut tokio::sync::mpsc::UnboundedReceiver<crate::test_support::Alert>, key: &str| {
        std::iter::from_fn(|| alerts.try_recv().ok()).map(|alert| alert[key].clone()).collect::<Vec<_>>()
    };
    let paged = names(&mut alerts, "alert");
    assert!(paged.contains(&"prover_unplaced".into()) && paged.contains(&"prover_fallback".into()), "{paged:?}");
    let early = names(&mut resolved, "alert_resolved");
    assert!(!early.contains(&"prover_unplaced".into()), "nothing resolves before the limit: {early:?}");
    assert_eq!(lock(&cloud.inner.expiring).len(), 1, "one task waits for the proof");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let late = names(&mut resolved, "alert_resolved");
    let count = |name: &str| late.iter().filter(|got| *got == name).count();
    assert_eq!((count("prover_unplaced"), count("prover_fallback")), (1, 1), "{late:?}");
    assert!(lock(&cloud.inner.expiring).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An earlier instance's proof whose objects are over their download's limits cannot be read back, however often it is
/// read. The step is proved again on a new instance, both when a part is too large and when the `done` object is.
#[tokio::test(flavor = "multi_thread")]
async fn an_earlier_proof_whose_objects_are_too_large_is_proved_again() {
    let Cloudy { stand_in, cloud, dir, .. } = cloudy("cloud-prover-too-large", scripted).await;
    stand_in.reject(GPU, 2);
    let step = fixture_step(b"the step's input");
    let earlier = "engine-prover-earlier";
    stand_in.put_object("proofs", &object_name("done"), earlier.as_bytes());
    stand_in.put_object("proofs", &object_name(&format!("{earlier}/parts/meta.json")), &vec![b' '; 65 * 1024]);
    cloud.prove(Arc::clone(&step), PROGRAM, limit(60)).await.unwrap();
    assert_eq!(stand_in.insertions().len(), 2, "a part over its limit: proved on a new instance");
    std::fs::remove_dir_all(dir.join("work")).unwrap();
    stand_in.put_object("proofs", &object_name("done"), &vec![b'a'; MAX_MARKER + 1]);
    cloud.prove(step, PROGRAM, limit(60)).await.unwrap();
    assert_eq!(stand_in.insertions().len(), 4, "a done object over its limit: proved on a new instance");
    until_none_running(&stand_in).await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An insertion that answers only after the boot timeout counts toward that timeout. The side gives the placement up
/// and tries the next, under Warning `prover_fallback`, and leaves no instance once the sweep has run.
#[tokio::test(flavor = "multi_thread")]
async fn an_insertion_slower_than_the_boot_timeout_gives_way_to_the_next_placement() {
    let (_guard, mut alerts) = capture_alerts();
    let Cloudy { stand_in, cloud, dir, .. } = cloudy_booting("cloud-prover-slow-insert", |_| Runner::Idle, "2s").await;
    stand_in.delay_inserts(GPU, Duration::from_secs(10));
    let late = cloud.prove(fixture_step(b"input"), PROGRAM, limit(8)).await.unwrap_err();
    assert!(late.to_string().contains("past its limit"), "the idle CPU instance never reports: {late:#}");
    // The stand-in records an insertion once it answers. The GPU type's never answered, since the side gave it up at
    // the boot timeout, so only the CPU type's is recorded, within the proof's limit.
    assert_eq!(stand_in.insertions(), [("zone-a".to_owned(), CPU.to_owned())], "the CPU type before the limit");
    let raised = std::iter::from_fn(|| alerts.try_recv().ok()).any(|alert| alert["alert"] == "prover_fallback");
    assert!(raised, "the fallback pages Warning");
    // An insertion that the cloud carried out after the side gave up would create an instance that no proof owns.
    tokio::time::sleep(Duration::from_secs(3)).await;
    cloud.sweep_once(cloud.inner.api.as_ref().unwrap()).await.unwrap();
    until_none_running(&stand_in).await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A read-back of an earlier instance's proof that stalls ends at the proof's limit, and starts no instance.
#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_read_back_of_an_earlier_proof_ends_at_the_limit() {
    let Cloudy { stand_in, cloud, dir, .. } = cloudy("cloud-prover-stalled-recovery", |_| Runner::Idle).await;
    stand_in.put_object("proofs", &object_name("done"), b"engine-prover-earlier");
    stand_in.put_object("proofs", &object_name("engine-prover-earlier/parts/meta.json"), b"{}");
    stand_in.delay_part_reads(Duration::from_secs(30));
    let started = Instant::now();
    let late = cloud.prove(fixture_step(b"input"), PROGRAM, limit(2)).await.unwrap_err();
    assert!(late.to_string().contains("past its limit"), "{late:#}");
    assert!(started.elapsed() < Duration::from_secs(10), "ended at the limit, not when the read gave up");
    assert!(stand_in.insertions().is_empty(), "no instance while the earlier proof is read");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A download of the parts that stalls after the instance reported ends at the proof's limit, and the instance is
/// deleted all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_download_of_the_parts_ends_at_the_limit() {
    let Cloudy { stand_in, cloud, dir, .. } = cloudy("cloud-prover-stalled-parts", scripted).await;
    stand_in.reject(GPU, 1);
    stand_in.delay_part_reads(Duration::from_secs(60));
    let started = Instant::now();
    let late = cloud.prove(fixture_step(b"the step's input"), PROGRAM, limit(15)).await.unwrap_err();
    assert!(late.to_string().contains("past its limit"), "{late:#}");
    assert!(started.elapsed() < Duration::from_secs(30), "ended at the limit, not when the download gave up");
    assert_eq!(stand_in.insertions().len(), 2, "the proof ran on the CPU type");
    until_none_running(&stand_in).await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A read of the bucket that fails while the side looks for a proof that an earlier instance finished fails the
/// attempt, so the queue tries again, rather than starting a new instance. The next attempt reads the proof back, still
/// with no new instance.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_bucket_read_of_an_earlier_proof_is_tried_again_rather_than_proving_again() {
    let Cloudy { stand_in, cloud, dir, .. } = cloudy("cloud-prover-bucket-read-fails", scripted).await;
    stand_in.reject(GPU, 1);
    let step = fixture_step(b"the step's input");
    cloud.prove(Arc::clone(&step), PROGRAM, limit(60)).await.unwrap();
    assert_eq!(stand_in.insertions().len(), 2, "proved once, on the CPU type");
    std::fs::remove_dir_all(dir.join("work")).unwrap();
    stand_in.fail_object_reads(ATTEMPTS as usize);
    let failed = cloud.prove(Arc::clone(&step), PROGRAM, limit(60)).await.unwrap_err();
    assert!(format!("{failed:#}").contains("503"), "the bucket's failure: {failed:#}");
    assert_eq!(stand_in.insertions().len(), 2, "no new instance while the bucket fails");
    let read = cloud.prove(Arc::clone(&step), PROGRAM, limit(60)).await.unwrap();
    assert_eq!(read.statement, step.statement);
    assert_eq!(stand_in.insertions().len(), 2, "read back from the bucket with no new instance");
    until_none_running(&stand_in).await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The sweep checks each listed instance's prefix itself, so another side's instance that the list returns despite its
/// filter is left alone.
#[tokio::test]
async fn the_sweep_leaves_another_sides_instance_that_the_list_returns() {
    let Cloudy { stand_in, cloud, dir, .. } = cloudy("cloud-prover-sweep-label", |_| Runner::Idle).await;
    stand_in.leave_instance("zone-a", "watcher-0123456789abcdef", "watcher", "00000000");
    stand_in.leave_instance("zone-a", "engine-prover-left-by-an-earlier-run", PREFIX, "00000000");
    stand_in.ignore_filter();
    let api = cloud.inner.api.as_ref().unwrap();
    assert_eq!(cloud.sweep_once(api).await.unwrap(), 1, "the side's own earlier instance");
    assert_eq!(stand_in.instances(), ["watcher-0123456789abcdef"], "another side's instance is left alone");
    std::fs::remove_dir_all(&dir).unwrap();
}
