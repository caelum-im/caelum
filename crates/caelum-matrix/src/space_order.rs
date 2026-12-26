// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The order of the rooms in a space: each has a text to sort by, `order`
//! in its `m.space.child`, and those without one come last.

use std::cmp::Ordering;

/// The longest order the specification allows.
const MAX: usize = 50;

/// Digits stand for the characters an order may hold, space to tilde, with
/// 0 for the end of the text and [`BEYOND`] past them all.
const BEYOND: u8 = 96;

/// A room as its space lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub room: String,
    pub order: Option<String>,
    /// When it was listed.
    pub since: u64,
}

/// Whether an order counts, by the specification.
pub fn valid(order: &str) -> bool {
    order.len() <= MAX && order.bytes().all(|c| (b' '..=b'~').contains(&c))
}

/// Sorts rooms the way every client shows them.
pub fn sort(entries: &mut [Entry]) {
    entries.sort_by(|a, b| {
        match (&a.order, &b.order) {
            (Some(a), Some(b)) => a.cmp(b),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => a.since.cmp(&b.since),
        }
        .then_with(|| a.room.cmp(&b.room))
    });
}

/// The orders to set so that `room` comes right after `after`, or first.
/// Leaves every other room where it is, and changes as few as it can.
/// `None` if the space does not list them.
pub fn place(
    mut entries: Vec<Entry>,
    room: &str,
    after: Option<&str>,
) -> Option<Vec<(String, String)>> {
    if after == Some(room) {
        return Some(Vec::new());
    }
    sort(&mut entries);
    let before: Vec<String> = entries.iter().map(|e| e.room.clone()).collect();
    let moved = entries.remove(entries.iter().position(|e| e.room == room)?);
    let to = match after {
        Some(after) => entries.iter().position(|e| e.room == after)? + 1,
        None => 0,
    };
    entries.insert(to, moved);
    if entries.iter().map(|e| &e.room).eq(&before) {
        return Some(Vec::new());
    }

    // The rooms ahead of it need an order too, as one with an order comes
    // before all without.
    let first = entries[..to]
        .iter()
        .position(|e| e.order.is_none())
        .unwrap_or(to);
    let low = first
        .checked_sub(1)
        .and_then(|ix| entries[ix].order.as_deref());
    let high = entries.get(to + 1).and_then(|e| e.order.as_deref());
    let (from, orders) = match spread(low, high, to + 1 - first) {
        Some(orders) => (first, orders),
        // No room between its neighbours: all get a new one.
        None => (0, spread(None, None, entries.len())?),
    };
    Some(
        entries[from..]
            .iter()
            .zip(orders)
            .filter(|(entry, order)| entry.order.as_ref() != Some(order))
            .map(|(entry, order)| (entry.room.clone(), order))
            .collect(),
    )
}

/// `count` orders, each above the last, between `low` and `high`.
fn spread(low: Option<&str>, high: Option<&str>, count: usize) -> Option<Vec<String>> {
    if count == 0 {
        return Some(Vec::new());
    }
    let middle = between(low, high)?;
    let ahead = (count - 1) / 2;
    let mut orders = spread(low, Some(&middle), ahead)?;
    let behind = spread(Some(&middle), high, count - 1 - ahead)?;
    orders.push(middle);
    orders.extend(behind);
    Some(orders)
}

/// An order between two others, about halfway, if one fits.
fn between(low: Option<&str>, high: Option<&str>) -> Option<String> {
    let digit = |text: &str, ix: usize| text.as_bytes().get(ix).map_or(0, |c| c - b' ' + 1);
    let low = low.unwrap_or_default();
    // Once the text is below `high`, it no longer limits it.
    let mut high = high;
    let mut text = String::new();
    // Past the end of `low`, anything longer is above it.
    while text.len() < MAX {
        let ix = text.len();
        let from = digit(low, ix);
        let to = high.map_or(BEYOND, |high| digit(high, ix));
        let next = match to.checked_sub(from)? {
            0 if from == 0 => return None,
            0 => from,
            1 if from == 0 => to,
            1 => {
                high = None;
                from
            }
            // Nothing fits below a text that ends in the lowest character,
            // so none is made to.
            2 | 3 if from == 0 => {
                high = None;
                1
            }
            _ => {
                text.push((b' ' + (from + to) / 2 - 1) as char);
                return Some(text);
            }
        };
        text.push((b' ' + next - 1) as char);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(room: &str, order: Option<&str>, since: u64) -> Entry {
        Entry {
            room: room.into(),
            order: order.map(Into::into),
            since,
        }
    }

    fn rooms(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.room.as_str()).collect()
    }

    /// Moves a room as the space's other members then see it.
    fn moved(entries: &mut [Entry], room: &str, after: Option<&str>) -> usize {
        let changes = place(entries.to_vec(), room, after).unwrap();
        for (room, order) in &changes {
            assert!(valid(order), "{order:?}");
            let entry = entries.iter_mut().find(|e| e.room == *room).unwrap();
            entry.order = Some(order.clone());
        }
        sort(entries);
        changes.len()
    }

    #[test]
    fn rooms_without_an_order_come_last_by_age() {
        let mut entries = [
            entry("c", None, 1),
            entry("b", None, 1),
            entry("d", None, 0),
            entry("a", Some("z"), 9),
            entry("e", Some("B"), 9),
        ];
        sort(&mut entries);
        assert_eq!(rooms(&entries), ["e", "a", "d", "b", "c"]);
    }

    #[test]
    fn a_move_changes_as_few_rooms_as_it_can() {
        let mut entries: Vec<_> = ["a", "b", "c", "d", "e"]
            .iter()
            .enumerate()
            .map(|(ix, room)| entry(room, None, ix as u64))
            .collect();
        // To the top: only the room itself needs an order.
        assert_eq!(moved(&mut entries, "d", None), 1);
        assert_eq!(rooms(&entries), ["d", "a", "b", "c", "e"]);
        // Further down, those ahead without one need theirs.
        assert_eq!(moved(&mut entries, "a", Some("b")), 2);
        assert_eq!(rooms(&entries), ["d", "b", "a", "c", "e"]);
        assert_eq!(moved(&mut entries, "a", Some("d")), 1);
        assert_eq!(rooms(&entries), ["d", "a", "b", "c", "e"]);
        // Where it already is, nothing changes.
        assert_eq!(moved(&mut entries, "a", Some("d")), 0);
        assert_eq!(moved(&mut entries, "a", Some("a")), 0);
        assert_eq!(place(entries.clone(), "x", None), None);
        assert_eq!(place(entries, "a", Some("x")), None);
    }

    #[test]
    fn rooms_move_past_equal_and_crowded_orders() {
        let mut entries = vec![
            entry("a", Some("x"), 0),
            entry("b", Some("x"), 0),
            entry("c", Some("x "), 0),
            entry("d", None, 0),
        ];
        moved(&mut entries, "d", Some("a"));
        assert_eq!(rooms(&entries), ["a", "d", "b", "c"]);
        moved(&mut entries, "c", None);
        assert_eq!(rooms(&entries), ["c", "a", "d", "b"]);
        // Swapping the first two for ever stays within the limits.
        for _ in 0..500 {
            let second = entries[1].room.clone();
            moved(&mut entries, &second, None);
            assert_eq!(entries[0].room, second);
        }
        for _ in 0..500 {
            let (first, last) = (entries[0].room.clone(), entries[3].room.clone());
            moved(&mut entries, &first, Some(&last));
            assert_eq!(entries[3].room, first);
        }
    }

    #[test]
    fn orders_fit_between_others() {
        for (low, high) in [
            (None, None),
            (None, Some("!")),
            (Some("a"), Some("b")),
            (Some("a"), Some("a!")),
            (Some("~~"), None),
            (Some("a~"), Some("b")),
            (Some("ab"), Some("b ")),
        ] {
            let order = between(low, high).unwrap();
            assert!(valid(&order));
            assert!(low.is_none_or(|low| *low < *order), "{low:?} {order:?}");
            assert!(high.is_none_or(|high| *order < *high), "{order:?} {high:?}");
        }
        assert_eq!(between(Some("a"), Some("a")), None);
        assert_eq!(between(Some("a"), Some("a ")), None);
        assert_eq!(between(None, Some("")), None);
        let many = spread(None, None, 1000).unwrap();
        assert!(many.is_sorted_by(|a, b| a < b));
        assert!(many.iter().all(|o| o.len() < 4));
    }
}
