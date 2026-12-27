//! Naming the refusal of a step whose pre-state or command names a protocol version newer than this build's latest.
//! Such a state or command does not decode, since no version past `ProtocolVersion::LATEST` is a variant this build
//! knows. Bytes that fail to decode are held to be ahead only when naming the latest version in place of each version
//! past it, at a version field, makes them decode: bytes that fail for any other reason, an unknown variant elsewhere
//! included, are not. The check runs only on that path, so it costs an honest step nothing.

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::guest::GuestError;
use crate::protocol::ProtocolVersion;

/// The fields a protocol version sits in: an activation's target and the state's version.
const VERSION_FIELDS: [&str; 2] = ["version", "protocol_version"];

/// The refusal of bytes that did not decode as a `T` for `reason`: `VersionAhead` when they fail only for a protocol
/// version past the latest (`ahead`), else `Malformed`.
pub(super) fn refusal<T: DeserializeOwned>(bytes: &[u8], reason: impl ToString) -> GuestError {
    match ahead::<T>(bytes) {
        Some(found) => GuestError::VersionAhead { found, latest: ProtocolVersion::LATEST },
        None => GuestError::Malformed(reason.to_string()),
    }
}

/// The first protocol version past the latest that `bytes` name at a version field, when naming the latest in its place
/// and in every other such place makes them decode as a `T`.
pub(super) fn ahead<T: DeserializeOwned>(bytes: &[u8]) -> Option<String> {
    let mut value: Value = serde_json::from_slice(bytes).ok()?;
    let mut found = None;
    name_latest(&mut value, &mut found);
    let found = found?;
    serde_json::from_value::<T>(value).ok().map(|_| found)
}

/// Names the latest version at every version field of `value` that names one past it, keeping the first in `found`.
fn name_latest(value: &mut Value, found: &mut Option<String>) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map.iter_mut() {
                match inner {
                    Value::String(named) if VERSION_FIELDS.contains(&key.as_str()) && past_latest(named) => {
                        found.get_or_insert_with(|| named.clone());
                        *named = format!("{:?}", ProtocolVersion::LATEST).to_lowercase();
                    }
                    _ => name_latest(inner, found),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| name_latest(item, found)),
        _ => {}
    }
}

/// Whether `named` is `v<n>` with `n` past the latest version's number.
fn past_latest(named: &str) -> bool {
    named.strip_prefix('v').and_then(|number| number.parse::<u64>().ok()).is_some_and(|number| number > latest_number())
}

/// The latest version's number, from its name.
fn latest_number() -> u64 {
    // Every version's name is `V` and its number.
    format!("{:?}", ProtocolVersion::LATEST)[1..].parse().expect("a version's name is V and its number")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::Sequenced;

    #[test]
    fn bytes_failing_only_at_a_version_field_past_the_latest_are_ahead_and_any_other_failure_is_malformed() {
        let next = format!("v{}", latest_number() + 1);
        let activation = |version: &str| {
            format!(r#"{{"seq":9,"ts":0,"cmd":{{"type":"admin","action":"activate_protocol","version":"{version}"}}}}"#)
        };
        let ahead_named = GuestError::VersionAhead { found: next.clone(), latest: ProtocolVersion::LATEST };
        assert_eq!(refusal::<Sequenced>(activation(&next).as_bytes(), "unknown variant"), ahead_named);
        // An unknown variant past the latest's number in any other field, a command's type or an action, is no version,
        // and neither is a version past it in bytes that fail for another reason too.
        for other in [
            format!(r#"{{"seq":9,"ts":0,"cmd":{{"type":"{next}"}}}}"#),
            format!(r#"{{"seq":9,"ts":0,"cmd":{{"type":"admin","action":"{next}"}}}}"#),
            format!(
                r#"{{"seq":"nine","ts":0,"cmd":{{"type":"admin","action":"activate_protocol","version":"{next}"}}}}"#
            ),
        ] {
            assert!(matches!(refusal::<Sequenced>(other.as_bytes(), "e"), GuestError::Malformed(_)), "{other}");
        }
        assert!(matches!(refusal::<Sequenced>(activation("v1").as_bytes(), "e"), GuestError::Malformed(_)));
        assert!(matches!(refusal::<Sequenced>(b"not json", "e"), GuestError::Malformed(_)));
    }
}
