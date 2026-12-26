// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Mentioning people in a group chat: Explicit Mentions (XEP-0513), which
//! name an occupant by the id the room gives them (XEP-0421), and before
//! it References (XEP-0372), which name an address.
//!
//! A message that says whom it mentions is taken at its word. One that does
//! not mentions whoever's nickname is in its text, as most clients go by.

use std::collections::HashMap;

use caelum_core::Member;
use tokio_xmpp::jid::{BareJid, FullJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;

pub const NS_MENTIONS: &str = "urn:xmpp:mentions:0";
/// Mentioning everyone in the room.
pub const NS_MENTIONS_CHANNEL: &str = "urn:xmpp:mentions:0#channel";
/// Mentioning an occupant by their id.
const OCCUPANT: &str = "urn:xmpp:mentions:0#occupant";
/// Message Markup (XEP-0394), which carries explicit mentions.
pub const NS_MARKUP: &str = "urn:xmpp:markup:0";
/// References (XEP-0372).
pub const NS_REFERENCE: &str = "urn:xmpp:reference:0";

/// Whom a message mentions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// The occupant with this id.
    Occupant(String),
    /// This address: a person's, or an occupant's in the room.
    Address(Jid),
    /// Everyone, or with `active`, everyone using their client right now.
    Everyone { active: bool },
}

/// Whom a message says it mentions; empty when it does not say.
pub fn targets(payloads: &[Element]) -> Vec<Target> {
    let mut found = Vec::new();
    for payload in payloads {
        if payload.is("markup", NS_MARKUP) {
            for mention in payload
                .children()
                .filter(|c| c.name() == "span")
                .flat_map(|span| span.children())
                .filter(|c| c.is("mention", NS_MENTIONS))
            {
                match (mention.attr("type"), mention.attr("target")) {
                    (Some(OCCUPANT), Some(id)) => found.push(Target::Occupant(id.to_owned())),
                    (Some(NS_MENTIONS_CHANNEL), _) => found.push(Target::Everyone {
                        active: matches!(mention.attr("active"), Some("true" | "1")),
                    }),
                    _ => {}
                }
            }
        } else if payload.is("reference", NS_REFERENCE)
            && payload.attr("type") == Some("mention")
            && let Some(address) = payload.attr("uri").and_then(address)
        {
            found.push(Target::Address(address));
        }
    }
    found
}

/// The address an `xmpp:` URI names.
fn address(uri: &str) -> Option<Jid> {
    let path = uri.strip_prefix("xmpp:")?;
    let path = path.split(['?', '#']).next()?;
    Jid::new(&crate::parse::percent_decode(path)).ok()
}

/// The user, as mentions in a room may name them.
pub struct Mentioned<'a> {
    pub own: &'a BareJid,
    pub room: &'a BareJid,
    pub nick: &'a str,
    pub occupant_id: Option<&'a str>,
    /// Whoever sent the message may call everyone in the room.
    pub by_all: bool,
    /// The user has the app open.
    pub active: bool,
}

impl Mentioned<'_> {
    /// Whether one of `targets` is the user.
    pub fn is_among(&self, targets: &[Target]) -> bool {
        targets.iter().any(|target| match target {
            Target::Occupant(id) => self.occupant_id == Some(id),
            Target::Everyone { active } => self.by_all && (self.active || !active),
            Target::Address(jid) => {
                let bare = jid.to_bare();
                bare == *self.own
                    || (bare == *self.room && jid.resource().map(|r| r.as_str()) == Some(self.nick))
            }
        })
    }
}

/// The elements that say `body` mentions `members` of a room, whose
/// occupants' ids are `ids` by nickname. Only names still in `body`, from
/// the character `from` on, are mentioned.
pub fn elements(
    body: &str,
    from: usize,
    members: &[Member],
    ids: &HashMap<String, String>,
) -> Vec<Element> {
    let start = body
        .char_indices()
        .nth(from)
        .map_or(body.len(), |(at, _)| at);
    let mut spans = Vec::new();
    let mut references = Vec::new();
    for member in members {
        let Some(at) = body[start..].find(&member.name).map(|at| start + at) else {
            continue;
        };
        let begin = body[..at].chars().count();
        let end = begin + member.name.chars().count();
        let mention = Element::builder("mention", NS_MENTIONS);
        let mention = if member.is_everyone() {
            mention.attr(xml_ncname!("type").into(), NS_MENTIONS_CHANNEL)
        } else {
            let Ok(occupant) = FullJid::new(&member.id) else {
                continue;
            };
            references.push(
                Element::builder("reference", NS_REFERENCE)
                    .attr(xml_ncname!("type").into(), "mention")
                    .attr(xml_ncname!("begin").into(), begin.to_string())
                    .attr(xml_ncname!("end").into(), end.to_string())
                    .attr(xml_ncname!("uri").into(), uri(&occupant))
                    .build(),
            );
            // Without an id for them, the reference has to do.
            let Some(id) = ids.get(occupant.resource().as_str()) else {
                continue;
            };
            mention
                .attr(xml_ncname!("type").into(), OCCUPANT)
                .attr(xml_ncname!("target").into(), id.as_str())
        };
        spans.push(
            Element::builder("span", NS_MARKUP)
                .attr(xml_ncname!("start").into(), begin.to_string())
                .attr(xml_ncname!("end").into(), end.to_string())
                .append(mention.build())
                .build(),
        );
    }
    let markup = (!spans.is_empty()).then(|| {
        Element::builder("markup", NS_MARKUP)
            .append_all(spans)
            .build()
    });
    markup.into_iter().chain(references).collect()
}

/// An occupant's address as an `xmpp:` URI (RFC 5122).
fn uri(occupant: &FullJid) -> String {
    let mut uri = format!("xmpp:{}/", occupant.to_bare());
    for byte in occupant.resource().as_str().bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

/// Whether an element says whom a message mentions. Encrypted messages keep
/// these inside, where the server does not see them.
pub fn is_mention(element: &Element) -> bool {
    element.is("markup", NS_MARKUP) || element.is("reference", NS_REFERENCE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bare(jid: &str) -> BareJid {
        BareJid::new(jid).unwrap()
    }

    const ROOM: &str = "room@muc.example.org";

    fn mentions_me(targets: &[Target], by_all: bool) -> bool {
        Mentioned {
            own: &bare("me@example.org"),
            room: &bare(ROOM),
            nick: "Zoë M",
            occupant_id: Some("occ-me"),
            by_all,
            active: false,
        }
        .is_among(targets)
    }

    #[test]
    fn sent_mentions_are_read_back() {
        let members = [
            Member::new(format!("{ROOM}/Zoë M"), "Zoë M"),
            Member::new(format!("{ROOM}/bo"), "bo"),
            Member::new(format!("{ROOM}/gone"), "gone"),
        ];
        let ids = HashMap::from([("Zoë M".to_owned(), "occ-me".to_owned())]);
        let sent = elements("> Zoë M\né Zoë M, bo", 8, &members, &ids);
        assert_eq!(sent.len(), 3);
        let span = sent[0].children().next().unwrap();
        assert_eq!(
            (span.attr("start"), span.attr("end")),
            (Some("10"), Some("15"))
        );
        assert_eq!(
            sent[1].attr("uri"),
            Some("xmpp:room@muc.example.org/Zo%C3%AB%20M")
        );
        // One by id and one by address each name the user.
        assert!(mentions_me(&targets(&sent[..1]), false));
        assert!(mentions_me(&targets(&sent[1..2]), false));
        assert!(!mentions_me(&targets(&sent[2..]), false));
    }

    #[test]
    fn everyone_is_mentioned_only_by_those_who_may() {
        let sent = elements("@room lunch", 0, &[Member::everyone()], &HashMap::new());
        let all = targets(&sent);
        assert_eq!(all, [Target::Everyone { active: false }]);
        assert!(mentions_me(&all, true));
        assert!(!mentions_me(&all, false));
        // "@here" is not for someone who is away.
        assert!(!mentions_me(&[Target::Everyone { active: true }], true));
    }

    #[test]
    fn addresses_name_people_and_occupants() {
        let reference = |uri: &str| -> Vec<Target> {
            let element: Element = format!(
                "<reference xmlns='urn:xmpp:reference:0' type='mention' begin='0' end='2' uri='{uri}'/>"
            )
            .parse()
            .unwrap();
            targets(&[element])
        };
        assert!(mentions_me(&reference("xmpp:me@example.org"), false));
        assert!(!mentions_me(&reference("xmpp:bo@example.org"), false));
        assert!(!mentions_me(&reference("xmpp:room@muc.example.org"), false));
        assert!(reference("https://example.org").is_empty());
    }
}
