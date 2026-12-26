// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Mentioning group chat members from the composer: spotting the "@name"
//! being typed, and keeping only the mentions the sent text still has.

use std::ops::Range;

use caelum_core::Member;

/// The longest name typed after "@" that still counts as looking someone up.
const LONGEST: usize = 32;

/// The "@name" being typed at `cursor` (a byte offset into `text`): an "@"
/// at the start or after whitespace, then no whitespace up to the cursor.
/// Returns its byte range, "@" included, and what follows the "@".
pub fn query_at(text: &str, cursor: usize) -> Option<(Range<usize>, String)> {
    let before = text.get(..cursor)?;
    let at = before.rfind('@')?;
    let query = &before[at + 1..];
    if query.chars().any(char::is_whitespace) || query.chars().count() > LONGEST {
        return None;
    }
    // Not an address such as ann@example.org.
    if before[..at]
        .chars()
        .next_back()
        .is_some_and(|c| !c.is_whitespace())
    {
        return None;
    }
    Some((at..cursor, query.to_owned()))
}

/// The members picked while writing `body` whose name it still contains,
/// each once.
pub fn still_mentioned(body: &str, picked: &[Member]) -> Vec<Member> {
    let mut kept: Vec<Member> = Vec::new();
    for member in picked {
        if body.contains(&member.name) && !kept.iter().any(|m| m.id == member.id) {
            kept.push(member.clone());
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_being_typed_after_an_at_sign_is_found() {
        assert_eq!(query_at("@", 1), Some((0..1, String::new())));
        assert_eq!(query_at("hi @an", 6), Some((3..6, "an".into())));
        assert_eq!(query_at("hi @an there", 6), Some((3..6, "an".into())));
        assert_eq!(query_at("ok\n@Zoë", 8), Some((3..8, "Zoë".into())));
        // Past a space, the name is finished.
        assert_eq!(query_at("@ann hi", 7), None);
        // An address, not a mention.
        assert_eq!(query_at("ann@example", 11), None);
        assert_eq!(query_at("no at sign", 5), None);
        // A cursor inside a character is no position at all.
        assert_eq!(query_at("@ë", 2), None);
    }

    #[test]
    fn only_names_left_in_the_text_stay_mentioned() {
        let member = |id: &str, name: &str| Member::new(id, name);
        let ann = member("@ann:example.org", "Ann");
        let bob = member("@bob:example.org", "Bob");
        let kept = still_mentioned("Ann, see this", &[ann.clone(), bob, ann.clone()]);
        assert_eq!(kept, [ann]);
    }
}
