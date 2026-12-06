//! A member's holding while a change of signer is not yet final.

use super::episodes::next;
use super::rollback::rolled_back_then;
use super::*;
use crate::test_support::capture_alerts;

/// The secret of the key a stand-in operator signs under once the vault's signer is moving to it.
const MOVING: [u8; 32] = [0x77; 32];

/// A member whose own turn's keys are sealed follows while the vault's latest signer is another key
/// than its finalized one, as just after a promotion past it, rather than reopening those keys, and
/// accepts the frames the operator signs under the moving key, shown by the page a verified heartbeat
/// behind its copy raises; once the two agree again, it holds.
#[tokio::test]
async fn a_member_follows_while_a_change_of_signer_is_not_final_and_holds_once_it_is() {
    let (_guard, mut alerts) = capture_alerts();
    let fixture = Fixture::start("member-signer-moving", true).await;
    let operator = rolled_back_then(&fixture.log, false).await;
    fixture.registry.name(&operator.host);
    fixture.seal_own_turn();
    fixture.time.set(OWN + 1);
    let moving = operator.sign_as(MOVING);
    *fixture.registry.moving.lock().unwrap() = Some(AccountId(moving));
    *operator.enclave.lock().unwrap() = moving;
    let mut member = fixture.member();
    tokio::select! {
        _ = member.until_turn() => panic!("the member reopened keys a change of signer moves past"),
        paged = next(&mut alerts, "operator_log_rollback") => {
            assert_eq!(paged["operator"], format!("https://{}", operator.host));
        }
    }
    *fixture.registry.moving.lock().unwrap() = None;
    let mut member = fixture.member();
    let turn = crate::test_support::wait_for("the member to hold its turn", member.until_turn()).await;
    assert!(matches!(turn.unwrap(), Turn::Hold));
}

/// Frames signed by another key than the moving signer's are refused: the member hears no heartbeat in
/// them, so pages nothing.
#[tokio::test]
async fn a_member_refuses_frames_signed_by_another_key_than_the_moving_signer() {
    let (_guard, mut alerts) = capture_alerts();
    let fixture = Fixture::start("member-signer-moving-other", true).await;
    let operator = rolled_back_then(&fixture.log, false).await;
    fixture.registry.name(&operator.host);
    fixture.seal_own_turn();
    fixture.time.set(OWN + 1);
    // The operator attests the moving key but signs under the published mock key.
    let moving = EnclaveKey::from_secret(&MOVING).address();
    *fixture.registry.moving.lock().unwrap() = Some(AccountId(moving));
    *operator.enclave.lock().unwrap() = moving;
    let mut member = fixture.member();
    tokio::select! {
        _ = member.until_turn() => panic!("the member reopened keys a change of signer moves past"),
        _ = next(&mut alerts, "operator_log_rollback") => panic!("the member accepted a frame under another key"),
        () = async {
            operator.wait_for_connections(2).await;
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        } => {}
    }
}
