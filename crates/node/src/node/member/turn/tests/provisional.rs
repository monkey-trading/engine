//! What a member does with a copy whose tail a promoted operator's log refuses: it cuts another signer's tail past
//! that signer's last clean seal quietly, never below the clean seal its replica took, and never a tail this node
//! wrote as the operator, or might have, which it keeps and pages for instead.

use super::episodes::next;
use super::rollback::rolled_back_after;
use super::*;
use crate::test_support::capture_alerts;

/// The secret of the promoted key the stand-in operator signs under, the vault's signer once the promotion is seen.
const PROMOTED: [u8; 32] = [0x77; 32];

/// What the copy holds past the promoted operator's log, and what the member's sealing directory holds.
#[derive(Clone, Copy, PartialEq)]
enum Case {
    /// The failed operator's tail past its last clean seal, which another node wrote.
    Honest,
    /// The same, with that seal taken out of the copy's files once the member's replica has taken it.
    SealStripped,
    /// The same, with this node's own sealed keys naming the tail's sealer: the replaced operator itself.
    OwnKeys,
    /// The same, with this node's sealed keys holding another key beside a file of this release that does not open.
    UnreadableKeys,
}

/// A copy holding the failed operator's tail past its last clean seal is cut back to that seal with no page; one whose
/// seal the host took out after the replica took it, one this node's own keys sealed, and one beside sealed keys that
/// do not open, are each kept whole under `operator_log_rollback`.
#[tokio::test]
async fn a_member_cuts_another_nodes_provisional_tail_and_keeps_one_it_may_have_written() {
    for case in [Case::Honest, Case::SealStripped, Case::OwnKeys, Case::UnreadableKeys] {
        let (_guard, mut alerts) = capture_alerts();
        let fixture = Fixture::start(&format!("member-provisional-{}", case as u8), true).await;
        let copy = fixture.cfg.node.log_dir.clone();
        let clean = last_command(&fixture.log);
        let tip = crate::test_support::forge_command(&copy);
        let sealer = MockSealer { launch_digest: DIGEST };
        let sha256 = fixture.cfg.file_sha256;
        match case {
            Case::OwnKeys => {
                let own = KeySet::for_key(&EnclaveKey::test_key()).unwrap();
                KeyStore::create(&fixture.keys, &sealer, sha256, GENERATION - 1, own).unwrap();
            }
            Case::UnreadableKeys => {
                KeyStore::create(&fixture.keys, &sealer, sha256, GENERATION - 2, KeySet::generate().unwrap()).unwrap();
                let damaged = format!("{}-{}.sealed.json", hex::encode(fixture.release().id()), GENERATION - 1);
                std::fs::write(fixture.keys.join(damaged), b"{}").unwrap();
            }
            Case::Honest | Case::SealStripped => {}
        }
        let stripped = copy.clone();
        let operator = rolled_back_after(&fixture.log, false, move || {
            if case == Case::SealStripped {
                crate::test_support::replace_last_seal(&stripped);
            }
        })
        .await;
        let promoted = operator.sign_as(PROMOTED);
        *fixture.registry.moving.lock().unwrap() = Some(AccountId(promoted));
        *operator.enclave.lock().unwrap() = promoted;
        fixture.registry.name(&operator.host);
        fixture.time.set(FIRST + 1);
        let mut member = fixture.member();
        let drive = async {
            if case == Case::Honest {
                crate::test_support::wait_for("the provisional tail's cut", async {
                    while last_command(&copy) != clean {
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    }
                })
                .await;
                let paged =
                    std::iter::from_fn(|| alerts.try_recv().ok()).any(|line| line["alert"] == "operator_log_rollback");
                assert!(!paged, "the cut paged a rollback");
            } else {
                let paged = next(&mut alerts, "operator_log_rollback").await;
                assert_eq!(paged["operator"], format!("https://{}", operator.host));
                assert_eq!(last_command(&copy), tip, "case {}: the member cut the tail", case as u8);
            }
        };
        tokio::select! {
            _ = member.until_turn() => panic!("the member stopped following"),
            () = drive => {}
        }
    }
}

/// The seq of the last command of the log in `dir`.
fn last_command(dir: &std::path::Path) -> u64 {
    let last = log_entries(dir).into_iter().rev().find_map(|entry| match entry {
        crate::log::LogEntry::Command(command) => Some(command.sequenced.seq),
        _ => None,
    });
    last.expect("a command")
}
