//! The JSON shapes of the types that serialise by hand, for the bounds test (`bounds` feature): each a string of a
//! fixed alphabet and a most length, or the collection it wraps.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};

use crate::Fixed;
use crate::bounds::MAX_TIME_ZONE_BYTES;
use crate::emissions::TokenUnits;
use crate::hybrid::{PQ_PUBLIC_KEY_BYTES, PQ_SIGNATURE_BYTES, PqPublicKey, PqSignature};
use crate::session::WeekTime;
use crate::staking::UsdcUnits;
use crate::tracked::{TrackedMap, TrackedQueue, TrackedSet};
use crate::types::AccountId;

/// The most characters a `Fixed` prints: a sign, 30 whole digits, the point and 9 decimals.
const FIXED_CHARS: usize = 41;
/// The most digits a `u128` prints.
const U128_CHARS: usize = 39;

/// A string of at most `chars` characters from an alphabet JSON writes unescaped, one byte each.
fn ascii(name: &str, chars: usize) -> Schema {
    json_schema!({ "type": "string", "description": name, "maxLength": chars, "x-ascii": true })
}

impl JsonSchema for AccountId {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("AccountId")
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        ascii("AccountId", 42)
    }
}

impl JsonSchema for Fixed {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("Fixed")
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        ascii("Fixed", FIXED_CHARS)
    }
}

impl JsonSchema for TokenUnits {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("TokenUnits")
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        ascii("TokenUnits", U128_CHARS)
    }
}

impl JsonSchema for UsdcUnits {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("UsdcUnits")
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        ascii("UsdcUnits", U128_CHARS)
    }
}

impl JsonSchema for PqPublicKey {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("PqPublicKey")
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        ascii("PqPublicKey", PQ_PUBLIC_KEY_BYTES.div_ceil(3) * 4)
    }
}

impl JsonSchema for PqSignature {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("PqSignature")
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        ascii("PqSignature", PQ_SIGNATURE_BYTES.div_ceil(3) * 4)
    }
}

impl JsonSchema for WeekTime {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("WeekTime")
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        ascii("WeekTime", 9)
    }
}

/// The JSON shape of a `chrono_tz::Tz`: its IANA name.
pub struct TimeZoneName;

impl JsonSchema for TimeZoneName {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("TimeZoneName")
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        ascii("TimeZoneName", MAX_TIME_ZONE_BYTES)
    }
}

impl<K: Ord + JsonSchema, V: JsonSchema> JsonSchema for TrackedMap<K, V> {
    fn schema_name() -> Cow<'static, str> {
        BTreeMap::<K, V>::schema_name()
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        BTreeMap::<K, V>::json_schema(generator)
    }
}

impl<K: Ord + JsonSchema, V: JsonSchema> JsonSchema for crate::account::Held<K, V> {
    fn schema_name() -> Cow<'static, str> {
        BTreeMap::<K, V>::schema_name()
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        BTreeMap::<K, V>::json_schema(generator)
    }
}

impl<T: Ord + JsonSchema> JsonSchema for TrackedSet<T> {
    fn schema_name() -> Cow<'static, str> {
        BTreeSet::<T>::schema_name()
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        BTreeSet::<T>::json_schema(generator)
    }
}

impl<T: JsonSchema> JsonSchema for TrackedQueue<T> {
    fn schema_name() -> Cow<'static, str> {
        VecDeque::<T>::schema_name()
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        VecDeque::<T>::json_schema(generator)
    }
}
