//! What a promotion holds the outgoing signer to before it trusts the copy, from what the replica was told of that
//! signer's identity from outside the copy, never from the copy alone: the identity confirmed, a seal of it verified
//! under a confirmed ML-DSA key, the copy cut back to its last clean seal, its runs covered by its seals, and the copy
//! ending on one. The promotion seals that identity with its keys, and every restart holds the copy to it again.

use anyhow::{Context, ensure};
use engine_core::types::AccountId;

use crate::sequencer::replay::LiveReplay;
use crate::standby::{Expect, Follower};
use crate::tee::keys::KeySet;

/// The command a promotion cuts the copy back to: the last one its signer's seal names with no command between them,
/// while commands follow it and the signer seals; `None` to go on from the copy's tip.
pub(super) fn provisional(replica: &LiveReplay) -> Option<crate::sequencer::journal::Sealable> {
    let sealer = replica.tip_sealer()?;
    let clean = replica.clean().filter(|_| replica.seals(&sealer))?;
    (Some(clean.seq) < replica.last_seq()).then_some(clean)
}

/// What a promotion holds the outgoing signer to before it trusts the copy, from what the replica was told of that
/// signer's identity from outside the copy, never from the copy alone: an identity whose ML-DSA key is confirmed needs
/// a seal of that signer the replica verified under it, a `signer` entry being none; and with none confirmed, the key
/// a follower of this member checked (`held`) is returned, for the replica to be built again expecting it from the
/// start. `None` when the copy stands as it is.
/// Error cases:
/// - an ML-DSA key is confirmed and the copy holds no seal of the signer: they were stripped, or it wrote none
/// - no identity is confirmed and no follower of this member checked a key of the signer
pub(super) fn confirm_outgoing(
    replica: &LiveReplay,
    held: &crate::standby::HeldKeys,
) -> anyhow::Result<Option<crate::standby::Expect>> {
    let Some(sealer) = replica.tip_sealer() else { return Ok(None) };
    match replica.expected(&sealer) {
        Some(_) => {
            ensure!(replica.sealed(&sealer), "the copy holds no seal of {sealer}, whose ML-DSA key a follower checked");
            Ok(None)
        }
        None => {
            let key = crate::standby::operator_key::held_key(held, sealer).with_context(|| {
                format!("no follower of this member checked the identity of {sealer}, the copy's last signer")
            })?;
            Ok(Some((sealer, key)))
        }
    }
}

/// The copy's last signer and the ML-DSA key the replica holds its seals to, if it was given one.
pub(super) fn outgoing(replica: &LiveReplay) -> Option<crate::standby::Expect> {
    let sealer = replica.tip_sealer()?;
    Some((sealer, replica.expected(&sealer)?))
}

/// Settles the follower's cover as a replay of the copy to its end does, with `whole` requiring every run that a
/// signer whose seals the replica requires ended to be covered by that signer's seals, and holds the copy to
/// `outgoing`, the outgoing signer's identity, whoever wrote after it (`outgoing_sealed`, `tip_sealed`): a promotion's
/// start, whose replica must stand as a whole replay of the copy would, settles it whole, and a restart, whose own
/// key's runs before its first seal are outstanding after a crash, verifies only the seals deferred to their runs'
/// ends.
/// Error cases:
/// - a deferred seal does not verify, or with `whole` a run is not covered (`LiveReplay::settle_cover`)
/// - the copy holds no seal of `outgoing`, or a run of its that no seal covers (`outgoing_sealed`)
/// - the copy ends on a command of `outgoing` that no clean seal names (`tip_sealed`)
pub(super) fn covered(follower: &mut Follower, outgoing: Option<&Expect>, whole: bool) -> anyhow::Result<()> {
    follower.settle_cover(whole)?;
    outgoing_sealed(follower.replica(), outgoing)?;
    tip_sealed(follower.replica(), outgoing)
}

/// Requires, of `outgoing`'s identity, a seal of that signer the replica verified and every run of its that ended
/// before the copy's end covered by its seals: a restart settles no cover whole, and once the
/// promoted key has written, the outgoing signer's last run ends inside the copy, where no tip check reaches it.
/// Error cases:
/// - the copy holds no seal of the signer, or an ended run of its that no seal covers (`LiveReplay::finish_for`)
fn outgoing_sealed(replica: &LiveReplay, outgoing: Option<&Expect>) -> anyhow::Result<()> {
    let Some((signer, _)) = outgoing else { return Ok(()) };
    ensure!(replica.sealed(signer), "the copy holds no seal of {signer}, whose ML-DSA key the promotion confirmed");
    replica.finish_for(signer)
}

/// Requires, when the copy's last command is `outgoing`'s, that a seal the replica verified names the command with no
/// command between them: a promotion goes on only from such a seal, and a
/// host that removed it, or put another line in its place, would leave the outgoing signer's last run unsealed in the
/// log the promoted member publishes.
/// Error cases:
/// - the copy ends on such a command and no clean seal names it
fn tip_sealed(replica: &LiveReplay, outgoing: Option<&Expect>) -> anyhow::Result<()> {
    let Some((signer, _)) = outgoing else { return Ok(()) };
    if replica.tip_sealer() != Some(*signer) {
        return Ok(());
    }
    let (last, clean) = (replica.last_seq(), replica.clean().map(|clean| clean.seq));
    ensure!(
        clean == last,
        "the copy ends on {signer}'s command at seq {last:?}, whose ML-DSA key the promotion confirmed, and no seal of \
         it names that command with none between them (the last such seal names seq {clean:?}): its seal was removed"
    );
    Ok(())
}

/// The identities a promoted member's restart builds its copy's replica expecting, from `keys`, the keys it resealed:
/// its own, the promoted key `promoted`'s, and the outgoing signer's, which the promotion confirmed and sealed with
/// them (`KeySet::promotion_outgoing`), never as the copy's own `signer` entries show it; with the outgoing one alone,
/// for the copy's end (`covered`).
/// Error cases:
/// - the keys do not load, or the outgoing identity's key does not decode
pub(super) fn restart_expects(keys: &KeySet, promoted: AccountId) -> anyhow::Result<(Vec<Expect>, Option<Expect>)> {
    let own = (promoted, keys.enclave_key()?.pq_public_key().clone());
    let outgoing = match &keys.promotion_outgoing {
        Some(identity) => Some((identity.signer, identity.key()?)),
        None => None,
    };
    Ok(([Some(own), outgoing.clone()].into_iter().flatten().collect(), outgoing))
}

/// Cuts the copy in `dir` back to the clean seal `clean`, keeping beside it first the rollback the commands the cut drops
/// make, so a crash anywhere after the cut still reopens every market through its pre-open window
/// (`Sequencer::resume_kept_rollback`); a cut that drops nothing keeps none.
/// Error cases:
/// - the rollback cannot be kept, or the cut fails
pub(super) fn cut_with_rollback(
    dir: &std::path::Path,
    clean: &crate::sequencer::journal::Sealable,
) -> anyhow::Result<()> {
    crate::standby::keep_seal_rollback(dir, clean.seq)?;
    crate::standby::cut_to_seal(dir, clean.seq)
}

/// Sets the state root of `follower`'s cut copy, at the seal `clean`, on the rollback its cut kept in `dir`, which the
/// notice names: known only once the copy has replayed.
/// Error cases:
/// - the record cannot be read or rewritten
pub(super) fn name_cut_root(
    dir: &std::path::Path,
    follower: &mut Follower,
    clean: &crate::sequencer::journal::Sealable,
) -> anyhow::Result<()> {
    crate::standby::set_seal_root(dir, clean.seq, follower.state_root())
}
