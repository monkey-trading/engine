use super::*;
use crate::daily_snapshots::writer::Job;
use crate::snapshot::sealing::Encoding;
use crate::test_support::scratch_dir;
use engine_core::auth::{ClientAuth, Operator};
use engine_core::command::AdminCommand;
use engine_core::types::AccountId;

/// A snapshot's name is its checkpoint's offset, as recovery caches are named, and only such a name gives
/// one.
#[test]
fn a_snapshot_is_named_for_its_checkpoints_offset() {
    let offset = Offset { seq: 1_234_567, index: 3 };
    let name = crate::snapshot::name(offset);
    assert_eq!(offset_named(&name), Some(offset));
    for other in ["manifest.jsonl", "00000000000001234567-0000000003.json.tmp", "1234567-3.json", "x.json"] {
        assert_eq!(offset_named(other), None, "{other}");
    }
}

/// A snapshot is due at a checkpoint on a later UTC day than the last one taken, and at the first
/// checkpoint of all; one handed to the writer takes its day at once.
#[test]
fn a_snapshot_is_due_on_each_new_utc_day() {
    let dir = scratch_dir("daily-due");
    let mut writer = Writer::start(&dir, None).unwrap();
    let noon = 20_000 * DAY_MS + DAY_MS / 2;
    assert!(writer.due(noon), "the first checkpoint takes one");
    writer.take(job(Offset { seq: 5, index: 1 }, noon));
    assert!(!writer.due(noon + DAY_MS / 2 - 1), "the last millisecond of the day");
    assert!(writer.due(noon + DAY_MS / 2), "midnight");
    writer.finish();
    let listed = read_manifest(&dir).unwrap();
    assert_eq!((listed.len(), listed[0].ts), (1, noon));
    let restarted = Writer::start(&dir, Some(5)).unwrap();
    assert!(!restarted.due(noon + 1) && restarted.due(noon + DAY_MS / 2), "a restart reads the last day");
}

/// A published snapshot is listed with its file's length and SHA-256, and loads as the engine it holds; a
/// restart removes a staging file and an unlisted snapshot, and drops a listing past the log's last
/// checkpoint with its file.
#[test]
fn a_restart_keeps_only_listed_snapshots_of_checkpoints_the_log_holds() {
    let dir = scratch_dir("daily-restart");
    let listing = publish_now(&dir, job(Offset { seq: 5, index: 1 }, 0)).unwrap();
    let bytes = std::fs::read(dir.join(&listing.file)).unwrap();
    assert_eq!(listing.bytes, bytes.len() as u64);
    assert_eq!(listing.sha256, hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&bytes)));
    let later = publish_now(&dir, job(Offset { seq: 9, index: 1 }, DAY_MS)).unwrap();
    std::fs::write(dir.join("00000000000000000007-0000000001.json"), b"{}").unwrap();
    std::fs::write(dir.join(format!("{}.tmp", later.file)), b"{").unwrap();
    drop(Writer::start(&dir, Some(8)).unwrap());
    let mut held: Vec<String> =
        std::fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    held.sort();
    assert_eq!(held, [listing.file.clone(), MANIFEST.to_owned()]);
    assert_eq!(read_manifest(&dir).unwrap(), [listing]);
}

/// `keep_only` leaves the directory with the kept snapshot alone, and lists it though the manifest did not. It removes
/// every other listed snapshot, an unlisted one, a fetch's staging file, and a listing whose file is already gone. A
/// listing under a name that no offset gives loses only its line, and its file stays.
#[test]
fn keep_only_leaves_the_kept_snapshot_alone() {
    let dir = scratch_dir("daily-keep-only");
    let older = publish_now(&dir, job(Offset { seq: 5, index: 1 }, 0)).unwrap();
    let kept = publish_now(&dir, job(Offset { seq: 9, index: 1 }, DAY_MS)).unwrap();
    let gone = publish_now(&dir, job(Offset { seq: 12, index: 1 }, 2 * DAY_MS)).unwrap();
    std::fs::remove_file(dir.join(&gone.file)).unwrap();
    let mut misnamed = older.clone();
    misnamed.file = "other.json".into();
    std::fs::write(dir.join(&misnamed.file), b"{}").unwrap();
    // The kept snapshot is left unlisted, as when a fetch could not list it.
    writer::write_manifest(&dir, &[older, gone, misnamed]).unwrap();
    std::fs::write(dir.join("00000000000000000007-0000000001.json"), b"{}").unwrap();
    std::fs::write(dir.join(format!("{}.tmp", kept.file)), b"{").unwrap();
    keep_only(&dir, &kept).unwrap();
    let mut held: Vec<String> =
        std::fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    held.sort();
    assert_eq!(held, [kept.file.clone(), MANIFEST.to_owned(), "other.json".to_owned()]);
    assert_eq!(read_manifest(&dir).unwrap(), std::slice::from_ref(&kept));

    // `drop_listed` removes a snapshot and its line.
    drop_listed(&dir, &kept).unwrap();
    assert!(read_manifest(&dir).unwrap().is_empty() && !dir.join(&kept.file).exists());
}

/// A published snapshot carries the SHA-256 of its engine's encoding, which is that engine's state digest, the
/// replay state and history anchors it was handed, the writer's ML-DSA-65 key, and the writer's hybrid signature over
/// its deployment, offset, root, the SHA-256s of the engine, the replay state and the anchors as written and its PQ
/// key id, which verifies under the writer's pair there and under no other deployment, anchors or pair; its manifest
/// line is the format before signatures, which an earlier release reads.
#[test]
fn a_published_snapshot_is_signed_over_its_state_and_what_it_carries() {
    let dir = scratch_dir("daily-signed");
    let job = job(Offset { seq: 5, index: 1 }, 0);
    let (domain, key) = (job.signing.domain, job.signing.key.clone());
    let listing = publish_now(&dir, job).unwrap();
    let text = std::fs::read_to_string(dir.join(&listing.file)).unwrap();
    assert!(text.starts_with("{\"schema\":4,"), "the format leads the file");
    let written: serde_json::Value = serde_json::from_str(&text).unwrap();
    let engine: Engine = serde_json::from_value(written["engine"].clone()).unwrap();
    let state = state_digest(&engine).unwrap();
    assert_eq!(written["state"].as_str(), Some(hex::encode(state).as_str()));
    let carried: crate::sequencer::replay::Carried = serde_json::from_value(written["carried"].clone()).unwrap();
    assert_eq!(carried.digest().unwrap(), Carried::default().digest().unwrap(), "the replay state it was handed");
    assert_eq!(written["history"], serde_json::json!({}), "the anchors it was handed");
    assert_eq!(written["pq_public_key"].as_str(), Some(key.pq_public_key().to_base64().as_str()), "the writer's key");
    let signed = crate::tee::StoredSignature {
        signature: written["signature"].as_str().unwrap().to_owned(),
        pq_public_key: written["pq_public_key"].as_str().unwrap().to_owned(),
        pq_signature: written["pq_signature"].as_str().unwrap().to_owned(),
    };
    let root: engine_core::eip712::B256 = listing.root.parse().unwrap();
    let offset = Offset { seq: listing.seq, index: listing.index };
    let carried = sha256(serde_json::to_string(&Carried::default()).unwrap().as_bytes());
    let covered = Covered { state, carried, history: sha256(b"{}") };
    let verifies = |domain, covered, pair| {
        crate::tee::verify_stored(pair, |id| signature::digest(domain, offset, root, covered, id), &signed).is_ok()
    };
    assert!(verifies(domain, covered, key.pair()), "the writer's pair");
    let other = crate::log::CheckpointDomain { chain_id: domain.chain_id + 1, ..domain };
    assert!(!verifies(other, covered, key.pair()), "another deployment");
    let altered = Covered { history: sha256(b"{\"stats\":null}"), ..covered };
    assert!(!verifies(domain, altered, key.pair()), "other anchors");
    let another = crate::tee::EnclaveKey::generate().pair();
    assert!(!verifies(domain, covered, another), "another pair");
    let line: serde_json::Value =
        serde_json::from_str(std::fs::read_to_string(dir.join(MANIFEST)).unwrap().trim()).unwrap();
    let fields: Vec<&str> = line.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(fields, ["bytes", "file", "index", "root", "seq", "sha256", "ts"], "the manifest line's fields");
}

/// `load` refuses a snapshot of another format, one whose name, offset, checkpoint and engine disagree,
/// and one of a state before `V27` or custody finality.
#[test]
fn load_refuses_a_snapshot_it_cannot_start_a_range_from() {
    let dir = scratch_dir("daily-load");
    let listing = publish_now(&dir, job(Offset { seq: 5, index: 1 }, 0)).unwrap();
    let path = dir.join(&listing.file);
    let written: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let error = format!("{:#}", load(&path).err().expect("an engine at V0 is refused"));
    assert!(error.contains("predates V27"), "{error}");
    let cases: [(&str, Alter); 3] = [
        ("of format 5", |snapshot| snapshot["schema"] = 5.into()),
        ("names offset", |snapshot| snapshot["offset"] = "5:2".into()),
        ("stands at seq", |snapshot| snapshot["checkpoint"]["seq"] = 6.into()),
    ];
    for (said, alter) in cases {
        let mut snapshot = written.clone();
        alter(&mut snapshot);
        std::fs::write(&path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
        let error = format!("{:#}", load(&path).err().expect("refused"));
        assert!(error.contains(said), "{said}: {error}");
    }
}

/// A snapshot of format 1, which carries no state digest or signature, one of format 2, which carries no replay
/// state, and one of format 3, signed with ECDSA alone, load as the start of a range; one of format 2 to 4 lacking
/// either signed field is refused, one of format 3 or 4 must carry the replay state and history anchors, and one of
/// format 2 must not, and only one of format 4 carries, and must carry, the ML-DSA key and signature.
#[test]
fn load_reads_the_formats_before_and_refuses_one_without_its_fields() {
    let dir = scratch_dir("daily-formats");
    let offset = Offset { seq: 5, index: 1 };
    let mut job = job(offset, 0);
    job.engine = Encoding::Encoded(serde_json::to_string(&finality_engine(offset.seq)).unwrap());
    let listing = publish_now(&dir, job).unwrap();
    let path = dir.join(&listing.file);
    let written: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let write = |snapshot: &serde_json::Value| std::fs::write(&path, serde_json::to_vec(snapshot).unwrap()).unwrap();
    let without = |snapshot: &serde_json::Value, schema: u32, fields: &[&str]| {
        let mut lacking = snapshot.clone();
        lacking["schema"] = schema.into();
        for field in fields {
            lacking.as_object_mut().unwrap().remove(*field);
        }
        lacking
    };
    let loaded = load(&path).expect("a signed snapshot of a state with custody finality loads");
    assert_eq!((loaded.schema, loaded.offset), (4, offset));
    assert!(loaded.carried.is_some() && loaded.history.is_some(), "it carries the replay state and history anchors");
    assert!(loaded.pq_public_key.is_some() && loaded.pq_signature.is_some(), "it carries the ML-DSA key and half");

    let classical = without(&written, 3, &["pq_public_key", "pq_signature"]);
    write(&classical);
    let loaded = load(&path).expect("a snapshot of format 3 loads with its replay state");
    assert_eq!((loaded.schema, loaded.carried.is_some(), loaded.pq_signature.is_none()), (3, true, true));
    for (schema, fields, said) in [
        (3, &["pq_signature"][..], "carries an ML-DSA key and signature only in format 4"),
        (4, &["pq_public_key"][..], "carries an ML-DSA key and signature only in format 4"),
        (4, &["pq_signature"][..], "carries an ML-DSA key and signature only in format 4"),
        (3, &["pq_public_key", "pq_signature", "carried"][..], "carries replay state and history anchors only"),
        (4, &["history"][..], "carries replay state and history anchors only"),
    ] {
        write(&without(&written, schema, fields));
        let error = format!("{:#}", load(&path).err().expect("refused"));
        assert!(error.contains(said), "format {schema} without {fields:?}: {error}");
    }

    write(&without(&written, 2, &["carried", "history", "pq_public_key", "pq_signature"]));
    let loaded = load(&path).expect("a snapshot of format 2 loads with no replay state");
    assert_eq!((loaded.schema, loaded.carried.is_none()), (2, true));
    write(&without(&written, 2, &["pq_public_key", "pq_signature"]));
    let error = format!("{:#}", load(&path).err().expect("a format 2 snapshot carrying replay state is refused"));
    assert!(error.contains("carries replay state and history anchors only"), "{error}");

    let unsigned = ["state", "signature", "carried", "history", "pq_public_key", "pq_signature"];
    write(&without(&written, 1, &unsigned));
    let loaded = load(&path).expect("a snapshot of format 1 loads with no state digest or signature");
    assert_eq!((loaded.schema, loaded.offset, loaded.engine.last_seq()), (1, offset, Some(offset.seq)));
    assert_eq!(list(&dir).unwrap(), [(offset, path.clone())], "it starts a range at its offset");

    for (schema, field) in [(4, "state"), (4, "signature"), (3, "signature")] {
        write(&without(&written, schema, &[field]));
        let error = format!("{:#}", load(&path).err().expect("refused"));
        assert!(error.contains("carries no state digest or signature"), "format {schema} without {field}: {error}");
    }
}

/// A start refuses a snapshot whose engine's encoding differs by one byte from the one its signature covers, though
/// the engine it decodes to has the same state root: before `V91` the root leaves out the reference inside a pending
/// deposit's record, which the signature over the encoding's SHA-256 binds (`open_signed`).
#[test]
fn a_start_refuses_an_encoding_changed_by_one_byte_under_the_same_root() {
    let mut engine = Engine::default();
    crate::log::read_file(Path::new(BEFORE_RECORDS), |entry| {
        if let crate::log::LogEntry::Command(command) = entry {
            engine.apply(&command.sequenced).expect("the reference log replays");
        }
        Ok(())
    })
    .unwrap();
    let pending = engine.pending_deposits().keys().find(|reference| engine.recorded_deposit(reference).is_some());
    let reference = pending.expect("a receipt is pending").clone();
    let mut job = job(Offset { seq: engine.last_seq().expect("the log applied"), index: 1 }, 0);
    let signing = job.signing.clone();
    job.engine = Encoding::Encoded(serde_json::to_string(&engine).unwrap());
    job.checkpoint.signer = signing.key.address_hex();
    let dir = scratch_dir("daily-one-byte");
    let path = dir.join(publish_now(&dir, job).unwrap().file);
    open_signed(&path, signing.domain, signing.key.pair()).expect("the snapshot as written opens");

    // The last byte of the reference the pending deposit's record names.
    let mut bytes = std::fs::read(&path).unwrap();
    let record = format!("\"chain_ref\":\"{reference}\"}}");
    let found: Vec<usize> = String::from_utf8_lossy(&bytes).match_indices(&record).map(|(at, _)| at).collect();
    let [at] = found[..] else { panic!("one record names {reference}: {found:?}") };
    let last = at + record.len() - 3;
    bytes[last] = if bytes[last] == b'0' { b'1' } else { b'0' };
    std::fs::write(&path, &bytes).unwrap();
    let written: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let mut changed: Engine = serde_json::from_value(written["engine"].clone()).unwrap();
    assert_ne!(changed.pending_deposits()[&reference].chain_ref, reference, "the record names another reference");
    changed.rebuild_resting();
    changed.restore_indexes();
    assert_eq!(changed.state_root(), engine.state_root(), "the engine decoded has the same root");
    let refused = open_signed(&path, signing.domain, signing.key.pair()).err().expect("the changed snapshot opened");
    assert!(format!("{refused:#}").contains("is not the state its signature covers"), "{refused:#}");
}

/// An engine at `V27` with custody finality that applied commands up to `seq`, the state a range can start from.
fn finality_engine(seq: u64) -> Engine {
    let mut engine = Engine::new();
    let admin = |cmd| engine_core::command::Command::Admin(cmd);
    let mut commands = vec![
        admin(AdminCommand::SetClientAuth(ClientAuth::Unsigned)),
        admin(AdminCommand::SetOperator(Operator {
            address: AccountId([8; 20]),
            chain_id: 31337,
            vault: AccountId([9; 20]),
            pq_key_id: None,
        })),
    ];
    commands.extend(
        [ProtocolVersion::V21, ProtocolVersion::V22, ProtocolVersion::V27]
            .map(|version| admin(AdminCommand::ActivateProtocol { version })),
    );
    commands.resize(seq as usize + 1, engine_core::command::Command::Tick);
    for (seq, cmd) in commands.into_iter().enumerate() {
        engine.apply(&engine_core::command::Sequenced { seq: seq as u64, ts: 0, cmd }).unwrap();
    }
    engine
}

/// A writer busy with a snapshot is not ready, a day it cannot take is skipped, and its drop waits for its
/// thread a bounded time, whatever the thread waits for.
#[test]
fn a_busy_writer_skips_the_day_and_its_drop_waits_a_bounded_time() {
    let dir = scratch_dir("daily-busy");
    let mut writer = Writer::start(&dir, None).unwrap();
    assert!(writer.ready() && writer.due(0));
    // An encoding that never comes holds the thread.
    let (_encoder, pending) = std::sync::mpsc::channel::<crate::stats::background::Encoded>();
    writer.take(Job { engine: Encoding::Pending(pending), ..job(Offset { seq: 5, index: 1 }, 0) });
    // The thread clears `ready` as it takes the job; yielding to it, with no sleep, waits for that and no time.
    while writer.ready() {
        std::thread::yield_now();
    }
    assert!(!writer.due(1), "the day is taken");
    assert!(writer.due(DAY_MS) && !writer.ready());
    writer.skip(6, DAY_MS, "the writer is still writing the last one");
    assert!(!writer.due(DAY_MS + 1), "a skipped day is taken");
    let dropping = std::time::Instant::now();
    drop(writer);
    assert!(dropping.elapsed() < std::time::Duration::from_secs(10), "the drop waited {:?}", dropping.elapsed());
}

/// A day the sequencer skipped, or could not encode, raises `daily_snapshot_failed`, and the next snapshot
/// handed over resolves it, though the thread failed no publish itself; a snapshot published with none
/// raised resolves nothing.
#[test]
fn a_published_snapshot_resolves_the_alert_its_senders_end_raised() {
    let (_logging, _alerts, mut resolved) = crate::test_support::capture_alerts_and_resolutions();
    let mut resolutions = |name: &str, raise: fn(&mut Writer)| {
        let mut writer = Writer::start(&scratch_dir(name), None).unwrap();
        raise(&mut writer);
        writer.take(job(Offset { seq: 5, index: 1 }, DAY_MS));
        writer.finish();
        std::iter::from_fn(|| resolved.try_recv().ok()).count()
    };
    assert_eq!(resolutions("daily-resolve-none", |_| {}), 0, "nothing was raised");
    assert_eq!(resolutions("daily-resolve-skip", |w| w.skip(1, 0, "the writer is still writing")), 1, "a skipped day");
    assert_eq!(resolutions("daily-resolve-encoding", Writer::encoding_failed), 1, "an encoding that failed");
}

// ── Helpers ──

/// The node's reference log through `V90`, before each pending deposit's record had a leaf of its own, which ends
/// with the `V38` part's house receipt pending.
const BEFORE_RECORDS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/reference/v90.jsonl");

/// A change to a daily snapshot's JSON.
type Alter = fn(&mut serde_json::Value);

/// A snapshot of an engine that applied ticks up to `offset`'s seq, the last stamped `ts`, at a checkpoint.
fn job(offset: Offset, ts: Millis) -> Job {
    let mut engine = Engine::default();
    for seq in 0..=offset.seq {
        let tick = engine_core::command::Sequenced { seq, ts, cmd: engine_core::command::Command::Tick };
        engine.apply(&tick).unwrap();
    }
    let checkpoint = Checkpoint {
        parent: None,
        seq: offset.seq,
        root: format!("0x{}", hex::encode([offset.seq as u8; 32])),
        signature: String::new(),
        signer: format!("0x{}", hex::encode([1; 20])),
        domain: None,
        pq_signature: None,
        deferred_withdrawals: false,
        v3: None,
    };
    let engine = Encoding::Encoded(serde_json::to_string(&engine).unwrap());
    let carried = Encoding::Encoded(serde_json::to_string(&Carried::default()).unwrap());
    let history = crate::daily_snapshots::Pending::none();
    Job { offset, checkpoint, ts, engine, carried, history, signing: Signing::for_tests() }
}

/// A staged file whose rename fails is removed, so the next write can stage it again.
#[test]
fn a_staged_file_that_cannot_be_published_is_removed() {
    let dir = scratch_dir("daily-snapshots-staged");
    std::fs::create_dir_all(dir.join(MANIFEST).join("held")).unwrap();
    let staged = dir.join(format!("{MANIFEST}.tmp"));
    std::fs::write(&staged, b"{}\n").unwrap();
    assert!(writer::publish_staged(&staged, &dir.join(MANIFEST)).is_err(), "a rename onto a full directory");
    assert!(!staged.exists(), "the staged file is removed");
}
