// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Hidden text (Spoiler Messages, XEP-0382), which readers ask to see.
//!
//! XMPP hides a message as a whole, with a hint of what it is about. The
//! app writes hidden text as `hint ||secret||`, so a message's body holds it
//! that way, for correcting and forwarding it, and its formatting says what
//! to hide.

use caelum_core::MessageKind;
use caelum_core::markup::{Rich, SPOILER_MARK, split_spoiler};
use tokio_xmpp::minidom::Element;

use crate::parse::text_kind;

pub const NS_SPOILER: &str = "urn:xmpp:spoiler:0";

/// A message's text as the app shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Text {
    pub kind: MessageKind,
    pub body: String,
    /// Set for hidden text.
    pub formatted: Option<Rich>,
}

/// A text the user wrote, as it is sent and as it shows here.
pub struct Written {
    /// The body to send.
    pub wire: String,
    /// The element that hides it, if it is to be hidden.
    pub spoiler: Option<Element>,
    pub shown: Text,
}

impl Text {
    /// The text of a body: an action, or plain text.
    pub fn plain(body: String) -> Self {
        let (kind, body) = text_kind(body);
        Self {
            kind,
            body,
            formatted: None,
        }
    }

    /// The text of a body sent hidden under `hint`.
    fn hidden(hint: &str, body: String) -> Self {
        let (kind, secret) = text_kind(body);
        let secret = secret.trim();
        let hint = hint.trim();
        let space = if hint.is_empty() { "" } else { " " };
        Self {
            kind,
            body: format!("{hint}{space}{SPOILER_MARK}{secret}{SPOILER_MARK}"),
            formatted: Some(Rich::spoiler(hint, secret)),
        }
    }

    /// The text of a received body, by the elements that came with it.
    pub fn received(payloads: &[Element], body: String) -> Self {
        match payloads.iter().find(|p| p.is("spoiler", NS_SPOILER)) {
            Some(spoiler) if !body.trim().is_empty() => Self::hidden(&spoiler.text(), body),
            _ => Self::plain(body),
        }
    }
}

impl Written {
    pub fn new(body: String) -> Self {
        let (kind, text) = text_kind(body.clone());
        let Some((hint, secret)) = split_spoiler(&text) else {
            return Self {
                shown: Text::plain(body.clone()),
                wire: body,
                spoiler: None,
            };
        };
        let wire = match kind {
            MessageKind::Emote => format!("/me {secret}"),
            _ => secret,
        };
        Self {
            shown: Text::hidden(&hint, wire.clone()),
            spoiler: Some(element(&hint)),
            wire,
        }
    }
}

/// The element that hides a message under `hint`, which may be empty.
pub fn element(hint: &str) -> Element {
    let spoiler = Element::builder("spoiler", NS_SPOILER);
    match hint {
        "" => spoiler.build(),
        hint => spoiler.append(hint).build(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_text_comes_back_as_it_was_written() {
        let written = Written::new("the end: ||they win||".into());
        assert_eq!(written.wire, "they win");
        let spoiler = written.spoiler.unwrap();
        assert_eq!(spoiler.text(), "the end:");
        assert_eq!(written.shown.body, "the end: ||they win||");
        let received = Text::received(&[spoiler], written.wire);
        assert_eq!(received, written.shown);
        assert_eq!(
            received.formatted.unwrap().masked_text(),
            "the end:\n[spoiler]"
        );
    }

    #[test]
    fn actions_can_be_hidden() {
        let written = Written::new("/me ||wins||".into());
        assert_eq!(written.wire, "/me wins");
        assert_eq!(written.shown.kind, MessageKind::Emote);
        assert_eq!(written.shown.body, "||wins||");
        assert_eq!(written.spoiler.unwrap(), element(""));
    }

    #[test]
    fn marks_mean_nothing_without_the_element() {
        let text = Text::received(&[], "a ||b||".into());
        assert_eq!(text.body, "a ||b||");
        assert!(text.formatted.is_none());
        let written = Written::new("if a || b".into());
        assert_eq!(written.wire, "if a || b");
        assert!(written.spoiler.is_none());
    }
}
