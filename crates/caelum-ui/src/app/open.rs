// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What the app remembers about the conversation being shown.

use std::collections::HashSet;
use std::ops::Range;
use std::path::PathBuf;

use caelum_core::{JoinRule, Member, ReplyPreview};
use gpui::{Bounds, Pixels, Task};

use super::MenuKind;
use super::emoji::EmojiTarget;
use super::location::LocationDraft;
use super::poll::PollDraft;
use super::room_settings::RoomPage;
use super::rooms::Confirm;

/// A panel between the conversation's header and its messages. One shows at
/// a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Panel {
    /// Its encryption, and the other person's identity.
    Security,
    /// Its notification settings.
    Notify,
}

/// What the panel beside a group chat shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SideTab {
    /// What it is, and what the user set about it.
    #[default]
    Info,
    /// Who is in it.
    Members,
}

/// State that belongs to the conversation being shown, and is forgotten as a
/// whole when another one opens. What a field is for does not matter there,
/// so nothing has to be reset by hand: anything about one conversation
/// belongs in here.
#[derive(Default)]
pub(super) struct OpenConversation {
    pub panel: Option<Panel>,
    /// The side panel was asked for, beside the conversation or instead of
    /// it on a phone; and which of its tabs shows then.
    pub show_details: bool,
    pub tab: SideTab,
    /// The room's settings are open, and at which page.
    pub show_settings: bool,
    pub settings_page: Option<RoomPage>,
    /// The open menu, and the button it belongs to; for a message's, the
    /// point it was asked for at. The attach button's is where it is without
    /// the on-screen keyboard.
    pub menu: Option<(MenuKind, Bounds<Pixels>)>,
    /// What the emoji picker, if showing, picks for.
    pub emoji: Option<EmojiTarget>,

    /// The message the composer replies to.
    pub replying_to: Option<(String, ReplyPreview)>,
    /// Files to send with what the composer holds.
    pub attached: Vec<PathBuf>,
    /// The poll being written, in place of the composer.
    pub poll: Option<PollDraft>,
    /// The place being picked to share, there too.
    pub location: Option<LocationDraft>,
    /// The own message whose text the composer is editing.
    pub editing: Option<String>,
    /// The "@name" being typed in the composer of a group chat: its byte
    /// range and the name so far.
    pub mention_at: Option<(Range<usize>, String)>,
    /// Members picked to mention in the message being written.
    pub mentions: Vec<Member>,
    /// The Send button was pressed while the composer was typed in, which
    /// goes on after.
    pub sending_from_field: bool,
    /// Ends "typing" after a pause in keystrokes.
    pub typing_idle: Option<Task<()>>,

    /// The message gone to from the pinned messages or a search, marked
    /// until clicked.
    pub jumped: Option<String>,
    /// The message gone to that has not loaded yet, by its event ID or its
    /// own: older messages load until it has.
    pub seeking: Option<String>,
    /// The messages whose hidden text the user asked to see.
    pub revealed: HashSet<String>,
    /// The undecryptable message whose explanation shows.
    pub decryption_help: Option<String>,
    /// Searches again once older messages have loaded.
    pub search_reload: bool,

    /// The message menu asks to confirm deleting its message.
    pub confirm_delete: bool,
    /// Asking whether to leave the group chat.
    pub confirm_leave: bool,
    /// Asking whether to remove the chat's contact.
    pub confirm_remove: bool,
    /// The encryption panel asks to confirm turning encryption off.
    pub confirm_encryption_off: bool,

    /// The encryption panel lists every device.
    pub show_devices: bool,
    /// The pinned messages list in full.
    pub all_pinned: bool,
    /// The member whose actions show under their name.
    pub member: Option<String>,
    /// The rule chosen for who may join, while the space it goes by still
    /// has to be.
    pub restricting: Option<JoinRule>,
    /// What about the room or a member asks to be confirmed.
    pub confirm: Option<Confirm>,
}

impl OpenConversation {
    pub fn shows(&self, panel: Panel) -> bool {
        self.panel == Some(panel)
    }

    pub fn toggle_panel(&mut self, panel: Panel) {
        self.panel = (!self.shows(panel)).then_some(panel);
    }

    /// Closes the topmost thing the details show over themselves, if any.
    pub fn close_in_details(&mut self) -> bool {
        if self.confirm_remove {
            self.confirm_remove = false;
        } else if self.confirm.is_some() {
            self.confirm = None;
        } else if self.member.is_some() {
            self.member = None;
        } else {
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_panel_shows_at_a_time() {
        let mut open = OpenConversation::default();
        open.toggle_panel(Panel::Notify);
        open.toggle_panel(Panel::Security);
        assert!(open.shows(Panel::Security) && !open.shows(Panel::Notify));
        open.toggle_panel(Panel::Security);
        assert_eq!(open.panel, None);
    }

    #[test]
    fn details_close_from_the_top() {
        let mut open = OpenConversation {
            member: Some("@ana:example.org".into()),
            confirm: Some(Confirm::Encrypt),
            ..Default::default()
        };
        assert!(open.close_in_details());
        assert!(open.confirm.is_none() && open.member.is_some());
        assert!(open.close_in_details());
        assert!(open.member.is_none());
        assert!(!open.close_in_details());
    }
}
