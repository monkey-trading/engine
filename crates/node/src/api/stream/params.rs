//! A stream subscriber's parameters, and what a valid set of them asks for.

use serde::Deserialize;

use crate::api::ApiError;
use crate::log::Offset;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StreamParams {
    /// Start right after this offset: the last one the subscriber received.
    pub(super) after: Option<Offset>,
    /// Start at the first message of this seq; `0` is the whole log.
    pub(super) from: Option<u64>,
    /// `1` sends each message in a frame the enclave key signs, with a heartbeat at least every
    /// `api.heartbeat_interval`.
    pub(super) signed: Option<u8>,
    /// With `signed=1`, and only with it, the client's fresh 64 hex characters, which every frame
    /// is signed under.
    pub(super) challenge: Option<String>,
    /// With `signed=1`, `1` also sends each log head the enclave signs under the liveness rule as a
    /// `log_head` message, a member's follower's way to relay them: framed, or bare while trusted time
    /// does not bound the host clock, when the connection stays open for them.
    heads: Option<u8>,
    /// With `signed=1`, `1` also sends the server's operating state as a signed `status` frame at the
    /// start and on each change.
    status: Option<u8>,
    /// With `signed=1`, `1` also sends the operator's status notice as a signed `notice` frame at the
    /// start and on each change.
    notice: Option<u8>,
    /// With `signed=1`, `2` sends v2 frames, each naming the history it comes from; `1`, the default, v1 frames.
    version: Option<u8>,
}

/// What a subscriber's parameters ask for besides where to start and whether frames are signed.
pub(super) struct Wants {
    pub heads: bool,
    pub status: bool,
    pub notice: bool,
    /// v2 frames, which name their history (`version=2`).
    pub v2: bool,
}

impl StreamParams {
    /// What these parameters ask for besides where to start and whether frames are signed.
    /// Error cases:
    /// - `heads`, `status` or `notice` is not `1`, or comes without `signed=1`
    /// - `version` is not `1` or `2`, or is `2` without `signed=1`
    pub(super) fn wants(&self) -> Result<Wants, ApiError> {
        let flag = |value: Option<u8>, name: &str| match (value, self.signed) {
            (None, _) => Ok(false),
            (Some(1), Some(1)) => Ok(true),
            (Some(1), _) => Err(ApiError::BadRequest(format!("{name}=1 needs signed=1"))),
            (Some(_), _) => Err(ApiError::BadRequest(format!("{name} must be 1"))),
        };
        let (heads, status, notice) =
            (flag(self.heads, "heads")?, flag(self.status, "status")?, flag(self.notice, "notice")?);
        let v2 = match (self.version, self.signed) {
            (None | Some(1), _) => false,
            (Some(2), Some(1)) => true,
            (Some(2), _) => return Err(ApiError::BadRequest("version=2 needs signed=1".into())),
            (Some(_), _) => return Err(ApiError::BadRequest("version must be 1 or 2".into())),
        };
        Ok(Wants { heads, status, notice, v2 })
    }
}
