// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Messages encrypted in a way Vireo does not know. Their senders say which
//! (Explicit Message Encryption, XEP-0380), or the message shows it, so that
//! Vireo can name it, rather than show what the sender's client wrote for
//! those who cannot decrypt, or nothing.

use tokio_xmpp::minidom::Element;
use tokio_xmpp::parsers::message::Message as XmppMessage;

const NS_EME: &str = "urn:xmpp:eme:0";
const NS_OTR: &str = "urn:xmpp:otr:0";
/// OpenPGP as clients first used it (XEP-0027).
const NS_PGP: &str = "jabber:x:encrypted";
/// OpenPGP for XMPP (XEP-0373).
const NS_OX: &str = "urn:xmpp:openpgp:0";
/// A draft of OMEMO 2 that no longer goes with it.
const NS_OMEMO_1: &str = "urn:xmpp:omemo:1";
/// The longest name of an encryption shown, in characters.
const MAX_NAME: usize = 40;

/// What to call an encryption by its namespace, whatever the sender calls
/// it (XEP-0380 §3).
fn known_name(namespace: &str) -> Option<&'static str> {
    Some(match namespace {
        NS_OTR => "OTR",
        NS_PGP | NS_OX => "OpenPGP",
        NS_OMEMO_1 => "an old version of OMEMO",
        _ => return None,
    })
}

/// The name a sender gives, made fit to show.
fn given_name(name: &str) -> Option<String> {
    let name: String = name
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '.' | '/' | '+' | '_'))
        .take(MAX_NAME)
        .collect();
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// Whether a body is a message encrypted with OTR (its data messages, of
/// versions 2 and 3), which has no element of its own.
fn is_otr(body: &str) -> bool {
    body.starts_with("?OTR:AAID") || body.starts_with("?OTR:AAMD")
}

/// Says how `message` is encrypted, if in a way Vireo does not know. For
/// one without an OMEMO element Vireo reads.
pub fn note(message: &XmppMessage) -> Option<String> {
    let marker = message
        .payloads
        .iter()
        .find(|p| p.is("encryption", NS_EME))
        .and_then(|p| Some((p.attr("namespace")?, p.attr("name"))));
    let carried = |p: &Element| {
        (p.is("x", NS_PGP) || p.is("openpgp", NS_OX) || p.is("encrypted", NS_OMEMO_1))
            .then(|| p.ns())
    };
    let name = match marker {
        // Marked, but nothing encrypted came with it: the body is all there
        // is.
        Some((caelum_omemo::xml::NS | caelum_omemo::xml::NS_2, _)) => return None,
        Some((namespace, given)) => known_name(namespace)
            .map(str::to_owned)
            .or_else(|| given.and_then(given_name)),
        None => {
            let namespace = message.payloads.iter().find_map(carried).or_else(|| {
                message
                    .bodies
                    .values()
                    .any(|body| is_otr(body))
                    .then(|| NS_OTR.to_owned())
            })?;
            known_name(&namespace).map(str::to_owned)
        }
    };
    Some(match name {
        Some(name) => format!("Encrypted with {name}, which Vireo cannot read."),
        None => "Encrypted in a way that Vireo cannot read.".to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(content: &str) -> Option<String> {
        let xml = format!("<message xmlns='jabber:client' type='chat'>{content}</message>");
        note(&XmppMessage::try_from(xml.parse::<Element>().unwrap()).unwrap())
    }

    fn marked(attributes: &str) -> Option<String> {
        of(&format!(
            "<body>This message is encrypted.</body><encryption xmlns='urn:xmpp:eme:0' {attributes}/>"
        ))
    }

    #[test]
    fn the_marker_names_the_encryption() {
        let openpgp = Some("Encrypted with OpenPGP, which Vireo cannot read.".to_owned());
        assert_eq!(marked("namespace='jabber:x:encrypted'"), openpgp);
        // The sender does not choose what a known one is called.
        assert_eq!(
            marked("namespace='urn:xmpp:openpgp:0' name='nothing at all'"),
            openpgp
        );
        assert_eq!(
            marked("namespace='urn:example:rot13' name='ROT&#10;13&lt;&gt;'").as_deref(),
            Some("Encrypted with ROT13, which Vireo cannot read.")
        );
        assert_eq!(
            marked("namespace='urn:example:rot13'").as_deref(),
            Some("Encrypted in a way that Vireo cannot read.")
        );
    }

    #[test]
    fn unmarked_messages_show_what_they_carry() {
        assert_eq!(
            of("<body>Encrypted.</body><x xmlns='jabber:x:encrypted'>hQE</x>").as_deref(),
            Some("Encrypted with OpenPGP, which Vireo cannot read.")
        );
        assert_eq!(
            of("<body>?OTR:AAMDabcd.</body>").as_deref(),
            Some("Encrypted with OTR, which Vireo cannot read.")
        );
    }

    #[test]
    fn other_messages_are_left_alone() {
        assert_eq!(of("<body>What is ?OTR:AAMD</body>"), None);
        assert_eq!(marked("namespace='eu.siacs.conversations.axolotl'"), None);
        assert_eq!(marked("name='OpenPGP'"), None);
    }
}
