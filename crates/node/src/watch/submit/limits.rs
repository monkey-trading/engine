//! Limits what a client address may send in a minute, and what all clients together may. A bucket refills evenly over
//! the minute, so a client that has used its share waits for more of it, not for the minute to end.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::time::{Duration, Instant};

use crate::limits::client_key;

/// The span a limit is stated over.
const WINDOW: Duration = Duration::from_secs(60);
/// How many addresses are tracked before the idle ones are dropped.
const TRACKED: usize = 65_536;
/// How many records one address may send in a minute that turn out not to verify.
const INVALID_PER_MINUTE: f64 = 3.0;

/// A bucket of `capacity` units that refills `capacity` a `WINDOW`.
#[derive(Clone, Copy, Debug)]
struct Bucket {
    left: f64,
    at: Instant,
}

impl Bucket {
    /// Creates a bucket of `capacity` units, full at `at`.
    fn full(capacity: f64, at: Instant) -> Self {
        Self { left: capacity, at }
    }

    /// Returns the units in the bucket at `now`.
    fn level(&self, capacity: f64, now: Instant) -> f64 {
        let refilled = now.saturating_duration_since(self.at).as_secs_f64() / WINDOW.as_secs_f64() * capacity;
        (self.left + refilled).min(capacity)
    }

    /// Returns the seconds until the bucket holds `units`, which is at least one.
    fn wait(level: f64, units: f64, capacity: f64) -> u64 {
        ((units - level) / capacity * WINDOW.as_secs_f64()).ceil().max(1.0) as u64
    }

    /// Takes `units` if the bucket holds them at `now`.
    /// Error cases:
    /// - the bucket holds fewer, and the error gives the seconds until it holds them
    fn take(&mut self, capacity: f64, units: f64, now: Instant) -> Result<(), u64> {
        let level = self.level(capacity, now);
        if level < units {
            return Err(Self::wait(level, units, capacity));
        }
        *self = Self { left: level - units, at: now };
        Ok(())
    }
}

/// One client address's buckets.
#[derive(Clone, Copy, Debug)]
struct Client {
    requests: Bucket,
    bytes: Bucket,
    /// Spent by each record that did not verify.
    invalid: Bucket,
    /// Spent by each connection.
    connections: Bucket,
}

/// The limits `[listen]` sets. The evidence route charges each request against them. The listener also keeps a table of
/// its own, in which it charges only each connection.
#[derive(Debug)]
pub(super) struct Limits {
    requests: f64,
    bytes: f64,
    connections: f64,
    total: f64,
    clients: HashMap<IpAddr, Client>,
    all: Bucket,
}

impl Limits {
    /// Creates the limits, with a full bucket for each client address and for all clients together at `now`.
    pub(super) fn new(requests: u32, bytes: u64, connections: u32, total: u64, now: Instant) -> Self {
        Self {
            requests: f64::from(requests),
            bytes: bytes as f64,
            connections: f64::from(connections),
            total: total as f64,
            clients: HashMap::new(),
            all: Bucket::full(total as f64, now),
        }
    }

    /// Charges a request of `bytes` body bytes from `client` at `now`: one request, the bytes, and one of the address's
    /// few records a minute that do not verify. The caller gives that last unit back with `refund_invalid` when the
    /// record turns out to be fine, so that records still being checked count against it too. A refusal charges the
    /// address its request, which a flood must pay for, and nothing else.
    /// Error cases:
    /// - the address has used its share, or has sent or has in flight too many records that did not verify, and
    ///   the error gives the seconds to wait
    pub(super) fn charge(&mut self, client: IpAddr, bytes: u64, now: Instant) -> Result<(), u64> {
        let key = client_key(client);
        if self.clients.len() >= TRACKED && !self.clients.contains_key(&key) {
            self.forget_idle(now);
        }
        let (requests, capacity, connections) = (self.requests, self.bytes, self.connections);
        let state = self.clients.entry(key).or_insert_with(|| Client {
            requests: Bucket::full(requests, now),
            bytes: Bucket::full(capacity, now),
            invalid: Bucket::full(INVALID_PER_MINUTE, now),
            connections: Bucket::full(connections, now),
        });
        state.requests.take(requests, 1.0, now)?;
        let invalid = state.invalid.level(INVALID_PER_MINUTE, now);
        if invalid < 1.0 {
            return Err(Bucket::wait(invalid, 1.0, INVALID_PER_MINUTE));
        }
        state.bytes.take(capacity, bytes as f64, now)?;
        state.invalid = Bucket { left: invalid - 1.0, at: now };
        Ok(())
    }

    /// Charges a connection from `client` at `now`. A connection that the address opens beyond its share is closed
    /// without a handshake, which costs the route little.
    /// Error cases:
    /// - the address has opened its share of connections for the minute, and the error gives the seconds to wait
    pub(super) fn charge_connection(&mut self, client: IpAddr, now: Instant) -> Result<(), u64> {
        let key = client_key(client);
        if self.clients.len() >= TRACKED && !self.clients.contains_key(&key) {
            self.forget_idle(now);
        }
        let (requests, capacity, connections) = (self.requests, self.bytes, self.connections);
        let state = self.clients.entry(key).or_insert_with(|| Client {
            requests: Bucket::full(requests, now),
            bytes: Bucket::full(capacity, now),
            invalid: Bucket::full(INVALID_PER_MINUTE, now),
            connections: Bucket::full(connections, now),
        });
        state.connections.take(connections, 1.0, now)
    }

    /// Charges `bytes` of a body that parsed as a record against the bytes all clients share, so that bodies that are
    /// not records cannot use them up.
    /// Error cases:
    /// - all clients have used their share, and the error gives the seconds to wait
    pub(super) fn charge_total(&mut self, bytes: u64, now: Instant) -> Result<(), u64> {
        self.all.take(self.total, bytes as f64, now)
    }

    /// Gives back the unit that `charge` took for a record from `client` that did verify, or never reached a check.
    pub(super) fn refund_invalid(&mut self, client: IpAddr, now: Instant) {
        if let Some(state) = self.clients.get_mut(&client_key(client)) {
            let level = state.invalid.level(INVALID_PER_MINUTE, now);
            state.invalid = Bucket { left: (level + 1.0).min(INVALID_PER_MINUTE), at: now };
        }
    }

    /// Drops the addresses whose buckets have refilled, which a new address would start with anyway. If that leaves the
    /// table full, it drops the half of the addresses whose last charge of any kind was longest ago. It counts
    /// addresses, so that addresses that were charged at one instant are not all dropped together.
    fn forget_idle(&mut self, now: Instant) {
        let (requests, bytes, connections) = (self.requests, self.bytes, self.connections);
        self.clients.retain(|_, client| {
            client.requests.level(requests, now) < requests
                || client.bytes.level(bytes, now) < bytes
                || client.invalid.level(INVALID_PER_MINUTE, now) < INVALID_PER_MINUTE
                || client.connections.level(connections, now) < connections
        });
        if self.clients.len() >= TRACKED {
            let latest =
                |state: &Client| state.requests.at.max(state.bytes.at).max(state.invalid.at).max(state.connections.at);
            let mut by_age: Vec<(Instant, IpAddr)> =
                self.clients.iter().map(|(client, state)| (latest(state), *client)).collect();
            by_age.sort_unstable();
            for (_, client) in by_age.into_iter().take(TRACKED / 2) {
                self.clients.remove(&client);
            }
        }
    }
}

/// A count of units spent in the last minute, at most `per_minute`.
#[derive(Debug)]
pub(in crate::watch) struct Window {
    per_minute: usize,
    taken: VecDeque<(Instant, usize)>,
    spent: usize,
}

impl Window {
    /// Creates a window of `per_minute` units.
    pub(in crate::watch) fn new(per_minute: u32) -> Self {
        Self { per_minute: per_minute as usize, taken: VecDeque::new(), spent: 0 }
    }

    /// Spends `cost` units at `now`. It returns false, and spends nothing, when the minute's units would pass the limit.
    pub(in crate::watch) fn take(&mut self, now: Instant, cost: usize) -> bool {
        while let Some((at, units)) = self.taken.front().copied() {
            if now.saturating_duration_since(at) < WINDOW {
                break;
            }
            self.taken.pop_front();
            self.spent -= units;
        }
        if self.spent + cost > self.per_minute {
            return false;
        }
        self.taken.push_back((now, cost));
        self.spent += cost;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    #[test]
    fn an_address_gets_its_requests_for_a_minute_and_then_a_wait() {
        let start = Instant::now();
        let mut limits = Limits::new(10, 1 << 20, 1_000, 1 << 22, start);
        let client: IpAddr = "203.0.113.7".parse().unwrap();
        for _ in 0..10 {
            limits.charge(client, 100, start).expect("within the ten");
            limits.refund_invalid(client, start);
        }
        assert_eq!(limits.charge(client, 100, start), Err(6), "a request refills in six seconds");
        limits.charge(client, 100, at(start, 6)).expect("one refilled");
        let other: IpAddr = "203.0.113.8".parse().unwrap();
        limits.charge(other, 100, start).expect("another address has its own");
    }

    #[test]
    fn the_bytes_are_limited_by_address_and_in_all() {
        let start = Instant::now();
        let mut limits = Limits::new(100, 1_000, 1_000, 1_500, start);
        let (a, b): (IpAddr, IpAddr) = ("198.51.100.1".parse().unwrap(), "198.51.100.2".parse().unwrap());
        limits.charge(a, 1_000, start).unwrap();
        limits.refund_invalid(a, start);
        assert!(limits.charge(a, 1, start).is_err(), "the address's bytes are spent");
        limits.charge(b, 600, start).expect("the address's own share");
        assert!(limits.charge_total(1_000, start).is_ok(), "the total is charged for records, not for requests");
        assert!(limits.charge_total(501, start).is_err(), "500 of the total is left");
        limits.charge_total(500, start).expect("what is left goes through");
    }

    #[test]
    fn an_ipv6_address_is_limited_with_its_64_and_an_ipv4_one_mapped_into_ipv6_as_itself() {
        let start = Instant::now();
        let mut limits = Limits::new(1, 1_000, 1_000, 1_000_000, start);
        limits.charge("2001:db8:0:1::1".parse().unwrap(), 1, start).unwrap();
        assert!(limits.charge("2001:db8:0:1::2".parse().unwrap(), 1, start).is_err());
        limits.charge("2001:db8:0:2::1".parse().unwrap(), 1, start).expect("another /64");
        // On a dual-stack listener each IPv4 client arrives mapped; two of them are not one client.
        limits.charge("::ffff:192.0.2.1".parse().unwrap(), 1, start).expect("the first IPv4 client");
        limits.charge("::ffff:192.0.2.2".parse().unwrap(), 1, start).expect("the second is another client");
        assert!(limits.charge("192.0.2.1".parse().unwrap(), 1, start).is_err(), "mapped or not, it is one client");
    }

    #[test]
    fn an_address_has_a_few_records_a_minute_that_do_not_verify_counting_those_in_flight() {
        let start = Instant::now();
        let mut limits = Limits::new(100, 1 << 20, 1_000, 1 << 22, start);
        let client: IpAddr = "203.0.113.50".parse().unwrap();
        // Three requests are in flight, none answered yet: a fourth finds the allowance spent.
        for _ in 0..3 {
            limits.charge(client, 1, start).expect("within its share");
        }
        assert!(limits.charge(client, 1, start).is_err(), "the fourth is refused while three wait for their verdicts");
        // A record that verified gives its unit back.
        limits.refund_invalid(client, start);
        limits.charge(client, 1, start).expect("one is free again");
        assert!(limits.charge(client, 1, start).is_err());
        limits.charge(client, 1, at(start, 20)).expect("one more a while later, for records that did not verify");
    }

    #[test]
    fn an_address_opens_a_few_connections_a_minute_and_then_waits() {
        let start = Instant::now();
        let mut limits = Limits::new(10, 1 << 20, 3, 1 << 22, start);
        let client: IpAddr = "203.0.113.60".parse().unwrap();
        for _ in 0..3 {
            limits.charge_connection(client, start).expect("within its three");
        }
        assert_eq!(limits.charge_connection(client, start), Err(20), "a connection refills in 20 seconds");
        limits.charge_connection(client, at(start, 20)).expect("one refilled");
        limits.charge_connection("203.0.113.61".parse().unwrap(), start).expect("another address has its own");
    }

    #[test]
    fn the_table_of_addresses_stays_bounded_and_drops_the_oldest_by_count() {
        let start = Instant::now();
        let mut limits = Limits::new(10, 1_000, 1_000, u64::MAX / 2, start);
        for n in 0..TRACKED as u32 {
            let when = start + Duration::from_micros(u64::from(n));
            limits.charge(IpAddr::V4(std::net::Ipv4Addr::from(n)), 1, when).ok();
        }
        assert_eq!(limits.clients.len(), TRACKED);
        let late = start + Duration::from_secs(1);
        limits.charge(IpAddr::V4(std::net::Ipv4Addr::from(TRACKED as u32 + 1)), 1, late).unwrap();
        assert!(limits.clients.len() <= TRACKED / 2 + 1, "{} left", limits.clients.len());
        assert!(
            limits.clients.contains_key(&IpAddr::V4(std::net::Ipv4Addr::from(TRACKED as u32 - 1))),
            "the newest stay"
        );
        assert!(!limits.clients.contains_key(&IpAddr::V4(std::net::Ipv4Addr::from(0))), "the oldest go");
    }

    #[test]
    fn a_full_table_of_connections_drops_the_addresses_charged_longest_ago() {
        let start = Instant::now();
        let mut limits = Limits::new(10, 1_000, 10, u64::MAX / 2, start);
        let address = |n: u32| IpAddr::V4(std::net::Ipv4Addr::from(n));
        for n in 0..TRACKED as u32 {
            limits.charge_connection(address(n), start + Duration::from_micros(u64::from(n))).unwrap();
        }
        limits.charge_connection(address(0), start + Duration::from_micros(TRACKED as u64)).unwrap();
        limits.charge_connection(address(TRACKED as u32 + 1), start + Duration::from_secs(1)).unwrap();
        assert!(limits.clients.contains_key(&address(0)), "the address that connected again stays");
        assert!(!limits.clients.contains_key(&address(1)), "the address charged longest ago goes");
    }

    #[test]
    fn a_window_counts_units_over_the_last_minute() {
        let start = Instant::now();
        let mut window = Window::new(4);
        assert!(window.take(start, 3));
        assert!(!window.take(at(start, 2), 2), "two more would pass four");
        assert!(window.take(at(start, 2), 1));
        assert!(window.take(at(start, 61), 3), "the first three have left the minute");
    }
}
