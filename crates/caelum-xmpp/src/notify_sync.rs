// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Notification settings kept in a room's bookmark (XEP-0492), where the
//! user's other clients find them. The bookmarks have no place for those of
//! one-to-one chats: see `contact_notify`.

use caelum_core::NotifyLevel;
use tokio_xmpp::minidom::{Element, Node};

const NS_NOTIFY: &str = "urn:xmpp:notification-settings:1";

/// What this client is, which a setting can be limited to.
const CATEGORY: &str = "client";

fn element_name(level: NotifyLevel) -> Option<&'static str> {
    match level {
        NotifyLevel::Default => None,
        NotifyLevel::All => Some("always"),
        NotifyLevel::Mentions => Some("on-mention"),
        NotifyLevel::Off => Some("never"),
    }
}

fn level_of(setting: &Element) -> Option<NotifyLevel> {
    if setting.ns() != NS_NOTIFY {
        return None;
    }
    match setting.name() {
        "always" => Some(NotifyLevel::All),
        "on-mention" => Some(NotifyLevel::Mentions),
        "never" => Some(NotifyLevel::Off),
        _ => None,
    }
}

/// How closely a setting names this kind of client; `None` for one meant
/// for others.
fn closeness(setting: &Element, client_type: &str) -> Option<u8> {
    match (
        setting.attr("identity-category"),
        setting.attr("identity-type"),
    ) {
        (None, None) => Some(0),
        (Some(CATEGORY), None) => Some(1),
        (Some(CATEGORY), Some(kind)) if kind == client_type => Some(2),
        _ => None,
    }
}

/// The level a bookmark's extensions set for this kind of client; `None`
/// if they have no notification settings at all.
pub fn read(extensions: &[Element], client_type: &str) -> Option<NotifyLevel> {
    let notify = extensions.iter().find(|e| e.is("notify", NS_NOTIFY))?;
    let level = notify
        .children()
        .filter_map(|c| Some((closeness(c, client_type)?, level_of(c)?)))
        .max_by_key(|(closeness, _)| *closeness)
        .map(|(_, level)| level);
    Some(level.unwrap_or_default())
}

/// Sets the level in a bookmark's extensions, for every client: settings
/// limited to other kinds of clients stay, and so does whatever else is
/// there.
pub fn write(extensions: &mut Vec<Element>, level: NotifyLevel, client_type: &str) {
    let at = extensions.iter().position(|e| e.is("notify", NS_NOTIFY));
    if at.is_none() && level == NotifyLevel::Default {
        return;
    }
    let mut notify = Element::builder("notify", NS_NOTIFY).build();
    if let Some(name) = element_name(level) {
        notify.append_child(Element::builder(name, NS_NOTIFY).build());
    }
    match at {
        Some(at) => {
            for node in extensions[at].nodes() {
                let replaced = matches!(node, Node::Element(e)
                    if level_of(e).is_some() && closeness(e, client_type).is_some());
                if !replaced {
                    notify.append_node(node.clone());
                }
            }
            extensions[at] = notify;
        }
        None => extensions.push(notify),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notify(children: &str) -> Vec<Element> {
        vec![
            "<other xmlns='urn:example:color'>red</other>"
                .parse()
                .unwrap(),
            format!("<notify xmlns='{NS_NOTIFY}'>{children}</notify>")
                .parse()
                .unwrap(),
        ]
    }

    #[test]
    fn the_setting_closest_to_this_client_counts() {
        let read = |children| read(&notify(children), "pc");
        assert_eq!(read("<never/>"), Some(NotifyLevel::Off));
        assert_eq!(read(""), Some(NotifyLevel::Default));
        assert_eq!(super::read(&notify("")[..1], "pc"), None);
        let all = "<never/><on-mention identity-category='client'/>\
                   <always identity-category='client' identity-type='pc'/>";
        assert_eq!(read(all), Some(NotifyLevel::All));
        let phone = "<always identity-category='client' identity-type='phone'/><never/>";
        assert_eq!(read(phone), Some(NotifyLevel::Off));
    }

    #[test]
    fn writing_keeps_what_is_for_others() {
        let mut extensions = notify(
            "<never identity-category='client' identity-type='pc'/><on-mention/>\
             <never identity-category='client' identity-type='phone'/>\
             <advanced><rule xmlns='urn:example:rule'/></advanced>",
        );
        write(&mut extensions, NotifyLevel::All, "pc");
        assert_eq!(read(&extensions, "pc"), Some(NotifyLevel::All));
        assert_eq!(read(&extensions, "phone"), Some(NotifyLevel::Off));
        assert!(extensions[0].is("other", "urn:example:color"));
        let children: Vec<&str> = extensions[1].children().map(Element::name).collect();
        assert_eq!(children, ["always", "never", "advanced"]);

        // Back to the default, which other clients see as such.
        write(&mut extensions, NotifyLevel::Default, "pc");
        assert_eq!(read(&extensions, "pc"), Some(NotifyLevel::Default));
        assert_eq!(read(&extensions, "phone"), Some(NotifyLevel::Off));
    }

    #[test]
    fn a_default_adds_no_settings() {
        let mut extensions = Vec::new();
        write(&mut extensions, NotifyLevel::Default, "pc");
        assert!(extensions.is_empty());
        write(&mut extensions, NotifyLevel::Mentions, "pc");
        assert_eq!(read(&extensions, "web"), Some(NotifyLevel::Mentions));
    }
}
