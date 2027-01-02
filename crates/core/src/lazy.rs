//! A value of the state decoded, as the engine holds every value it makes or decodes, or, in a micro-step's witness
//! (`witness`), as the canonical JSON a leaf commits, decoded only once a unit reads it. A step reads few of the
//! market specs and quotes a witness gives, and decoding them all was most of what every step cost.

use std::fmt;
use std::ops::{Deref, DerefMut, Range};
use std::sync::{Arc, OnceLock};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Reads a value from its canonical JSON without a JSON parser (`canonical`). It returns `None` for JSON of any other
/// form, which serde then decodes.
pub(crate) type Reader<T> = fn(&[u8]) -> Option<T>;

/// A value, decoded or as its canonical JSON until a reader needs it. It reads as the value (`Deref`); a change decodes
/// it first and drops the JSON, which then no longer encodes it (`json`). It encodes and decodes as the value. It has no
/// `Clone`, so `lazy.clone()` clones the value; a copy that stays encoded is `duplicate`.
pub struct Lazy<T> {
    decoded: OnceLock<T>,
    /// The value's canonical JSON while the value is unchanged since it was given so: a range of bytes others share.
    json: Option<(Arc<Vec<u8>>, Range<usize>)>,
    /// Reads the value from its canonical JSON without a JSON parser. When it is `None`, or returns `None`, serde decodes
    /// the JSON.
    read: Option<Reader<T>>,
}

/// Bytes that hold the JSON of the values a witness gives. They are a range of a buffer that those values share. In
/// the replay dispute's guest, the buffer is the guest's input, so the markets' JSON stays where the guest reads it
/// (`guest::run_owned`).
#[derive(Clone, Debug)]
pub(crate) struct Shared {
    bytes: Arc<Vec<u8>>,
    range: Range<usize>,
}

impl<T: DeserializeOwned> Deref for Lazy<T> {
    type Target = T;

    /// The value, decoded from its JSON the first time it is read.
    fn deref(&self) -> &T {
        self.decoded.get_or_init(|| {
            let json = self.json().expect("a value is decoded or encoded");
            // A value's JSON a root commits decodes; a witness that splits a market's JSON elsewhere gives JSON that is
            // no value, and a unit reading it ends the step with no claim.
            self.read
                .and_then(|read| read(json))
                .or_else(|| serde_json::from_slice(json).ok())
                .unwrap_or_else(|| crate::tracked::missing(crate::tracked::Missing::Value))
        })
    }
}

impl<T: DeserializeOwned> DerefMut for Lazy<T> {
    /// The value for change, which drops its JSON.
    fn deref_mut(&mut self) -> &mut T {
        let _ = Deref::deref(self);
        self.json = None;
        self.decoded.get_mut().expect("decoded above")
    }
}

impl<T> From<T> for Lazy<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T: DeserializeOwned + PartialEq> PartialEq<T> for Lazy<T> {
    /// Whether the value is `other`.
    fn eq(&self, other: &T) -> bool {
        **self == *other
    }
}

impl<T: DeserializeOwned + fmt::Debug> fmt::Debug for Lazy<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(Deref::deref(self), f)
    }
}

impl<T: DeserializeOwned + Serialize> Serialize for Lazy<T> {
    /// Encodes as the value.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Deref::deref(self).serialize(serializer)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Lazy<T> {
    /// Decodes as the value.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Self::new)
    }
}

impl From<Vec<u8>> for Shared {
    fn from(bytes: Vec<u8>) -> Self {
        let len = bytes.len();
        Shared { bytes: Arc::new(bytes), range: 0..len }
    }
}

impl Deref for Shared {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.bytes[self.range.clone()]
    }
}

impl PartialEq for Shared {
    /// Returns whether the two hold the same bytes, wherever their buffers hold them.
    fn eq(&self, other: &Shared) -> bool {
        **self == **other
    }
}

impl<T> Lazy<T> {
    /// A decoded value.
    pub fn new(value: T) -> Self {
        Self { decoded: OnceLock::from(value), json: None, read: None }
    }

    /// A value as its canonical JSON, which a root commits: the bytes `range` spans in `bytes`, which other values'
    /// JSON may share. It decodes when first read.
    /// Panics on a range outside the bytes, which no caller gives.
    pub(crate) fn encoded(bytes: Arc<Vec<u8>>, range: Range<usize>) -> Self {
        assert!(range.start <= range.end && range.end <= bytes.len(), "a value's JSON lies within its bytes");
        Self { decoded: OnceLock::new(), json: Some((bytes, range)), read: None }
    }

    /// Returns a value as its canonical JSON, in the same way as `encoded`. When the value is first read, `read` reads it
    /// from its JSON. Where `read` returns `None`, serde decodes the JSON.
    pub(crate) fn encoded_read(bytes: Arc<Vec<u8>>, range: Range<usize>, read: Reader<T>) -> Self {
        Self { read: Some(read), ..Self::encoded(bytes, range) }
    }

    /// The value's canonical JSON, while it is unchanged since it was given so.
    pub(crate) fn json(&self) -> Option<&[u8]> {
        self.json.as_ref().map(|(bytes, range)| &bytes[range.clone()])
    }

    /// The value, if it has been decoded.
    pub(crate) fn get(&self) -> Option<&T> {
        self.decoded.get()
    }

    /// Whether the value has been decoded, for the tests of what a step decodes.
    #[cfg(test)]
    pub(crate) fn is_decoded(&self) -> bool {
        self.decoded.get().is_some()
    }
}

impl<T: Clone> Lazy<T> {
    /// A copy, still encoded while this one is.
    pub(crate) fn duplicate(&self) -> Self {
        Self { decoded: self.decoded.clone(), json: self.json.clone(), read: self.read }
    }
}

impl Shared {
    /// Returns the bytes that `range` spans in `bytes`.
    /// Panics on a range outside the bytes, which no caller gives.
    pub(crate) fn new(bytes: Arc<Vec<u8>>, range: Range<usize>) -> Self {
        assert!(range.start <= range.end && range.end <= bytes.len(), "the bytes lie within their buffer");
        Shared { bytes, range }
    }

    /// Returns the buffer that the bytes lie in, and where in it they start.
    pub(crate) fn buffer(&self) -> (&Arc<Vec<u8>>, usize) {
        (&self.bytes, self.range.start)
    }
}

#[cfg(test)]
mod tests;
