//! The key of each call, the same each time the same run is started.
//!
//! What was counted is in the hook's state, so it survives a new instance:
//!
//! - `model`: the model positions used up, `{"through": 7, "beyond": [9]}`
//!   for 1 to 7 and 9. `beyond` holds only positions used while an earlier
//!   one was still in flight, so the value stays small.
//! - `tool-ids.<xx>`: the calls made with each tool call id, as
//!   `{"service": "l0Vd…", "ids": {"call_0": ["q83v…", null]}}`: the first is
//!   `call_0`, the second `call_0#2`. Each has the digest of the result the
//!   service has for it, or `null` when it has none. `service` is the
//!   [tag](crate::service::Service::tag) of that service: another one, as
//!   when a session is resumed with another `url` or `token`, has none of
//!   the results, so only the counts hold for it. Ids are spread over 256
//!   keys by the first byte of their SHA-256, so a call rewrites only a
//!   small part of them in a long run. It is written once for each call,
//!   when the call is over.

use std::cell::RefCell;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const USED: aw::State<Used> = aw::State::new("model");

/// The model positions used up.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct Used {
    /// Every position up to this one.
    through: u64,
    /// The positions after it.
    beyond: BTreeSet<u64>,
}

impl Used {
    /// The lowest position that is neither used nor in `in_flight`.
    fn free(&self, in_flight: &BTreeSet<u64>) -> u64 {
        let mut position = self.through.saturating_add(1);
        while self.beyond.contains(&position) || in_flight.contains(&position) {
            position = position.saturating_add(1);
        }
        position
    }

    fn mark(&mut self, position: u64) {
        if position > self.through {
            self.beyond.insert(position);
        }
        while self.beyond.remove(&self.through.saturating_add(1)) {
            self.through += 1;
        }
    }
}

/// Gives out model positions, each to one call at a time.
#[derive(Clone, Default)]
pub(crate) struct Positions {
    in_flight: Rc<RefCell<BTreeSet<u64>>>,
}

/// A position a call in flight holds. Dropping it gives it back, for the
/// next attempt, unless it was [used](Position::used).
pub(crate) struct Position {
    number: u64,
    in_flight: Rc<RefCell<BTreeSet<u64>>>,
}

impl Positions {
    /// The lowest free position.
    pub(crate) fn take(&self) -> aw::Result<Position> {
        Ok(self.lowest(&USED.get()?.unwrap_or_default()))
    }

    fn lowest(&self, used: &Used) -> Position {
        let mut in_flight = self.in_flight.borrow_mut();
        let number = used.free(&in_flight);
        in_flight.insert(number);
        Position {
            number,
            in_flight: Rc::clone(&self.in_flight),
        }
    }
}

impl Position {
    pub(crate) fn key(&self) -> String {
        format!("model/{}", self.number)
    }

    /// Notes that the position's completion is replayed, or may be stored
    /// from now on.
    pub(crate) fn used(self) -> aw::Result<()> {
        USED.update(|used| used.mark(self.number))
    }
}

impl Drop for Position {
    fn drop(&mut self) {
        self.in_flight.borrow_mut().remove(&self.number);
    }
}

/// The calls made with the ids of one shard, each with the digest of its
/// stored result.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct Calls {
    /// The tag of the service that has the results.
    service: String,
    ids: BTreeMap<String, Vec<Option<String>>>,
}

impl Calls {
    fn made(&self, id: &str) -> usize {
        self.ids.get(id).map_or(0, Vec::len)
    }

    /// Notes that the `number`th call with `id` is over, and what `service`
    /// has for it. One before it may still run.
    fn note(&mut self, service: &str, id: &str, number: usize, digest: Option<String>) {
        if self.service != service {
            self.service = service.to_string();
            self.ids.values_mut().flatten().for_each(|digest| *digest = None);
        }
        let calls = self.ids.entry(id.to_string()).or_default();
        if calls.len() < number {
            calls.resize(number, None);
        }
        if let Some(call) = number.checked_sub(1).and_then(|at| calls.get_mut(at)) {
            *call = digest;
        }
    }

    /// The key of the first call with `id` for which `service` has a result
    /// with `digest`: always the same one, however many follow.
    fn stored(&self, service: &str, id: &str, digest: &str) -> Option<String> {
        if self.service != service {
            return None;
        }
        let mut digests = self.ids.get(id)?.iter();
        let at = digests.position(|stored| stored.as_deref() == Some(digest))?;
        Some(nth(id, at.saturating_add(1)))
    }
}

/// Gives each tool call its number among those with the same id.
#[derive(Clone)]
pub(crate) struct Ids {
    /// The tag of the service.
    service: Rc<str>,
    in_flight: Rc<RefCell<BTreeSet<(String, usize)>>>,
}

/// The number of a tool call that is not over. Dropping it says that the
/// call is over and the service has no result for it.
pub(crate) struct Numbered {
    service: Rc<str>,
    id: String,
    number: usize,
    noted: bool,
    in_flight: Rc<RefCell<BTreeSet<(String, usize)>>>,
}

impl Ids {
    /// The calls whose results the service with this tag gets.
    pub(crate) fn new(service: &str) -> Self {
        Self {
            service: service.into(),
            in_flight: Rc::default(),
        }
    }

    /// The results that service has.
    pub(crate) fn results(&self) -> Results {
        Results {
            service: Rc::clone(&self.service),
            read: BTreeMap::new(),
        }
    }

    /// The number of the next call with `id`.
    pub(crate) fn next(&self, id: &str) -> aw::Result<Numbered> {
        Ok(self.after(id, calls(shard(id)).get()?.unwrap_or_default().made(id)))
    }

    /// The number after the `made` calls that are over and those in flight.
    fn after(&self, id: &str, made: usize) -> Numbered {
        let mut in_flight = self.in_flight.borrow_mut();
        let same = in_flight.iter().filter(|(other, _)| other == id);
        let last = same.map(|(_, number)| *number).max().unwrap_or_default();
        let number = made.max(last).saturating_add(1);
        in_flight.insert((id.to_string(), number));
        Numbered {
            service: Rc::clone(&self.service),
            id: id.to_string(),
            number,
            noted: false,
            in_flight: Rc::clone(&self.in_flight),
        }
    }
}

impl Numbered {
    pub(crate) fn key(&self) -> String {
        nth(&self.id, self.number)
    }

    /// Notes that the call is over, and the digest of the result the service
    /// has for it.
    pub(crate) fn over(mut self, digest: Option<String>) -> aw::Result<()> {
        self.note(digest)
    }

    fn note(&mut self, digest: Option<String>) -> aw::Result<()> {
        self.noted = true;
        calls(shard(&self.id)).update(|calls| calls.note(&self.service, &self.id, self.number, digest))
    }
}

impl Drop for Numbered {
    fn drop(&mut self) {
        if !self.noted
            && let Err(error) = self.note(None)
        {
            aw::log!(warn, "could not note that a tool call is over: {error}");
        }
        self.in_flight.borrow_mut().remove(&(self.id.clone(), self.number));
    }
}

/// Which results the service has, read once for each part of the state.
pub(crate) struct Results {
    service: Rc<str>,
    read: BTreeMap<String, Calls>,
}

impl Results {
    /// The key of the call with `id` whose stored result has `digest`.
    pub(crate) fn key(&mut self, id: &str, digest: &str) -> aw::Result<Option<String>> {
        let calls = match self.read.entry(shard(id)) {
            Entry::Occupied(read) => read.into_mut(),
            Entry::Vacant(unread) => {
                let read = calls(unread.key().clone()).get()?.unwrap_or_default();
                unread.insert(read)
            }
        };
        Ok(calls.stored(&self.service, id, digest))
    }
}

fn calls(shard: String) -> aw::State<Calls> {
    aw::State::with_key(shard)
}

fn nth(id: &str, seen: usize) -> String {
    if seen < 2 {
        id.to_string()
    } else {
        format!("{id}#{seen}")
    }
}

/// The state key that has the calls with `id`.
fn shard(id: &str) -> String {
    let first = Sha256::digest(id.as_bytes()).first().copied().unwrap_or_default();
    format!("tool-ids.{first:02x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbers(positions: &[&Position]) -> Vec<u64> {
        positions.iter().map(|position| position.number).collect()
    }

    #[test]
    fn a_position_is_given_out_again_until_it_is_used() {
        let positions = Positions::default();
        let mut used = Used::default();
        let first = positions.lowest(&used);
        assert_eq!(first.key(), "model/1");
        drop(first);
        assert_eq!(
            positions.lowest(&used).number,
            1,
            "it failed, so the next attempt has it"
        );
        used.mark(1);
        assert_eq!(positions.lowest(&used).number, 2);
    }

    #[test]
    fn calls_in_flight_at_once_have_their_own_positions() {
        let positions = Positions::default();
        let mut used = Used::default();
        let (one, two, three) = (
            positions.lowest(&used),
            positions.lowest(&used),
            positions.lowest(&used),
        );
        assert_eq!(numbers(&[&one, &two, &three]), [1, 2, 3]);
        used.mark(two.number);
        drop(two);
        assert_eq!(
            used,
            Used {
                through: 0,
                beyond: BTreeSet::from([2])
            }
        );
        drop(one);
        let (again, after) = (positions.lowest(&used), positions.lowest(&used));
        assert_eq!(numbers(&[&again, &after]), [1, 4]);
        used.mark(1);
        used.mark(3);
        assert_eq!(
            used,
            Used {
                through: 3,
                beyond: BTreeSet::new()
            }
        );
    }

    #[test]
    fn marking_a_position_twice_changes_nothing() {
        let mut used = Used::default();
        used.mark(1);
        used.mark(1);
        assert_eq!(
            used,
            Used {
                through: 1,
                beyond: BTreeSet::new()
            }
        );
        assert_eq!(serde_json::to_string(&used).unwrap(), r#"{"through":1,"beyond":[]}"#);
    }

    #[test]
    fn a_repeated_id_is_numbered_from_its_second_call() {
        assert_eq!(
            [1, 2, 3].map(|seen| nth("call_0", seen)),
            ["call_0", "call_0#2", "call_0#3"]
        );
    }

    #[test]
    fn calls_with_one_id_at_once_have_their_own_numbers() {
        let ids = Ids::new("s");
        // At last `a#4` has ended before the two that began earlier.
        let mut numbered = [("a", 1), ("a", 1), ("b", 0), ("a", 4)].map(|(id, made)| ids.after(id, made));
        assert_eq!(numbered.each_ref().map(Numbered::key), ["a#2", "a#3", "b", "a#5"]);
        // There is no state to write to here.
        numbered.iter_mut().for_each(|numbered| numbered.noted = true);
    }

    #[test]
    fn a_stored_result_is_found_by_its_digest() {
        let mut calls = Calls::default();
        calls.note("s", "a", 3, Some("x".into()));
        calls.note("s", "a", 1, Some("y".into()));
        calls.note("s", "a", 4, Some("y".into()));
        calls.note("s", "b", 1, None);
        assert_eq!((calls.made("a"), calls.made("b"), calls.made("c")), (4, 1, 0));
        assert_eq!(
            serde_json::to_string(&calls).unwrap(),
            r#"{"service":"s","ids":{"a":["y",null,"x","y"],"b":[null]}}"#
        );
        assert_eq!(calls.stored("s", "a", "x").as_deref(), Some("a#3"));
        assert_eq!(calls.stored("s", "a", "y").as_deref(), Some("a"), "the first of two");
        for (id, digest) in [("a", "z"), ("b", "x"), ("c", "x")] {
            assert_eq!(calls.stored("s", id, digest), None);
        }
    }

    #[test]
    fn another_service_has_no_result_but_the_numbers_go_on() {
        let mut calls = Calls::default();
        calls.note("one", "a", 1, Some("x".into()));
        calls.note("one", "b", 1, Some("x".into()));
        assert_eq!(calls.stored("two", "a", "x"), None);
        assert_eq!(calls.made("a"), 1);
        calls.note("two", "a", 2, Some("x".into()));
        assert_eq!(calls.stored("two", "a", "x").as_deref(), Some("a#2"));
        assert_eq!(calls.stored("two", "b", "x"), None);
        assert_eq!(calls.stored("one", "a", "x"), None);
        assert_eq!((calls.made("a"), calls.made("b")), (2, 1));
    }

    #[test]
    fn ids_are_spread_over_valid_state_keys() {
        assert_eq!(shard("call_0"), shard("call_0"));
        let shards: BTreeSet<_> = (0..4000).map(|n| shard(&format!("toolu/{n} ✓"))).collect();
        assert_eq!(shards.len(), 256);
        assert!(shards.iter().all(|key| key.len() == "tool-ids.00".len()));
    }
}
