//! The sink a command's events go to. Code only appends; the two places that rewrite what a command emitted are
//! declared buffers: an admin command's last event, which the checks after its dispatch take back and re-append
//! (`Events::take_last`), and a multi-order's group, dropped when the order is refused or headed by its acceptance
//! (`Events::begin_group`). In a micro-step the sink holds only the unit's events, and what the command emitted
//! before the unit that its code may still read or take back (`Earlier`), a multi-order's group held across its
//! legs' units among them; everything else has gone to the stream.

use serde::{Deserialize, Serialize};

use crate::event::Event;

/// The events a command emits, in order.
#[derive(Debug, Default)]
pub(crate) struct Events {
    /// The events since the last unit boundary: in the live path, all of the command's.
    list: Vec<Event>,
    /// In a micro-step, the earlier events the unit may still read or take back.
    earlier: Option<Earlier>,
    /// Where the multi-order's group begun and not yet discarded or accepted begins in `list`.
    group: Option<usize>,
}

/// What a micro-step's unit may still see of the events its command emitted before it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "bounds", derive(schemars::JsonSchema))]
pub(crate) struct Earlier {
    /// While `hold_back`, the command's last event, kept from the stream so a later unit can take it back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) held: Option<Event>,
    /// Every event so far of the kinds a later unit reads back (`Events::recalled`), in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) recall: Vec<Event>,
    /// Whether the command's last event is held back: an admin command's, until the stress refresh takes it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) hold_back: bool,
    /// The events of a multi-order's group begun in an earlier unit, kept from the stream until the order is
    /// refused, which drops them, or accepted, which heads them with its acceptance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) group: Option<Vec<Event>>,
}

impl Events {
    /// A micro-step's sink over `earlier`, holding none of the unit's events yet.
    pub(crate) fn unit(mut earlier: Earlier) -> Self {
        let held = earlier.group.take();
        let group = held.is_some().then_some(0);
        Self { list: held.unwrap_or_default(), earlier: Some(earlier), group }
    }

    /// Appends `event`.
    pub(crate) fn push(&mut self, event: Event) {
        self.list.push(event);
    }

    /// Appends each of `events` in turn.
    pub(crate) fn extend(&mut self, events: impl IntoIterator<Item = Event>) {
        self.list.extend(events);
    }

    /// Takes back the command's last event, a declared buffer: an admin command's outcome, which the checks after
    /// its dispatch re-append so it stays last. In a micro-step it is held back from the stream until the stress
    /// refresh takes it.
    pub(crate) fn take_last(&mut self) -> Option<Event> {
        match &mut self.earlier {
            None => self.list.pop(),
            Some(earlier) => {
                // Only an admin command, whose last event stays held from its first unit, takes one back.
                assert!(earlier.hold_back, "only a held-back last event is taken back");
                self.list.pop().or_else(|| earlier.held.take())
            }
        }
    }

    /// Holds the command's last event back from the stream from here, in a micro-step: an admin command's, which the
    /// checks after its dispatch may take back.
    pub(crate) fn start_hold(&mut self) {
        if let Some(earlier) = &mut self.earlier {
            earlier.hold_back = true;
        }
    }

    /// Stops holding the last event back once the stress refresh has run, or will not, so it streams.
    pub(crate) fn release_hold(&mut self) {
        if let Some(earlier) = &mut self.earlier {
            earlier.hold_back = false;
        }
    }

    /// Begins a multi-order's group, a declared buffer: the events from here are dropped if the order is refused
    /// (`discard_group`) or headed by its acceptance (`accept_group`). In a micro-step it is held across the units
    /// of the order's legs.
    pub(crate) fn begin_group(&mut self) {
        assert!(self.group.is_none(), "a multi-order's group is the command's only one");
        self.group = Some(self.list.len());
    }

    /// How many fills the events of the group hold.
    pub(crate) fn group_fills(&self) -> usize {
        let start = self.group.expect("a group is open");
        self.list[start..].iter().filter(|event| matches!(event, Event::Fill(_))).count()
    }

    /// Drops the events of the group.
    pub(crate) fn discard_group(&mut self) {
        let start = self.group.take().expect("a group is open");
        self.list.truncate(start);
    }

    /// Puts `head` before the events of the group.
    pub(crate) fn accept_group(&mut self, head: Event) {
        let start = self.group.take().expect("a group is open");
        self.list.insert(start, head);
    }

    /// The command's events so far that a unit may read back: in the live path all of them, in a micro-step those
    /// of the kinds `recalled_kind` names before the unit, and every event of the unit.
    pub(crate) fn recalled(&self) -> impl Iterator<Item = &Event> {
        let (recall, held) = match &self.earlier {
            None => (&[][..], None),
            Some(earlier) => (earlier.recall.as_slice(), earlier.held.as_ref()),
        };
        recall.iter().chain(held).chain(&self.list)
    }

    /// The events, for the live path's return.
    pub(crate) fn into_vec(self) -> Vec<Event> {
        assert!(self.earlier.is_none(), "a micro-step's events go to the stream");
        assert!(self.group.is_none(), "a multi-order's group closes within its command");
        self.list
    }

    /// Ends a micro-step's unit: returns what streams now, in order, keeping back the command's last event while
    /// it is held, and the earlier state the next unit starts from.
    pub(crate) fn end_unit(mut self) -> (Vec<Event>, Earlier) {
        let mut earlier = self.earlier.expect("only a micro-step's unit ends");
        // A multi-order's group stays held until the order is refused or accepted; no admin command opens one.
        if let Some(start) = self.group {
            assert!(!earlier.hold_back, "no admin command opens a multi-order's group");
            earlier.group = Some(self.list.split_off(start));
        }
        let mut out: Vec<Event> = earlier.held.take().into_iter().chain(self.list).collect();
        if earlier.hold_back {
            earlier.held = out.pop();
        }
        earlier.recall.extend(out.iter().filter(|event| recalled_kind(event)).cloned());
        (out, earlier)
    }
}

#[cfg(test)]
impl PartialEq<Vec<Event>> for Events {
    /// Whether the sink holds exactly `other`, for tests of code that emits into one.
    fn eq(&self, other: &Vec<Event>) -> bool {
        self.list == *other
    }
}

#[cfg(test)]
impl<const N: usize> PartialEq<[Event; N]> for Events {
    /// Whether the sink holds exactly `other`, for tests of code that emits into one.
    fn eq(&self, other: &[Event; N]) -> bool {
        self.list == *other
    }
}

#[cfg(test)]
impl std::ops::Deref for Events {
    type Target = [Event];

    /// The events held, read-only, for tests.
    fn deref(&self) -> &[Event] {
        &self.list
    }
}

/// Whether a later unit of the command reads `event` back: the turn events `note_turns_drawn` reads, and the
/// admin outcome a benchmark batch's rollovers wait on before `V23`.
fn recalled_kind(event: &Event) -> bool {
    matches!(
        event,
        Event::TurnAssigned { .. } | Event::TurnRefused { .. } | Event::OperatorInstalled { .. } | Event::AdminApplied
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_back_last_event_is_taken_back_from_a_later_unit() {
        let mut first = Events::unit(Earlier { hold_back: true, ..Earlier::default() });
        first.push(Event::AdminApplied);
        let (streamed, earlier) = first.end_unit();
        assert!(streamed.is_empty(), "the last event is held back");
        let mut second = Events::unit(earlier);
        assert_eq!(second.take_last(), Some(Event::AdminApplied));
        second.push(Event::TurnTakenRejected { reason: "later".into() });
        second.push(Event::AdminApplied);
        second.release_hold();
        let (streamed, earlier) = second.end_unit();
        assert_eq!(streamed, vec![Event::TurnTakenRejected { reason: "later".into() }, Event::AdminApplied]);
        assert_eq!(earlier.held, None);
    }

    #[test]
    fn a_held_event_streams_before_the_next_unit_events() {
        let mut first = Events::unit(Earlier { hold_back: true, ..Earlier::default() });
        first.push(Event::AdminApplied);
        let (_, earlier) = first.end_unit();
        let mut second = Events::unit(earlier);
        second.push(Event::TurnTakenRejected { reason: "a".into() });
        let (streamed, earlier) = second.end_unit();
        assert_eq!(streamed, vec![Event::AdminApplied]);
        assert_eq!(earlier.held, Some(Event::TurnTakenRejected { reason: "a".into() }));
    }

    #[test]
    fn a_unit_reads_back_the_recalled_kinds_of_earlier_units() {
        let mut first = Events::unit(Earlier::default());
        first.push(Event::TurnTakenRejected { reason: "a".into() });
        first.push(Event::AdminApplied);
        let (_, earlier) = first.end_unit();
        let mut second = Events::unit(earlier);
        second.push(Event::TurnTakenRejected { reason: "b".into() });
        let read: Vec<&Event> = second.recalled().collect();
        assert_eq!(read, vec![&Event::AdminApplied, &Event::TurnTakenRejected { reason: "b".into() }]);
    }

    #[test]
    fn a_group_is_discarded_or_headed_by_its_acceptance() {
        let mut events = Events::default();
        events.push(Event::AdminApplied);
        events.begin_group();
        events.push(Event::TurnTakenRejected { reason: "leg".into() });
        events.discard_group();
        assert_eq!(events, vec![Event::AdminApplied]);
        events.begin_group();
        events.push(Event::TurnTakenRejected { reason: "leg".into() });
        events.accept_group(Event::AdminApplied);
        assert_eq!(
            events.into_vec(),
            vec![Event::AdminApplied, Event::AdminApplied, Event::TurnTakenRejected { reason: "leg".into() }]
        );
    }

    #[test]
    fn a_group_is_held_across_units_until_it_is_accepted_or_discarded() {
        let leg = |n: &str| Event::TurnTakenRejected { reason: n.into() };
        let mut first = Events::unit(Earlier::default());
        first.push(Event::AdminApplied);
        first.begin_group();
        first.push(leg("one"));
        let (streamed, earlier) = first.end_unit();
        assert_eq!(streamed, vec![Event::AdminApplied], "the group's events wait");
        let mut second = Events::unit(earlier);
        second.push(leg("two"));
        let (streamed, earlier) = second.end_unit();
        assert!(streamed.is_empty());
        let mut accepted = Events::unit(earlier.clone());
        accepted.accept_group(Event::AdminApplied);
        assert_eq!(accepted.end_unit().0, vec![Event::AdminApplied, leg("one"), leg("two")]);
        let mut refused = Events::unit(earlier);
        refused.discard_group();
        refused.push(leg("refused"));
        let (streamed, earlier) = refused.end_unit();
        assert_eq!((streamed, earlier.group), (vec![leg("refused")], None));
    }
}
