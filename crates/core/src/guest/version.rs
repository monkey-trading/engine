//! Naming the refusal of a step whose pre-state or command names a protocol version newer than this build's latest.
//! Such a step does not decode, since no version past `ProtocolVersion::LATEST` is a variant this build knows; the
//! decoder's error names the variant it did not know, and the guest names the refusal by it only on that path, so the
//! check costs an honest step nothing.

use std::fmt::Display;

use crate::guest::GuestError;
use crate::protocol::ProtocolVersion;

/// The refusal of input that did not decode for `reason`: `VersionAhead` when the decoder met a protocol version
/// above this build's latest, else `Malformed`.
pub(super) fn refusal(reason: impl Display) -> GuestError {
    let reason = reason.to_string();
    match ahead_of_latest(&reason) {
        Some(found) => GuestError::VersionAhead { found, latest: ProtocolVersion::LATEST },
        None => GuestError::Malformed(reason),
    }
}

/// The version a decoder's error names as an unknown variant, when it is a protocol version above the latest:
/// `v<n>` with `n` past the latest's number.
fn ahead_of_latest(reason: &str) -> Option<String> {
    let rest = reason.strip_prefix("unknown variant `v")?;
    let digits = rest.find(|c: char| !c.is_ascii_digit())?;
    let number: u64 = rest[..digits].parse().ok()?;
    (rest[digits..].starts_with('`') && number > latest_number()).then(|| format!("v{number}"))
}

/// The latest version's number, from its name.
fn latest_number() -> u64 {
    // Every version's name is `V` and its number.
    format!("{:?}", ProtocolVersion::LATEST)[1..].parse().expect("a version's name is V and its number")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_above_the_latest_names_the_refusal_and_any_other_decoding_error_is_malformed() {
        let next = latest_number() + 1;
        let unknown = format!("unknown variant `v{next}`, expected one of `v2`, `v3` at line 1 column 40");
        assert_eq!(
            refusal(unknown),
            GuestError::VersionAhead { found: format!("v{next}"), latest: ProtocolVersion::LATEST }
        );
        let below = "unknown variant `v1`, expected one of `v2`, `v3` at line 1 column 40";
        assert!(matches!(refusal(below), GuestError::Malformed(_)), "v1 is no version past the latest");
        let latest = format!("unknown variant `v{}`, expected", latest_number());
        assert!(matches!(refusal(latest), GuestError::Malformed(_)));
        assert!(matches!(refusal("missing field `seq`"), GuestError::Malformed(_)));
        assert!(matches!(refusal("unknown variant `v12x`"), GuestError::Malformed(_)));
    }
}
