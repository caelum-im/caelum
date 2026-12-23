//! What a toast says, in the XML that Windows takes. It compiles everywhere,
//! for its test.

use anemo_ui::{MARK_READ_ACTION, REPLY_ACTION};

pub struct Toast {
    pub title: String,
    pub body: String,
    pub actionable: bool,
    pub sound: bool,
}

impl Toast {
    pub fn xml(&self) -> String {
        let actions = if self.actionable {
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
        format!(
            r#"<toast><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text></binding></visual>{actions}{audio}</toast>"#,
            escape(&self.title),
            escape(&self.body),
        )
    }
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
            sound: true,
        };
        let xml = toast.xml();
        assert!(xml.contains("<text>Ana &amp; Bo</text><text>1 &lt;3</text>"));
        assert!(xml.contains(r#"arguments="mark-read""#));
        assert!(xml.contains("Notification.IM") && !xml.contains("silent"));
        toast.sound = false;
        toast.actionable = false;
        let xml = toast.xml();
        assert!(xml.contains(r#"<audio silent="true"/>"#) && !xml.contains("<actions>"));
    }
}
