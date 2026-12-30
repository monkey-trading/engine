//! This module holds `Lodged`, the wrapper for a part of the state that has a leaf of its own in the state tree.
//!
//! A micro-step's witness gives the remaining-state leaf to every step. Some parts of that state are large, and most
//! steps never read them. In protocol version `V123` and later, those parts have leaves of their own
//! (`merkle::Lodging`), so a witness can leave out each part that its step does not read.
//!
//! A `Lodged` value reads as the value it wraps, through `Deref`. In a step whose witness leaves the part out, the
//! wrapper holds no value. Any read or change of such a part ends the step with no claim, by a panic whose payload is
//! `Missing::Lodged`. The live engine always holds every value, so it never panics this way.
//!
//! While a unit's reads are recorded, each read of a part sets a flag that the engine attached to the part
//! (`Engine::start_reads`). The witness builder uses those flags to give each part that the unit reads.

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::tracked::{Missing, missing};

/// A part of the state that has a leaf of its own in protocol version `V123` and later. A market's pending listing
/// notice is such a part in protocol version `ProtocolVersion::NOTICE_LEAVES` and later. It encodes and decodes as the
/// value it wraps.
pub struct Lodged<T> {
    /// The value. It is `None` only in a micro-step's engine whose witness left the part out.
    value: Option<T>,
    /// The flag that a read of the part sets while a unit's reads are recorded. A copy of the part shares the flag.
    probe: Option<Arc<AtomicBool>>,
}

impl<T> Lodged<T> {
    /// Returns a part that holds `value`.
    pub fn new(value: T) -> Self {
        Self { value: Some(value), probe: None }
    }

    /// Returns a part that a micro-step's witness left out.
    pub(crate) fn left_out() -> Self {
        Self { value: None, probe: None }
    }

    /// Returns the value without noting a read, or `None` when the witness left the part out. The leaf writes of a
    /// state root use it, since writing a part is not a read of it.
    pub(crate) fn given(&self) -> Option<&T> {
        self.value.as_ref()
    }

    /// Drops the value. `Engine::leave_out_lodged` calls this for each part without a key that a micro-step's witness
    /// leaves out.
    pub(crate) fn leave_out(&mut self) {
        self.value = None;
    }

    /// Makes each later read of the part set `flag`.
    pub(crate) fn probe(&mut self, flag: Arc<AtomicBool>) {
        self.probe = Some(flag);
    }

    /// Returns the value and consumes the part. Taking the value counts as a read of it.
    pub fn into_inner(self) -> T {
        self.note();
        self.value.unwrap_or_else(|| missing(Missing::Lodged))
    }

    /// Sets the part's flag, when the engine has attached one for a unit's reads.
    fn note(&self) {
        if let Some(flag) = &self.probe {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

impl<T> Deref for Lodged<T> {
    type Target = T;

    /// Returns the value. Ends a step whose witness left the part out.
    fn deref(&self) -> &T {
        self.note();
        self.value.as_ref().unwrap_or_else(|| missing(Missing::Lodged))
    }
}

impl<T> DerefMut for Lodged<T> {
    /// Returns the value for change. Ends a step whose witness left the part out.
    fn deref_mut(&mut self) -> &mut T {
        self.note();
        self.value.as_mut().unwrap_or_else(|| missing(Missing::Lodged))
    }
}

impl<T: Clone> Clone for Lodged<T> {
    /// Returns a copy that sets the same flag on a read. A copy of a part that the witness left out is also left out.
    fn clone(&self) -> Self {
        Self { value: self.value.clone(), probe: self.probe.clone() }
    }
}

impl<T: Default> Default for Lodged<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T> From<T> for Lodged<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T: PartialEq> PartialEq for Lodged<T> {
    /// Returns whether the two values are equal. The comparison reads both parts.
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl<T: Eq> Eq for Lodged<T> {}

impl<T: fmt::Debug> fmt::Debug for Lodged<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.value {
            Some(value) => fmt::Debug::fmt(value, f),
            None => f.write_str("<left out>"),
        }
    }
}

impl<T: Serialize> Serialize for Lodged<T> {
    /// Encodes the value. Encoding reads the part.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Deref::deref(self).serialize(serializer)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Lodged<T> {
    /// Decodes the value.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Self::new)
    }
}

#[cfg(feature = "bounds")]
impl<T: schemars::JsonSchema> schemars::JsonSchema for Lodged<T> {
    /// Returns true, so that the schema refers to the value's own definition and the type keeps one definition.
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> std::borrow::Cow<'static, str> {
        T::schema_name()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        generator.subschema_for::<T>()
    }
}

impl<T> Lodged<Option<T>> {
    /// Returns whether the value is `None`. Encodings use it to leave the field out, and the check reads the part.
    pub fn is_none(&self) -> bool {
        Deref::deref(self).is_none()
    }
}

#[cfg(test)]
mod tests;
