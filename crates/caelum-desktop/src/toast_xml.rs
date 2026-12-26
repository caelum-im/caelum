// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What a toast says, in the XML that Windows takes. It compiles everywhere,
//! for its test.

use std::path::Path;

use caelum_ui::{ANSWER_ACTION, DECLINE_ACTION, MARK_READ_ACTION, REPLY_ACTION};

pub struct Toast {
    pub title: String,
    pub body: String,
    pub actionable: bool,
    /// Someone calls: it stays until it is answered.
    pub call: bool,
    pub sound: bool,
    /// Where the sender's picture is, as [`file_url`] has it.
    pub picture: Option<String>,
}

impl Toast {
    pub fn xml(&self) -> String {
        let actions = if self.call {
            format!(
                r#"<actions><action content="Answer" arguments="{ANSWER_ACTION}"/><action content="Decline" arguments="{DECLINE_ACTION}"/></actions>"#
            )
        } else if self.actionable {
            // Toasts here take no text: Reply opens the chat.
            format!(
                r#"<actions><action content="Mark as read" arguments="{MARK_READ_ACTION}"/><action content="Reply" arguments="{REPLY_ACTION}"/></actions>"#
            )
        } else {
            String::new()
        };
        let audio = if self.sound {
            r#"<audio src="ms-winsoundevent:Notification.IM"/>"#
        } else {
            r#"<audio silent="true"/>"#
        };
        let scenario = if self.call {
            r#" scenario="incomingCall""#
        } else {
            ""
        };
        // In front, where the app's icon would be.
        let picture = match &self.picture {
            Some(url) => format!(
                r#"<image placement="appLogoOverride" hint-crop="circle" src="{}"/>"#,
                escape(url)
            ),
            None => String::new(),
        };
        format!(
            r#"<toast{scenario}><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text>{picture}</binding></visual>{actions}{audio}</toast>"#,
            escape(&self.title),
            escape(&self.body),
        )
    }
}

/// The `file:` URL of a path on Windows.
pub fn file_url(path: &Path) -> Option<String> {
    let mut url = String::from("file:///");
    for byte in path.to_str()?.bytes() {
        match byte {
            b'\\' => url.push('/'),
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => {
                url.push(char::from(byte));
            }
            _ => url.push_str(&format!("%{byte:02X}")),
        }
    }
    Some(url)
}

/// Escapes text, and leaves out the characters XML cannot have, with which
/// Windows would show nothing.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\t' | '\n' | '\r' => out.push(c),
            '\0'..='\x1f' | '\u{fffe}' | '\u{ffff}' => {}
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_toast_sounds_as_its_notification_says() {
        let mut toast = Toast {
            title: "Ana & Bo".into(),
            body: "1 <3\u{1}".into(),
            actionable: true,
            call: false,
            sound: true,
            picture: None,
        };
        let xml = toast.xml();
        assert!(xml.contains("<text>Ana &amp; Bo</text><text>1 &lt;3</text>"));
        assert!(xml.contains(r#"arguments="mark-read""#));
        assert!(xml.contains("Notification.IM") && !xml.contains("silent"));
        assert!(!xml.contains("<image"));
        toast.sound = false;
        toast.actionable = false;
        let xml = toast.xml();
        assert!(xml.contains(r#"<audio silent="true"/>"#) && !xml.contains("<actions>"));
        toast.call = true;
        let xml = toast.xml();
        assert!(xml.contains(r#"<toast scenario="incomingCall">"#));
        assert!(xml.contains(r#"arguments="decline""#));
    }

    #[test]
    fn a_toast_shows_its_picture() {
        let path = Path::new(r"C:\Users\Zoë & Bo\1.png");
        let toast = Toast {
            title: "Bo".into(),
            body: "Hi".into(),
            actionable: false,
            call: false,
            sound: false,
            picture: file_url(path),
        };
        assert!(toast.xml().contains(
            r#"hint-crop="circle" src="file:///C:/Users/Zo%C3%AB%20%26%20Bo/1.png"/></binding>"#
        ));
    }
}
