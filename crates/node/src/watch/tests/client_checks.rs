//! A proving watcher's checks of a client's lines: a line is kept only once the halves it carries verify under its
//! epoch's signing key, a few lines a poll, a line naming what is kept already is not checked, one naming the copy's
//! history is held in memory until another history meets it, and written at once when anything held at its seq names
//! another, both sides of a conflict are written before the read passes it, in order once a failed write of the side
//! memory held is done, a check that cannot finish stops the read there until it can, and the read passes an answer
//! only once it is written, whatever the stream's frames hold.

use std::sync::atomic::Ordering;

use super::copy::{DOMAIN, open};
use super::poll::{config, ticks, watcher};
use super::prove::{Proving, head, observed, prover};
use crate::custody::Observed;
use crate::tee::EnclaveKey;
use crate::test_support::scratch_dir;
use crate::watch::Watcher;
use crate::watch::check::Held;
use crate::watch::client::{ClientFile, ClientRecord, MAX_LINES};
use crate::watch::prove::artefact::{Kind, Signed, Source};

/// What holds another history at a client's line's seq.
#[derive(Clone, Copy, Debug)]
enum Holder {
    KeptHead,
    ClientAnswer,
    StreamFrame,
    PostedCheckpoint,
    PostedHead,
    PairSetAside,
}

/// A v2 `kind` of signer epoch 1 at `seq` naming `prefix`, signed by `key` with both halves, or with its ECDSA half
/// alone when `hybrid` is false.
pub(super) fn record(key: &EnclaveKey, kind: &str, seq: u64, prefix: [u8; 32], hybrid: bool) -> String {
    let head = engine_wire::Head { epoch: 1, turn: 7, position: 1, seq, prefix };
    let inner = [0x99; 32];
    let tag = if kind == "answer" { engine_wire::RESPONSE_TAG_V2 } else { engine_wire::FRAME_TAG_V2 };
    let deployment = engine_wire::Deployment { chain_id: DOMAIN.chain_id, vault: DOMAIN.vault.0 };
    let signed = key.sign_hybrid(engine_wire::digest_of_inner(tag, &deployment, &head, &inner)).unwrap();
    let pq = engine_wire::decode_pq_signature(&signed.pq).unwrap();
    let pq = if hybrid { format!("0x{}", hex::encode(pq)) } else { "0x".to_owned() };
    serde_json::json!({
        "kind": kind, "epoch": 1, "turn": 7, "position": 1, "seq": seq, "prefix": format!("0x{}", hex::encode(prefix)),
        "inner": format!("0x{}", hex::encode(inner)), "signature": signed.ecdsa, "pq_signature": pq,
    })
    .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clients_line_is_kept_once_its_halves_verify_a_few_a_poll_and_a_check_that_cannot_finish_waits() {
    let (operator, dir) = (scratch_dir("watch-client-checks-operator"), scratch_dir("watch-client-checks-data"));
    ticks(&operator, 2).await;
    // Seqs past the copy's tip, which it cannot judge yet: each line that verifies is held in memory.
    let at = open(&operator).last_seq().unwrap() + 100;
    let cfg = config(&dir);
    let mut watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
    watcher.prover = Some(prover(&cfg));
    let path = dir.join("client.jsonl");
    watcher.client = Some(ClientFile::open(path.clone(), &dir));
    let (key, other) = (EnclaveKey::test_key(), EnclaveKey::generate());
    let lines = [
        record(&key, "answer", at, [0xa1; 32], true),
        // Another key's answer, and the first again, which names what is held.
        record(&other, "answer", at, [0xb2; 32], true),
        record(&key, "answer", at, [0xa1; 32], true),
        // A frame no chain point signs carries its ECDSA half alone, which strikes and pays nothing.
        record(&key, "frame", at + 1, [0xc3; 32], false),
    ];
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    watcher.prove(&observed(None)).await.unwrap();
    let held = |seq| watcher.frames.at(1, seq).iter().map(|signed| (signed.kind, signed.prefix)).collect::<Vec<_>>();
    let prefix = |byte| Some(alloy::primitives::B256::repeat_byte(byte));
    assert_eq!(held(at), [(Kind::Answer, prefix(0xa1))], "another key's answer is not held, nor a repeat");
    assert_eq!(held(at + 1), [(Kind::Frame, prefix(0xc3))]);
    let written = std::fs::read_to_string(dir.join("evidence/answers.jsonl")).unwrap();
    assert!(written.is_empty(), "nothing is written while nothing contradicts it: {written}");

    // At most `MAX_LINES` lines are read a poll; a check that cannot finish stops the read at its line.
    let more: Vec<String> =
        (0..MAX_LINES as u64 + 4).map(|n| record(&key, "answer", at + 10 + n, [0xd4; 32], true)).collect();
    std::fs::write(&path, lines.join("\n") + "\n" + &more.join("\n") + "\n").unwrap();
    watcher.chain.unreadable.store(true, Ordering::Relaxed);
    let reads = watcher.chain.reads.load(Ordering::Relaxed);
    watcher.prove(&observed(None)).await.unwrap();
    assert!(watcher.frames.at(1, at + 10).is_empty(), "nothing is held while its check cannot finish");
    assert_eq!(watcher.chain.reads.load(Ordering::Relaxed) - reads, 1, "the read stops at the first check");
    watcher.chain.unreadable.store(false, Ordering::Relaxed);
    watcher.prove(&observed(None)).await.unwrap();
    let kept = |watcher: &Watcher<'_, Proving>| {
        (at + 10..at + 14 + MAX_LINES as u64).filter(|seq| !watcher.frames.at(1, *seq).is_empty()).count()
    };
    assert_eq!(kept(&watcher), MAX_LINES, "a poll checks at most its share of lines");
    watcher.prove(&observed(None)).await.unwrap();
    assert_eq!(kept(&watcher), MAX_LINES + 4, "the next poll reads on");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clients_answer_is_written_before_the_read_passes_it_whatever_the_stream_holds() {
    let (operator, dir) = (scratch_dir("watch-client-written-operator"), scratch_dir("watch-client-written-data"));
    ticks(&operator, 2).await;
    // The copy's tip, where the answer names another history than the copy holds.
    let at = open(&operator).last_seq().unwrap();
    let cfg = config(&dir);
    let mut watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
    watcher.prover = Some(prover(&cfg));
    let path = dir.join("client.jsonl");
    watcher.client = Some(ClientFile::open(path.clone(), &dir));
    let line = record(&EnclaveKey::test_key(), "answer", at, [0xa1; 32], true);
    // The stream's chain point names the history the client's answer names, and is held in memory alone.
    let answer = serde_json::from_str::<ClientRecord>(&line).unwrap().signed();
    watcher.frames.hold(Signed { kind: Kind::Frame, source: Source::Stream, ..answer });
    let evidence = dir.join("evidence/answers.jsonl");
    watcher.answers.fail_writes(&evidence, "");
    std::fs::write(&path, format!("{line}\n")).unwrap();
    watcher.prove(&observed(None)).await.unwrap();
    assert!(watcher.answers.writing(), "the answer waits to be written");
    let unread = ClientFile::open(path.clone(), &dir).read_new().lines.len();
    assert_eq!(unread, 1, "the client's place stays before an answer a restart would lose");
    watcher.answers.restore_writes(&evidence);
    watcher.answers.retry();
    watcher.prove(&observed(None)).await.unwrap();
    let written = std::fs::read_to_string(&evidence).unwrap();
    // The failed write could not be cut back, so the answer starts a line of its own after an empty one.
    let kept: Vec<Signed> = written.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
    let client = kept.iter().filter(|signed| signed.source == Source::Client).count();
    assert_eq!(client, 1, "the client's answer is written though the stream held its history: {written}");
    assert!(ClientFile::open(path, &dir).read_new().lines.is_empty(), "the read passes it once it is written");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clients_line_naming_the_copys_history_is_held_and_kept_once_another_history_meets_it() {
    let (operator, dir) = (scratch_dir("watch-client-copy-operator"), scratch_dir("watch-client-copy-data"));
    ticks(&operator, 2).await;
    let copy = open(&operator);
    let tip = copy.last_seq().unwrap();
    let link = copy.replica().link_at(tip).expect("the copy holds its tip's link").link;
    drop(copy);
    let cfg = config(&dir);
    let mut watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
    watcher.prover = Some(prover(&cfg));
    let path = dir.join("client.jsonl");
    watcher.client = Some(ClientFile::open(path.clone(), &dir));
    let key = EnclaveKey::test_key();
    let published = record(&key, "answer", tip, link.0, true);
    std::fs::write(&path, published.clone() + "\n").unwrap();
    watcher.prove(&observed(None)).await.unwrap();
    assert_eq!(watcher.frames.at(1, tip).len(), 1, "an answer the published log agrees with is held");
    let evidence = dir.join("evidence/answers.jsonl");
    assert!(std::fs::read_to_string(&evidence).unwrap().is_empty(), "and not written while nothing contradicts it");
    // Another client shown another history at the seq.
    std::fs::write(&path, published + "\n" + &record(&key, "answer", tip, [0x6d; 32], true) + "\n").unwrap();
    watcher.prove(&observed(None)).await.unwrap();
    let kept = std::fs::read_to_string(&evidence).unwrap();
    assert_eq!(kept.lines().count(), 2, "both sides of the conflict are kept: {kept}");
    assert!(!watcher.chain.sent.lock().unwrap().is_empty(), "and proven");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clients_line_older_than_every_answer_held_once_they_are_full_is_passed_over_unchecked() {
    let (operator, dir) = (scratch_dir("watch-client-older-operator"), scratch_dir("watch-client-older-data"));
    ticks(&operator, 2).await;
    let at = open(&operator).last_seq().unwrap() + 10_000;
    let cfg = config(&dir);
    // As many client answers as are held, past the copy's tip, written by an earlier run.
    let evidence = cfg.data_dir.join("evidence");
    std::fs::create_dir_all(&evidence).unwrap();
    let held: Vec<String> = (0..4_096u64)
        .map(|n| {
            let head = engine_wire::Head { epoch: 1, turn: 7, position: 1, seq: at + n, prefix: [0xa1; 32] };
            let halves = (alloy::primitives::Bytes::from(vec![1; 65]), alloy::primitives::Bytes::new());
            let signed = Signed::v2(Kind::Answer, (&head, alloy::primitives::B256::ZERO), halves, Source::Client);
            serde_json::to_string(&signed).unwrap()
        })
        .collect();
    std::fs::write(evidence.join("answers.jsonl"), held.join("\n") + "\n").unwrap();
    let mut watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
    watcher.prover = Some(prover(&cfg));
    let path = dir.join("client.jsonl");
    watcher.client = Some(ClientFile::open(path.clone(), &dir));
    std::fs::write(&path, record(&EnclaveKey::test_key(), "answer", at - 1, [0xb2; 32], true) + "\n").unwrap();
    let reads = watcher.chain.reads.load(Ordering::Relaxed);
    watcher.prove(&observed(None)).await.unwrap();
    assert_eq!(watcher.chain.reads.load(Ordering::Relaxed), reads, "an answer older than all held is not checked");
    let lines = std::fs::read_to_string(evidence.join("answers.jsonl")).unwrap().lines().count();
    assert_eq!(lines, 4_096, "nor written again");
    assert!(ClientFile::open(path, &dir).read_new().lines.is_empty(), "the read passes it");
}

#[tokio::test(flavor = "multi_thread")]
async fn both_sides_of_a_conflict_are_written_before_the_read_passes_the_line_that_makes_it() {
    let (operator, dir) = (scratch_dir("watch-client-sides-operator"), scratch_dir("watch-client-sides-data"));
    ticks(&operator, 2).await;
    let copy = open(&operator);
    let tip = copy.last_seq().unwrap();
    let link = copy.replica().link_at(tip).expect("the copy holds its tip's link").link;
    drop(copy);
    let cfg = config(&dir);
    let mut watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
    watcher.prover = Some(prover(&cfg));
    let path = dir.join("client.jsonl");
    let mut client = ClientFile::open(path.clone(), &dir);
    let key = EnclaveKey::test_key();
    // The stream's chain point names the published history at the tip, and a client's answer names another.
    let published = record(&key, "answer", tip, link.0, true);
    let frame = serde_json::from_str::<ClientRecord>(&published).unwrap().signed();
    watcher.frames.hold(Signed { kind: Kind::Frame, source: Source::Stream, ..frame });
    std::fs::write(&path, record(&key, "answer", tip, [0x6d; 32], true) + "\n").unwrap();
    let Watcher { prover, chain, answers, frames, heads, following, .. } = &mut watcher;
    let follower = following.follower().map(|follower| &*follower);
    let take = (&mut *answers, &mut *frames, &*heads);
    prover.as_mut().unwrap().take_client_lines((&*chain, &observed(None)), &mut client, take, follower).await;
    // Read before any conflict pass of a poll runs.
    let written = std::fs::read_to_string(dir.join("evidence/answers.jsonl")).unwrap();
    let kept: Vec<Signed> = written.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let sources: Vec<Source> = kept.iter().map(|signed| signed.source).collect();
    assert_eq!(sources, [Source::Stream, Source::Client], "the chain point first, then the forged answer it meets");
    assert!(ClientFile::open(path, &dir).read_new().lines.is_empty(), "and only then is the line passed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_line_naming_the_copys_history_is_written_at_once_when_it_meets_a_held_conflict() {
    let (operator, dir) = (scratch_dir("watch-client-meets-operator"), scratch_dir("watch-client-meets-data"));
    ticks(&operator, 2).await;
    let copy = open(&operator);
    let tip = copy.last_seq().unwrap();
    let link = copy.replica().link_at(tip).expect("the copy holds its tip's link").link;
    drop(copy);
    let cfg = config(&dir);
    let mut watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
    watcher.prover = Some(prover(&cfg));
    let path = dir.join("client.jsonl");
    let mut client = ClientFile::open(path.clone(), &dir);
    let key = EnclaveKey::test_key();
    // A forged answer at the tip is kept already, and the stream's chain point names the published history there.
    let forged = serde_json::from_str::<ClientRecord>(&record(&key, "answer", tip, [0x6d; 32], true)).unwrap().signed();
    watcher.answers.keep(forged);
    let published = record(&key, "answer", tip, link.0, true);
    let frame = serde_json::from_str::<ClientRecord>(&published).unwrap().signed();
    watcher.frames.hold(Signed { kind: Kind::Frame, source: Source::Stream, ..frame });
    std::fs::write(&path, published + "\n").unwrap();
    let Watcher { prover, chain, answers, frames, heads, following, .. } = &mut watcher;
    let follower = following.follower().map(|follower| &*follower);
    let take = (&mut *answers, &mut *frames, &*heads);
    prover.as_mut().unwrap().take_client_lines((&*chain, &observed(None)), &mut client, take, follower).await;
    // Read before any conflict pass of a poll runs.
    let written = std::fs::read_to_string(dir.join("evidence/answers.jsonl")).unwrap();
    let kept: Vec<Signed> = written.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    let named: Vec<_> = kept.iter().map(|signed| (signed.source, signed.prefix)).collect();
    let prefix = |bytes: [u8; 32]| Some(alloy::primitives::B256::from(bytes));
    assert_eq!(
        named,
        [(Source::Client, prefix([0x6d; 32])), (Source::Client, prefix(link.0))],
        "the published side is written though memory holds its history"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_line_is_checked_under_the_pair_a_finalized_block_records_and_one_that_can_never_verify_blocks_nothing() {
    let (operator, dir) = (scratch_dir("watch-client-final-operator"), scratch_dir("watch-client-final-data"));
    ticks(&operator, 2).await;
    let at = open(&operator).last_seq().unwrap() + 100;
    let cfg = config(&dir);
    // The vault began epoch 1 at block 1,995: after the finalized block, 1,990, before the agreed one, 2,000.
    let observed = Observed { finalized: Some(super::poll::block(1_990)), ..observed(None) };
    let mut watcher = watcher(&cfg, &operator, Proving { begun_at: 1_995, ..Proving::new(observed, true) }, 0);
    watcher.prover = Some(prover(&cfg));
    let path = dir.join("client.jsonl");
    watcher.client = Some(ClientFile::open(path.clone(), &dir));
    let key = EnclaveKey::test_key();
    let line = |epoch: u64, seq: u64| {
        record(&key, "answer", seq, [0xa1; 32], true).replace("\"epoch\":1", &format!("\"epoch\":{epoch}"))
    };
    // Epoch 0 and an epoch past the vault's never verify, so they are passed over; epoch 1 waits for finality.
    let lines = [line(0, at), line(2, at + 1), line(1, at + 2)];
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    watcher.prove(&observed).await.unwrap();
    let unread = ClientFile::open(path.clone(), &dir).read_new();
    assert_eq!(unread.lines.iter().map(|(_, signed)| signed.seq).collect::<Vec<_>>(), [at + 2], "only epoch 1 waits");
    assert!(watcher.frames.at(1, at + 2).is_empty(), "nothing is held under a pair no finalized block records");
    // Once the finalized block records the epoch's pair, the line is checked under it and held.
    let finalized = Observed { finalized: Some(super::poll::block(2_000)), ..observed };
    watcher.prove(&finalized).await.unwrap();
    assert_eq!(watcher.frames.at(1, at + 2).len(), 1);
    // With no finalized block at all, a line waits.
    std::fs::write(&path, lines.join("\n") + "\n" + &line(1, at + 3) + "\n").unwrap();
    watcher.prove(&Observed { finalized: None, ..observed }).await.unwrap();
    assert!(watcher.frames.at(1, at + 3).is_empty());
    let unread = ClientFile::open(path, &dir).read_new();
    let unread: Vec<u64> = unread.lines.iter().map(|(_, signed)| signed.seq).collect();
    assert_eq!(unread, [at + 2, at + 3], "it waits for a finalized block, behind the line memory alone holds");
}

/// The copy of `operator`'s log's tip and the link it holds there.
pub(super) fn copy_tip(operator: &std::path::Path) -> (u64, alloy::primitives::B256) {
    let copy = open(operator);
    let tip = copy.last_seq().unwrap();
    (tip, copy.replica().link_at(tip).expect("the copy holds its tip's link").link)
}

/// Takes what `client` reads into `watcher` as a poll's client read does, before any conflict pass of the poll.
pub(super) async fn take(watcher: &mut Watcher<'_, Proving>, client: &mut ClientFile) {
    let Watcher { prover, chain, answers, frames, heads, following, .. } = watcher;
    let follower = following.follower().map(|follower| &*follower);
    let take = (&mut *answers, &mut *frames, &*heads);
    prover.as_mut().unwrap().take_client_lines((&*chain, &observed(None)), client, take, follower).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_line_whose_held_side_cannot_be_written_waits_and_both_sides_are_written_in_order_once_it_can() {
    let (operator, dir) = (scratch_dir("watch-client-partner-operator"), scratch_dir("watch-client-partner-data"));
    ticks(&operator, 2).await;
    let (tip, link) = copy_tip(&operator);
    let cfg = config(&dir);
    let mut watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
    watcher.prover = Some(prover(&cfg));
    let path = dir.join("client.jsonl");
    let mut client = ClientFile::open(path.clone(), &dir);
    let key = EnclaveKey::test_key();
    // The stream's chain point names the published history at the tip, and a client's answer names another.
    let point = serde_json::from_str::<ClientRecord>(&record(&key, "answer", tip, link.0, true)).unwrap().signed();
    watcher.frames.hold(Signed { kind: Kind::Frame, source: Source::Stream, ..point });
    std::fs::write(&path, record(&key, "answer", tip, [0x6d; 32], true) + "\n").unwrap();
    let evidence = dir.join("evidence/answers.jsonl");
    watcher.answers.fail_writes(&evidence, "");
    take(&mut watcher, &mut client).await;
    assert_eq!(watcher.answers.waiting(), 1, "only the chain point is queued");
    let kept: Vec<Source> = watcher.answers.at(1, tip).iter().map(|signed| signed.source).collect();
    assert_eq!(kept, [Source::Stream], "the client's answer is not kept while the chain point is unwritten");
    assert_eq!(ClientFile::open(path.clone(), &dir).read_new().lines.len(), 1, "the client's place stays before it");
    // Once writes are restored, a poll writes what is queued, then reads the line again.
    watcher.answers.restore_writes(&evidence);
    watcher.answers.retry();
    take(&mut watcher, &mut client).await;
    let written = std::fs::read_to_string(&evidence).unwrap();
    // The failed write could not be cut back, so the chain point starts a line of its own after an empty one.
    let kept: Vec<Signed> = written.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
    let sources: Vec<Source> = kept.iter().map(|signed| signed.source).collect();
    assert_eq!(sources, [Source::Stream, Source::Client], "the chain point first, then the answer it meets: {written}");
    assert!(ClientFile::open(path, &dir).read_new().lines.is_empty(), "and only then is the line passed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_line_naming_the_copys_history_is_written_at_once_whatever_holds_another_history_at_its_seq() {
    let operator = scratch_dir("watch-client-holders-operator");
    ticks(&operator, 2).await;
    let (tip, link) = copy_tip(&operator);
    let key = EnclaveKey::test_key();
    let published = record(&key, "answer", tip, link.0, true);
    let forged = serde_json::from_str::<ClientRecord>(&record(&key, "answer", tip, [0x6d; 32], true)).unwrap().signed();
    let holders = [
        Holder::KeptHead,
        Holder::ClientAnswer,
        Holder::StreamFrame,
        Holder::PostedCheckpoint,
        Holder::PostedHead,
        Holder::PairSetAside,
    ];
    for holder in holders {
        let dir = scratch_dir(&format!("watch-client-holders-{holder:?}"));
        let cfg = config(&dir);
        let mut watcher = watcher(&cfg, &operator, Proving::new(observed(None), true), 0);
        let mut prover = prover(&cfg);
        let pair = (alloy::primitives::Address::ZERO, alloy::primitives::B256::ZERO);
        match holder {
            Holder::KeptHead => watcher.heads.keep(head(tip, 0x6d)),
            Holder::ClientAnswer => watcher.answers.keep(forged.clone()),
            Holder::StreamFrame => {
                _ = watcher.frames.hold(Signed { kind: Kind::Frame, source: Source::Stream, ..forged.clone() })
            }
            Holder::PostedCheckpoint => {
                let root = Some(alloy::primitives::B256::repeat_byte(7));
                prover.hold_posted(
                    Signed { kind: Kind::Checkpoint, source: Source::Vault, root, ..forged.clone() },
                    pair,
                );
            }
            Holder::PostedHead => {
                prover.hold_posted(Signed::head_v2(&head(tip, 0x6d), Source::LogHeads).unwrap(), pair)
            }
            Holder::PairSetAside => {
                let other = Signed { prefix: Some(alloy::primitives::B256::repeat_byte(0x6e)), ..forged.clone() };
                prover.hold_aside(forged.clone(), other);
            }
        }
        watcher.prover = Some(prover);
        let path = dir.join("client.jsonl");
        let mut client = ClientFile::open(path.clone(), &dir);
        std::fs::write(&path, published.clone() + "\n").unwrap();
        take(&mut watcher, &mut client).await;
        assert!(watcher.frames.at(1, tip).iter().all(|held| held.source != Source::Client), "{holder:?}: not held");
        let written = std::fs::read_to_string(dir.join("evidence/answers.jsonl")).unwrap();
        let kept: Vec<Signed> = written.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        let published = |signed: &Signed| signed.source == Source::Client && signed.prefix == Some(link);
        assert!(kept.iter().any(published), "{holder:?}: the published answer is written at once: {written}");
        assert!(ClientFile::open(path, &dir).read_new().lines.is_empty(), "{holder:?}: and only then passed");
    }
}
