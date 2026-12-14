//! Whether a read of the log failed for want of reading it, which a retry may not meet again, or refused what it read,
//! which reading the same bytes again refuses again.

/// A read of the log that refused what it read: an entry that is no entry, an earlier segment that ends mid-line, an
/// offset or a link that does not follow, or an entry a replay refuses. The enclave writes none of these.
#[derive(Debug)]
pub(crate) struct LogMalformed;

impl std::fmt::Display for LogMalformed {
    /// What happened.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the log holds what this enclave never writes")
    }
}

impl std::error::Error for LogMalformed {}

/// Whether `e`, a read of the log that failed, failed for an I/O error, such as a file that cannot be opened or read:
/// anything else refused the log's own bytes.
pub(crate) fn unreadable(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| {
        cause.is::<std::io::Error>() || cause.downcast_ref::<serde_json::Error>().is_some_and(serde_json::Error::is_io)
    })
}

/// `e`, a read of the log that failed, marked `LogMalformed` unless an I/O error caused it (`unreadable`).
pub(crate) fn classify(e: anyhow::Error) -> anyhow::Error {
    if unreadable(&e) { e } else { e.context(LogMalformed) }
}
