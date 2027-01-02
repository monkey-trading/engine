//! Decodes a `Schedule` without serde's buffer for internally tagged enums.
//!
//! The decoder that serde derives for an internally tagged enum copies every entry of the object into a buffer
//! first, because the tag may follow other entries. A micro-step decodes the schedule of every market, so that copy
//! costs every such step. The encoder always writes the tag first. This decoder therefore reads the entries in place
//! when `kind` is the first key.
//!
//! The derived decoder, `Derived`, decodes every other input, with the entries already read put back in front. These
//! inputs are:
//! - an object whose first key is not `kind`, including an empty object;
//! - a sequence, which the derived decoder reads with the tag first;
//! - an always-open schedule with entries after its tag, which the derived decoder accepts and passes over.
//!
//! A weekly schedule read in place is held to the derived decoder's checks. Each of these faults is rejected:
//! - a second tag, an unknown field, a repeated field, or no `tz` or no `windows`;
//! - a field whose value does not decode;
//! - a window or a period written as an array with more elements than the struct's decoder reads.
//!
//! This decoder therefore accepts exactly the inputs that the derived decoder accepts, and returns the same schedule
//! for each. An input with a single fault gets the derived decoder's message. An input with two faults can get a
//! message about a different fault from the derived decoder's. The derived decoder reads every entry before it decodes
//! any field. It therefore reports first a fault that it finds while reading the entries, such as a second tag or a
//! syntax error.
//!
//! Keys are read as strings. Every key is a string in JSON and TOML, which are the formats the engine reads.
//!
//! The `time` module parses a date or time without chrono's general format parser when it has the shape that the
//! encoder writes. It parses the dates of a weekly schedule read in place, and the times of every `Period`. The values
//! and messages are chrono's.

use std::fmt;
use std::marker::PhantomData;

use serde::de::value::{MapAccessDeserializer, SeqAccessDeserializer};
use serde::de::{
    DeserializeOwned, DeserializeSeed, Error, Expected, IgnoredAny, IntoDeserializer, MapAccess, SeqAccess, Visitor,
};
use serde::{Deserialize, Deserializer};

pub(crate) mod time;

use crate::session::decode::derived::Schedule as Derived;
use crate::session::decode::time::Date;
pub(super) use crate::session::decode::time::date_time;
use crate::session::{Period, Schedule, Window};

/// The name of the tag that says which kind of schedule an object holds.
const TAG: &str = "kind";
/// The fields of a weekly schedule, in the order the derived decoder lists them in its messages.
const FIELDS: &[&str] = &["tz", "windows", "closed_dates", "closures", "special_sessions"];

#[cfg(test)]
thread_local! {
    /// The number of schedules that this thread has read in place. The test that checks which inputs are read in place
    /// compares this count before and after each decode.
    static READ_IN_PLACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The decoder that serde derives for `Schedule`, which decodes every input that is not read in place. It sits in a
/// module of its own, so that its type has the name `Schedule` and its messages are those of the derived decoder.
mod derived {
    use chrono::NaiveDate;
    use chrono_tz::Tz;
    use serde::Deserialize;

    use crate::session::{Period, Window};

    #[derive(Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
    pub(super) enum Schedule {
        AlwaysOpen,
        Weekly {
            tz: Tz,
            windows: Vec<Window>,
            #[serde(default)]
            closed_dates: Vec<NaiveDate>,
            #[serde(default)]
            closures: Vec<Period>,
            #[serde(default)]
            special_sessions: Vec<Period>,
        },
    }
}

impl From<Derived> for Schedule {
    fn from(derived: Derived) -> Self {
        match derived {
            Derived::AlwaysOpen => Schedule::AlwaysOpen,
            Derived::Weekly { tz, windows, closed_dates, closures, special_sessions } => {
                Schedule::Weekly { tz, windows, closed_dates, closures, special_sessions }
            }
        }
    }
}

impl<'de> Deserialize<'de> for Schedule {
    /// Decodes a schedule, reading it in place when its tag comes first.
    /// Error cases:
    /// - every input that the derived decoder of `Schedule` rejects
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(ScheduleVisitor)
    }
}

/// Reads a schedule from an object or, through `Derived`, from a sequence.
struct ScheduleVisitor;

impl<'de> Visitor<'de> for ScheduleVisitor {
    type Value = Schedule;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("internally tagged enum Schedule")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Schedule, A::Error> {
        Derived::deserialize(SeqAccessDeserializer::new(seq)).map(Schedule::from)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Schedule, A::Error> {
        match map.next_key_seed(FirstKey)? {
            Some(Key::Tag) => {}
            Some(Key::Other(key)) => return derived(Replayed { tag: None, tag_value: None, key: Some(key), map }),
            None => return derived(Replayed { tag: None, tag_value: None, key: None, map }),
        }
        match map.next_value::<Kind>()? {
            Kind::Weekly => weekly(map),
            Kind::AlwaysOpen => match map.next_key_seed(FirstKey)? {
                None => {
                    #[cfg(test)]
                    READ_IN_PLACE.with(|read| read.set(read.get() + 1));
                    Ok(Schedule::AlwaysOpen)
                }
                Some(Key::Tag) => Err(A::Error::duplicate_field(TAG)),
                Some(Key::Other(key)) => {
                    derived(Replayed { tag: Some("always_open"), tag_value: None, key: Some(key), map })
                }
            },
        }
    }
}

/// A map with the entries already read from it put back in front. The tag comes first, with its value, and then a key
/// whose value the map still holds.
struct Replayed<A> {
    /// The tag's value, when the tag was read. The tag is replayed first.
    tag: Option<&'static str>,
    /// The tag's value once the tag is replayed, until its value is read.
    tag_value: Option<&'static str>,
    /// A key that was read, whose value is the next one in `map`.
    key: Option<String>,
    map: A,
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for Replayed<A> {
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>, A::Error> {
        if let Some(value) = self.tag.take() {
            self.tag_value = Some(value);
            return seed.deserialize(IntoDeserializer::<A::Error>::into_deserializer(TAG)).map(Some);
        }
        if let Some(key) = self.key.take() {
            return seed.deserialize(IntoDeserializer::<A::Error>::into_deserializer(key)).map(Some);
        }
        self.map.next_key_seed(seed)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, A::Error> {
        match self.tag_value.take() {
            Some(value) => seed.deserialize(IntoDeserializer::<A::Error>::into_deserializer(value)),
            None => self.map.next_value_seed(seed),
        }
    }
}

/// A key of a schedule's object, which is either the tag or another key.
enum Key {
    Tag,
    Other(String),
}

/// Reads a key and says whether it is the tag.
struct FirstKey;

impl<'de> DeserializeSeed<'de> for FirstKey {
    type Value = Key;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Key, D::Error> {
        deserializer.deserialize_str(self)
    }
}

impl Visitor<'_> for FirstKey {
    type Value = Key;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a type tag `{TAG}` or any other value")
    }

    fn visit_str<E: Error>(self, key: &str) -> Result<Key, E> {
        Ok(if key == TAG { Key::Tag } else { Key::Other(key.to_owned()) })
    }
}

/// The kind of schedule that the tag identifies. An unknown kind is rejected with the derived decoder's message.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(variant_identifier, rename_all = "snake_case")]
enum Kind {
    AlwaysOpen,
    Weekly,
}

/// A key of a weekly schedule after its tag.
enum Field {
    Tag,
    Tz,
    Windows,
    ClosedDates,
    Closures,
    SpecialSessions,
}

impl<'de> Deserialize<'de> for Field {
    /// Reads a key of a weekly schedule, including a second tag.
    /// Error cases:
    /// - a key that is neither the tag nor one of `FIELDS`
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_identifier(FieldVisitor)
    }
}

/// Reads a key of a weekly schedule.
struct FieldVisitor;

impl Visitor<'_> for FieldVisitor {
    type Value = Field;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("field identifier")
    }

    fn visit_str<E: Error>(self, key: &str) -> Result<Field, E> {
        match key {
            TAG => Ok(Field::Tag),
            "tz" => Ok(Field::Tz),
            "windows" => Ok(Field::Windows),
            "closed_dates" => Ok(Field::ClosedDates),
            "closures" => Ok(Field::Closures),
            "special_sessions" => Ok(Field::SpecialSessions),
            _ => Err(E::unknown_field(key, FIELDS)),
        }
    }
}

/// A struct that an encoding may also write as an array, read in place as `Whole`.
trait Named: DeserializeOwned {
    /// The struct's name in its decoder's messages.
    const NAME: &'static str;
}

impl Named for Window {
    const NAME: &'static str = "Window";
}

impl Named for Period {
    const NAME: &'static str = "Period";
}

/// A struct read in place. The derived decoder reads the struct from its buffer, which rejects an array with more
/// elements than the struct's decoder reads. A format can leave those extra elements unread. `Whole` therefore reads
/// them and rejects the array.
struct Whole<T>(T);

impl<'de, T: Named> Deserialize<'de> for Whole<T> {
    /// Decodes the struct from an object or from an array, through `T`'s decoder.
    /// Error cases:
    /// - every input that `T`'s decoder rejects
    /// - an array with more elements than `T`'s decoder reads
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(WholeVisitor(PhantomData)).map(Whole)
    }
}

/// Reads a struct from an object or an array.
struct WholeVisitor<T>(PhantomData<T>);

impl<'de, T: Named> Visitor<'de> for WholeVisitor<T> {
    type Value = T;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "struct {}", T::NAME)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
        T::deserialize(MapAccessDeserializer::new(map))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<T, A::Error> {
        let mut counted = Counted { seq: &mut seq, count: 0 };
        let value = T::deserialize(SeqAccessDeserializer::new(&mut counted))?;
        let read = counted.count;
        let mut length = read;
        while seq.next_element::<IgnoredAny>()?.is_some() {
            length += 1;
        }
        if length > read {
            return Err(A::Error::invalid_length(length, &InSequence(read)));
        }
        Ok(value)
    }
}

/// A sequence that counts the elements read from it.
struct Counted<'a, A> {
    seq: &'a mut A,
    count: usize,
}

impl<'de, A: SeqAccess<'de>> SeqAccess<'de> for Counted<'_, A> {
    type Error = A::Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, A::Error> {
        let element = self.seq.next_element_seed(seed)?;
        self.count += usize::from(element.is_some());
        Ok(element)
    }
}

/// The expected length in an `invalid length` message. It is written `1 element in sequence` or `N elements in
/// sequence`, in the same words that serde's buffer uses for the derived decoder.
struct InSequence(usize);

impl Expected for InSequence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            1 => f.write_str("1 element in sequence"),
            count => write!(f, "{count} elements in sequence"),
        }
    }
}

/// Reads the rest of a weekly schedule after its tag, with the derived decoder's checks.
/// Error cases:
/// - a second tag, an unknown field or a repeated field
/// - a field whose value does not decode, or a window or period written as an array that is too long
/// - no `tz` or no `windows`
fn weekly<'de, A: MapAccess<'de>>(mut map: A) -> Result<Schedule, A::Error> {
    #[cfg(test)]
    READ_IN_PLACE.with(|read| read.set(read.get() + 1));
    let (mut tz, mut windows, mut closed_dates, mut closures, mut special_sessions) = (None, None, None, None, None);
    while let Some(field) = map.next_key::<Field>()? {
        match field {
            Field::Tag => return Err(A::Error::duplicate_field(TAG)),
            Field::Tz => read(&mut map, &mut tz, "tz")?,
            Field::Windows => read(&mut map, &mut windows, "windows")?,
            Field::ClosedDates => read(&mut map, &mut closed_dates, "closed_dates")?,
            Field::Closures => read(&mut map, &mut closures, "closures")?,
            Field::SpecialSessions => read(&mut map, &mut special_sessions, "special_sessions")?,
        }
    }
    Ok(Schedule::Weekly {
        tz: tz.ok_or_else(|| A::Error::missing_field("tz"))?,
        windows: whole(windows.ok_or_else(|| A::Error::missing_field("windows"))?),
        closed_dates: closed_dates
            .map_or_else(Vec::new, |dates: Vec<Date>| dates.into_iter().map(|Date(date)| date).collect()),
        closures: closures.map_or_else(Vec::new, whole),
        special_sessions: special_sessions.map_or_else(Vec::new, whole),
    })
}

/// Returns the windows or periods inside the `Whole` wrappers that `read` decoded.
fn whole<T>(pairs: Vec<Whole<T>>) -> Vec<T> {
    pairs.into_iter().map(|Whole(pair)| pair).collect()
}

/// Reads the value of the field `name` into `slot`.
/// Error cases:
/// - the field was read before
/// - the value does not decode
fn read<'de, A: MapAccess<'de>, T: Deserialize<'de>>(
    map: &mut A,
    slot: &mut Option<T>,
    name: &'static str,
) -> Result<(), A::Error> {
    if slot.is_some() {
        return Err(A::Error::duplicate_field(name));
    }
    *slot = Some(map.next_value()?);
    Ok(())
}

/// Decodes `map` with `Derived`.
fn derived<'de, A: MapAccess<'de>>(map: Replayed<A>) -> Result<Schedule, A::Error> {
    Derived::deserialize(MapAccessDeserializer::new(map)).map(Schedule::from)
}

#[cfg(test)]
mod tests;
