//! Workers that share the operator key share its nonce sequence: what they do when another signer takes theirs.

/// How many times a worker signs again when another signer takes its nonce first.
pub(crate) const NONCE_RETRIES: usize = 3;

/// Whether `err` is the node or the engine refusing a request for its nonce, which another signer of the operator key
/// took first.
pub(crate) fn nonce_conflict(err: &anyhow::Error) -> bool {
    format!("{err:#}").contains("invalid nonce")
}

/// Whether a worker whose attempt failed with `err` signs again: when another signer took its nonce first and it has
/// not yet lost `NONCE_RETRIES` of them, counted in `conflicts`.
pub(crate) fn retry_nonce_conflict(err: &anyhow::Error, conflicts: &mut usize, what: &str) -> bool {
    if !nonce_conflict(err) || *conflicts >= NONCE_RETRIES {
        return false;
    }
    *conflicts += 1;
    tracing::warn!("{what} lost its nonce to another signer, signing again: {err:#}");
    true
}
