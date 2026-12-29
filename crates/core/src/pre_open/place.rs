//! A reopening's stored place in its order list (`RestPlace`), which lets each micro-step unit of the reopening find
//! the next order to fill, and count the orders that are not reduce-only, without scanning the list from its start.
//!
//! A reopening fills the orders that are not reduce-only one a unit, in its Rest stage. The reopening's encoding
//! records only how many of them it has filled, `Reopening::rest_at`. Finding the next one from that count alone
//! means passing over every order before it, so a reopening that fills m orders would pass over about m * m / 2
//! entries in all. The stored place keeps where the last order was found, so each unit starts from there.
//!
//! The place is derived data. It changes no unit, event, continuation encoding or state root. The code that changes
//! a reopening's order list, in `pre_open::reopen`, keeps the place in step with it.

use crate::pre_open::reopen::Reopening;
use crate::types::{AccountId, OrderId};

/// What a reopening stores of its order list between units, so that a unit neither counts the list nor searches it
/// from its start. The reopening's encoding leaves this out, so a decoded reopening starts with nothing stored. Its
/// first unit then counts the list, in time proportional to the list, which the decoded encoding already holds. Two
/// stored places always compare equal, because a place is derived from the order list and is no part of the
/// reopening's state.
#[derive(Clone, Debug, Default)]
pub(crate) struct RestPlace {
    /// How many of the orders are not reduce-only, or `None` until they are counted.
    unreduced: Option<usize>,
    /// The order that the Rest stage last took: its place among the orders that are not reduce-only, and its index in
    /// the order list. `None` until the stage takes an order.
    taken: Option<(usize, usize)>,
}

impl RestPlace {
    /// Returns the place of a reopening whose order list is empty, with its count of orders that are not reduce-only.
    pub(super) fn counted() -> Self {
        RestPlace { unreduced: Some(0), taken: None }
    }
}

impl PartialEq for RestPlace {
    /// Returns true. A place is derived from the order list, which the reopening compares on its own.
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Reopening {
    /// Returns how many of the orders the reopening fills are not reduce-only. A reopening decoded since it last
    /// counted them counts them now.
    pub(crate) fn unreduced(&self) -> usize {
        let count = || self.orders.iter().filter(|(_, _, reduce_only)| !reduce_only).count();
        self.place.unreduced.unwrap_or_else(count)
    }

    /// Adds `order`, the next order the reopening fills, to the end of its order list, and keeps the stored count.
    pub(super) fn push_order(&mut self, order: (OrderId, AccountId, bool)) {
        if let Some(unreduced) = self.place.unreduced.as_mut().filter(|_| !order.2) {
            *unreduced += 1;
        }
        self.orders.push(order);
    }

    /// Sets `orders` as the orders the reopening fills, with their count.
    pub(super) fn set_orders(&mut self, orders: Vec<(OrderId, AccountId, bool)>) {
        self.orders = orders;
        self.place = RestPlace::default();
        self.place.unreduced = Some(self.unreduced());
    }

    /// Returns the order that the Rest stage fills next, or `None` once it has filled them all. That order is the
    /// one at place `rest_at` among the orders that are not reduce-only, in order id order. The search starts at the
    /// order the stage last took, when that order's place is at or before `rest_at`. Otherwise it starts at the first
    /// order. Each unit therefore passes over only the orders after the one the unit before it took.
    pub(super) fn next_rest(&mut self) -> Option<(OrderId, AccountId)> {
        let rest_at = self.rest_at;
        let unreduced_at = |index: usize| self.orders.get(index).is_some_and(|(_, _, reduce_only)| !reduce_only);
        let taken = self.place.taken.filter(|(at, index)| *at <= rest_at && unreduced_at(*index));
        let (mut at, from) = taken.unwrap_or((0, 0));
        for (index, (order_id, account, reduce_only)) in self.orders.iter().enumerate().skip(from) {
            if *reduce_only {
                continue;
            }
            if at == rest_at {
                self.place.taken = Some((at, index));
                return Some((*order_id, *account));
            }
            at += 1;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::work::Task;
    use crate::pre_open::reopen::ReopenStage;

    /// A reopening of market 1 with an empty order list, as `Reopening::task` makes one.
    fn reopening() -> Reopening {
        let Task::Reopen(reopening) = Reopening::task(1) else { unreachable!("a reopening's task") };
        reopening
    }

    /// The order at place `rest_at` among the orders that are not reduce-only, found by passing over every order.
    fn nth_unreduced(reopening: &Reopening) -> Option<(OrderId, AccountId)> {
        let unreduced = reopening.orders.iter().filter(|(_, _, reduce_only)| !reduce_only);
        unreduced.map(|(order_id, account, _)| (*order_id, *account)).nth(reopening.rest_at)
    }

    /// The Rest stage's next order and the count of orders that are not reduce-only are those a full pass over the
    /// order list gives, at every unit. That holds while the list grows one order a unit or is set whole, while the
    /// stage takes orders, takes the same order again or passes one, and after a decode drops the stored place.
    #[test]
    fn the_stored_place_gives_what_a_pass_over_the_order_list_gives() {
        let mut state = 0x2336_u64;
        let mut draw = move |n: u64| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) % n
        };
        let order = |order_id: u64, reduce_only: bool| (order_id, AccountId([(order_id % 7) as u8; 20]), reduce_only);
        let (mut taken, mut resumed) = (0, 0);
        for list in 0..200 {
            let mut reopening = reopening();
            let length = draw(40);
            if list % 2 == 0 {
                (1..=length).for_each(|order_id| reopening.push_order(order(order_id, draw(3) == 0)));
            } else {
                reopening.set_orders((1..=length).map(|order_id| order(order_id, draw(3) == 0)).collect());
            }
            reopening.stage = ReopenStage::Rest;
            for _ in 0..60 {
                let counted = reopening.orders.iter().filter(|(_, _, reduce_only)| !reduce_only).count();
                assert_eq!(reopening.unreduced(), counted, "list {list}");
                match draw(8) {
                    // A decode leaves the place out, so the next unit searches from the first order.
                    0 => {
                        reopening.place = RestPlace::default();
                        resumed += 1;
                    }
                    // The stress level moved, so a round of closes runs before the same order is taken again.
                    1 => {}
                    _ => reopening.rest_at += usize::from(reopening.rest_at < counted),
                }
                let expected = nth_unreduced(&reopening);
                assert_eq!(reopening.next_rest(), expected, "list {list} at {}", reopening.rest_at);
                taken += usize::from(expected.is_some());
            }
        }
        assert!(taken > 1_000 && resumed > 100, "{taken} orders taken, {resumed} places dropped");
    }
}
