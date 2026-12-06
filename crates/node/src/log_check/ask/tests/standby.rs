//! A verification counts only with its member's standby key's hybrid signature over the report data its quote
//! binds, that key being the member's promotable standby key wherever the custody quorum reads the schedule
//! listing one at the round's finalized block.

use super::*;

use crate::handover::StandbySignature;

#[tokio::test]
async fn a_verification_counts_only_with_the_standby_key_its_quote_binds_signing_on_both_halves() {
    let own = Platform { launch_digest: [0; 48], policy: 0, tcb: 0 };
    let checks =
        Checks { domain: domain(), provider: TeeProvider::Mock, cpu_models: &[], own: &own, now_seconds: None };
    let (c, nonce, asked, excluded) = (member(0xc, ""), [0x11; 32], statement(), sequencers(&[0xb]));
    // An answer from before hybrid member messages, the ML-DSA-65 half another standby key made over the same
    // answer, or another standby key's whole signature where the quote binds the first's.
    let other = crate::log_check::answer::tests::standby();
    let stripped = with_standby(answer(0xc, CONFIG, &nonce, &asked).await, |_| None);
    let replaced = with_standby(answer(0xc, CONFIG, &nonce, &asked).await, |signed| {
        let signed = signed.expect("a standby signature");
        let bound = report_data(domain(), &nonce, &asked, &CONFIG, (signed.key, signed.pq_key().unwrap().key_id()));
        let pq_signature = other.sign_hybrid(crate::log_check::answer_digest(&bound)).unwrap().pq;
        Some(StandbySignature { pq_signature, ..signed })
    });
    let substituted = with_standby(answer(0xc, CONFIG, &nonce, &asked).await, |_| {
        let bound = report_data(domain(), &nonce, &asked, &CONFIG, (other.address(), other.pq_public_key().key_id()));
        let by_other = other.sign_hybrid(crate::log_check::answer_digest(&bound)).unwrap();
        let pq_public_key = other.pq_public_key().to_base64();
        Some(StandbySignature {
            key: other.address(),
            pq_public_key,
            signature: by_other.ecdsa,
            pq_signature: by_other.pq,
        })
    });
    for (what, answer, says) in [
        ("an answer with no standby signature", stripped, "carries no hybrid signature"),
        ("another standby key's ML-DSA-65 half", replaced, "not signed by the standby key"),
        ("a standby key the quote does not bind", substituted, "binds other data"),
    ] {
        let err = admit(&checks, (&nonce, &asked), &c, &excluded, answer).expect_err(what);
        assert!(format!("{err:#}").contains(says), "{what}: {err:#}");
    }
}

/// A member's answer counts only from its promotable standby key where the custody quorum reads the schedule
/// listing one, and from the key its quote binds where it lists none: an answer by another key, or one whose
/// listing the quorum cannot read, goes to the next member.
#[tokio::test]
async fn an_answer_counts_only_from_the_members_promotable_standby_key_where_the_schedule_lists_one() {
    assert_eq!(first_admitted_listing(Some(head()), &[], Listed::Own).await, release_of(0xb));
    assert_eq!(first_admitted_listing(Some(head()), &[], Listed::Other).await, release_of(0xc));
    assert_eq!(first_admitted_listing(Some(head()), &[], Listed::Unread).await, release_of(0xc));
}

// ── Helpers ──

/// `answer` with its standby signature as `change` makes it of the one it carries.
fn with_standby(answer: Answer, change: impl FnOnce(Option<StandbySignature>) -> Option<StandbySignature>) -> Answer {
    match answer {
        Answer::Verified { config_sha256, evidence, standby } => {
            Answer::Verified { config_sha256, evidence, standby: change(standby) }
        }
        refused => refused,
    }
}
