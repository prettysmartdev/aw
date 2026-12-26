//! The key of each call, the same each time the same run is started.
//!
//! What was counted is in the hook's state, so it survives a new instance:
//!
//! - `model`: the model positions used up, `{"through": 7, "beyond": [9]}`
//!   for 1 to 7 and 9. `beyond` holds only positions used while an earlier
//!   one was still in flight, so the value stays small.
//! - `tool-ids.<xx>`: how often each tool call id was seen, as a JSON
//!   object. Ids are spread over 256 keys by the first byte of their
//!   SHA-256, so a call rewrites only a small part of them in a long run.

use std::cell::RefCell;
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

/// The key of a call with the id `id`, which counts as seen from now on.
pub(crate) fn tool(id: &str) -> aw::Result<String> {
    let mut seen = 0;
    aw::State::<BTreeMap<String, u64>>::with_key(shard(id)).update(|ids| {
        let count = ids.entry(id.to_string()).or_default();
        *count = count.saturating_add(1);
        seen = *count;
    })?;
    Ok(nth(id, seen))
}

fn nth(id: &str, seen: u64) -> String {
    if seen < 2 {
        id.to_string()
    } else {
        format!("{id}#{seen}")
    }
}

/// The state key that counts `id`.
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
    fn ids_are_spread_over_valid_state_keys() {
        assert_eq!(shard("call_0"), shard("call_0"));
        let shards: BTreeSet<_> = (0..4000).map(|n| shard(&format!("toolu/{n} ✓"))).collect();
        assert_eq!(shards.len(), 256);
        assert!(shards.iter().all(|key| key.len() == "tool-ids.00".len()));
    }
}
