// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Renders the main layouts offscreen with demo data and saves PNGs.
//!
//! ```text
//! cargo run -p caelum-ui --features demo --example screenshots -- anemo docs/screenshots/anemo
//! ```

use std::path::PathBuf;
use std::sync::Arc;

use caelum_core::{
    BackendEvent, DeviceTrust, EncryptionEvent, EncryptionStatus, GrantAction, IdentityTrust,
    LoginGrant, Protocol, RecoveryStatus, RoomEvent, SasEmoji, Storage, VerificationPeer,
    VerificationStage,
};
use caelum_ui::{CaelumApp, ChatState, PlatformHooks};
use gpui::{App, AppContext as _, Entity, HeadlessAppContext, Window, WindowAppearance, px, size};

struct Shot {
    name: &'static str,
    width: f32,
    height: f32,
    dark: bool,
    demo: bool,
    open: bool,
    security: Security,
}

/// Which encryption prompt a shot shows.
#[derive(Clone, Copy, PartialEq)]
enum Security {
    None,
    /// The "verify this device" banner and dialog, with a wrong key entered.
    Unlock,
    /// Comparing emojis with another device.
    Emojis,
    /// A newly created recovery key.
    NewKey,
    /// An XMPP chat's OMEMO panel.
    Omemo,
    /// Comparing emojis with another person.
    PersonEmojis,
    /// A direct chat whose verified peer changed their identity.
    IdentityChanged,
    /// Not a prompt: a room with a poll, a sticker and a link preview.
    Room,
    /// Not a prompt: the emoji picker over that room.
    EmojiPicker,
    /// Not a prompt: the sticker packs of an XMPP account.
    Stickers,
    /// Not a prompt: one of those packs, to change it.
    PackEditor,
    /// Not a prompt: a search of that room.
    Search,
    /// Not a prompt: the rooms of a space, to join.
    SpaceRooms,
    /// Not a prompt: a room's details beside it.
    RoomInfo,
    /// Not a prompt: the kinds of call to a person.
    CallMenu,
    /// Not a prompt: the open room's menu.
    RoomMenu,
    /// Not a prompt: the conversation switcher.
    Switcher,
    ContactRequest,
    AccountMenu,
    /// Not a prompt: a message's menu, as from a right click.
    MessageMenu,
    /// Not a prompt: an XMPP chat with a delivered and a read message.
    XmppChat,
    Numbers,
    EmptySearch,
    /// Not a prompt: a picture of the room shown over the window.
    Viewer,
    /// Not a prompt: the account's settings.
    Settings,
    /// Not a prompt: one page of them.
    SettingsPage(&'static str),
    /// Not a prompt: what each thing in the room takes.
    Permissions,
    /// Not a prompt: the room's threads.
    Threads,
    /// Not a prompt: answering a message, which has a picture that failed.
    Reply,
    /// Not a prompt: asking whether to leave the room.
    Leave,
    /// Approving the sign-in of another device.
    Grant,
    Camera,
    /// Not a prompt: a voice call in a direct chat.
    Call,
    /// Not a prompt: a call with pictures.
    VideoCall,
    /// Not a prompt: the user is in a group's call.
    GroupCall,
    /// Not a prompt: others are in a group's call.
    Ongoing,
    /// Not a prompt: someone calls.
    Ringing,
    /// Not a prompt: a new poll.
    Poll,
    /// Not a prompt: a place to share.
    Location,
    /// Not a prompt: whom an @ may mean.
    Mentions,
    /// Not a prompt: a room the user may not write in.
    ReadOnly,
    /// Not a prompt: the room's settings, for its administrator.
    RoomSettings,
    /// Not a prompt: one page of them.
    RoomSettingsPage(&'static str),
    /// Not a prompt: who is in the room.
    Members,
    /// Not a prompt: the menu of a conversation in the list.
    RowMenu,
    /// Not a prompt: the ways to start a conversation.
    NewChat,
    /// Not a prompt: the settings of a space, over its rooms.
    SpaceSettings,
    /// Not a prompt: the rooms of a space, with what can be changed.
    SpaceEdit,
    /// Not a prompt: a new group chat.
    Create,
    /// Not a prompt: a voice message goes on elsewhere.
    Playing,
    /// Not a prompt: what the app is.
    About,
    /// Not a prompt: the licenses of what it is built from.
    Licenses,
    /// Not a prompt: one of those.
    License,
}

const SHOTS: &[Shot] = &[
    Shot {
        name: "picture-viewer",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Viewer,
    },
    Shot {
        name: "phone-picture-viewer",
        width: 390.,
        height: 800.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Viewer,
    },
    Shot {
        name: "message-menu",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::MessageMenu,
    },
    Shot {
        name: "phone-message-menu",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: true,
        security: Security::MessageMenu,
    },
    Shot {
        name: "xmpp-receipts",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: false,
        security: Security::XmppChat,
    },
    Shot {
        name: "phone-xmpp-receipts",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: false,
        security: Security::XmppChat,
    },
    Shot {
        name: "desktop-light",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::None,
    },
    Shot {
        name: "desktop-dark",
        width: 1100.,
        height: 700.,
        dark: true,
        demo: true,
        open: true,
        security: Security::None,
    },
    Shot {
        name: "phone-list",
        width: 390.,
        height: 800.,
        dark: false,
        demo: true,
        open: false,
        security: Security::None,
    },
    Shot {
        name: "phone-chat",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: true,
        security: Security::None,
    },
    Shot {
        name: "login",
        width: 900.,
        height: 640.,
        dark: false,
        demo: false,
        open: false,
        security: Security::None,
    },
    Shot {
        name: "phone-login",
        width: 390.,
        height: 800.,
        dark: true,
        demo: false,
        open: false,
        security: Security::None,
    },
    Shot {
        name: "verify-device",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Unlock,
    },
    Shot {
        name: "phone-emojis",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: false,
        security: Security::Emojis,
    },
    Shot {
        name: "recovery-key",
        width: 900.,
        height: 640.,
        dark: true,
        demo: true,
        open: false,
        security: Security::NewKey,
    },
    Shot {
        name: "identity-changed",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: false,
        security: Security::IdentityChanged,
    },
    Shot {
        name: "phone-verify-person",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: false,
        security: Security::PersonEmojis,
    },
    Shot {
        name: "omemo",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: false,
        security: Security::Omemo,
    },
    Shot {
        name: "room-extras",
        width: 1100.,
        height: 900.,
        dark: false,
        demo: true,
        open: false,
        security: Security::Room,
    },
    Shot {
        name: "phone-emoji-picker",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: false,
        security: Security::EmojiPicker,
    },
    Shot {
        name: "stickers",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: false,
        security: Security::Stickers,
    },
    Shot {
        name: "phone-stickers",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: false,
        security: Security::Stickers,
    },
    Shot {
        name: "phone-pack-editor",
        width: 390.,
        height: 800.,
        dark: false,
        demo: true,
        open: false,
        security: Security::PackEditor,
    },
    Shot {
        name: "search",
        width: 1100.,
        height: 700.,
        dark: true,
        demo: true,
        open: false,
        security: Security::Search,
    },
    Shot {
        name: "phone-space-rooms",
        width: 390.,
        height: 800.,
        dark: false,
        demo: true,
        open: false,
        security: Security::SpaceRooms,
    },
    Shot {
        name: "room-info",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::RoomInfo,
    },
    Shot {
        name: "phone-room-menu",
        width: 390.,
        height: 800.,
        dark: false,
        demo: true,
        open: true,
        security: Security::RoomMenu,
    },
    Shot {
        name: "switcher",
        width: 1100.,
        height: 700.,
        dark: true,
        demo: true,
        open: true,
        security: Security::Switcher,
    },
    Shot {
        name: "phone-contact-request",
        width: 320.,
        height: 640.,
        dark: false,
        demo: true,
        open: false,
        security: Security::ContactRequest,
    },
    Shot {
        name: "small-phone-emoji-picker",
        width: 320.,
        height: 640.,
        dark: false,
        demo: true,
        open: true,
        security: Security::EmojiPicker,
    },
    Shot {
        name: "account-menu",
        width: 1100.,
        height: 700.,
        dark: true,
        demo: true,
        open: true,
        security: Security::AccountMenu,
    },
    Shot {
        name: "phone-account-menu",
        width: 320.,
        height: 540.,
        dark: false,
        demo: true,
        open: false,
        security: Security::AccountMenu,
    },
    Shot {
        name: "phone-numbers",
        width: 320.,
        height: 640.,
        dark: false,
        demo: true,
        open: false,
        security: Security::Numbers,
    },
    Shot {
        name: "search-empty",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: true,
        security: Security::EmptySearch,
    },
    Shot {
        name: "settings",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Settings,
    },
    Shot {
        name: "phone-settings",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: true,
        security: Security::Settings,
    },
    Shot {
        name: "permissions",
        width: 1100.,
        height: 900.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Permissions,
    },
    Shot {
        name: "phone-permissions",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: true,
        security: Security::Permissions,
    },
    Shot {
        name: "threads",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Threads,
    },
    Shot {
        name: "phone-threads",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: true,
        security: Security::Threads,
    },
    Shot {
        name: "reply",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Reply,
    },
    Shot {
        name: "phone-reply",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: true,
        security: Security::Reply,
    },
    Shot {
        name: "leave",
        width: 1100.,
        height: 900.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Leave,
    },
    Shot {
        name: "phone-leave",
        width: 390.,
        height: 800.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Leave,
    },
    Shot {
        name: "grant",
        width: 900.,
        height: 640.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Grant,
    },
    Shot {
        name: "phone-grant",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: true,
        security: Security::Grant,
    },
    Shot {
        name: "camera",
        width: 900.,
        height: 640.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Camera,
    },
    Shot {
        name: "phone-camera",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: true,
        security: Security::Camera,
    },
    Shot {
        name: "call-menu",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: false,
        security: Security::CallMenu,
    },
    Shot {
        name: "phone-call-menu",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: false,
        security: Security::CallMenu,
    },
    Shot {
        name: "call",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: false,
        security: Security::Call,
    },
    Shot {
        name: "phone-call",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: false,
        security: Security::Call,
    },
    Shot {
        name: "video-call",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: false,
        security: Security::VideoCall,
    },
    Shot {
        name: "phone-video-call",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: false,
        security: Security::VideoCall,
    },
    Shot {
        name: "group-call",
        width: 1100.,
        height: 700.,
        dark: true,
        demo: true,
        open: true,
        security: Security::GroupCall,
    },
    Shot {
        name: "phone-group-call",
        width: 390.,
        height: 800.,
        dark: false,
        demo: true,
        open: true,
        security: Security::GroupCall,
    },
    Shot {
        name: "ongoing-call",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Ongoing,
    },
    Shot {
        name: "phone-ongoing-call",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: true,
        security: Security::Ongoing,
    },
    Shot {
        name: "ringing",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: false,
        security: Security::Ringing,
    },
    Shot {
        name: "phone-ringing",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: false,
        security: Security::Ringing,
    },
    Shot {
        name: "poll-editor",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Poll,
    },
    Shot {
        name: "location-editor",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Location,
    },
    Shot {
        name: "mentions",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Mentions,
    },
    Shot {
        name: "read-only",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::ReadOnly,
    },
    Shot {
        name: "room-settings",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::RoomSettings,
    },
    Shot {
        name: "space-edit",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::SpaceEdit,
    },
    Shot {
        name: "create",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Create,
    },
    Shot {
        name: "playing",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Playing,
    },
    Shot {
        name: "touch-list",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: false,
        security: Security::None,
    },
    Shot {
        name: "touch-chat",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: true,
        security: Security::Room,
    },
    Shot {
        name: "touch-login",
        width: 390.,
        height: 800.,
        dark: true,
        demo: false,
        open: false,
        security: Security::None,
    },
    Shot {
        name: "touch-settings",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: true,
        security: Security::Settings,
    },
    Shot {
        name: "touch-room-settings",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: true,
        security: Security::RoomSettings,
    },
    Shot {
        name: "touch-poll-editor",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: true,
        security: Security::Poll,
    },
    Shot {
        name: "touch-message-menu",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: true,
        security: Security::MessageMenu,
    },
    Shot {
        name: "about",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::About,
    },
    Shot {
        name: "licenses",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Licenses,
    },
    Shot {
        name: "license",
        width: 1100.,
        height: 700.,
        dark: true,
        demo: true,
        open: true,
        security: Security::License,
    },
    Shot {
        name: "touch-about",
        width: 390.,
        height: 800.,
        dark: false,
        demo: false,
        open: false,
        security: Security::About,
    },
    Shot {
        name: "touch-licenses",
        width: 390.,
        height: 800.,
        dark: true,
        demo: false,
        open: false,
        security: Security::Licenses,
    },
    Shot {
        name: "touch-license",
        width: 390.,
        height: 800.,
        dark: false,
        demo: true,
        open: true,
        security: Security::License,
    },
    Shot {
        name: "settings-profile",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::SettingsPage("Profile"),
    },
    Shot {
        name: "touch-settings-profile",
        width: 390.,
        height: 1200.,
        dark: true,
        demo: true,
        open: true,
        security: Security::SettingsPage("Profile"),
    },
    Shot {
        name: "settings-notifications",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::SettingsPage("Notifications"),
    },
    Shot {
        name: "touch-settings-notifications",
        width: 390.,
        height: 1200.,
        dark: true,
        demo: true,
        open: true,
        security: Security::SettingsPage("Notifications"),
    },
    Shot {
        name: "settings-privacy",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::SettingsPage("Privacy and security"),
    },
    Shot {
        name: "touch-settings-privacy",
        width: 390.,
        height: 1200.,
        dark: true,
        demo: true,
        open: true,
        security: Security::SettingsPage("Privacy and security"),
    },
    Shot {
        name: "settings-sessions",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::SettingsPage("Sessions"),
    },
    Shot {
        name: "touch-settings-sessions",
        width: 390.,
        height: 1200.,
        dark: true,
        demo: true,
        open: true,
        security: Security::SettingsPage("Sessions"),
    },
    Shot {
        name: "settings-account",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::SettingsPage("Account"),
    },
    Shot {
        name: "touch-settings-account",
        width: 390.,
        height: 1200.,
        dark: true,
        demo: true,
        open: true,
        security: Security::SettingsPage("Account"),
    },
    Shot {
        name: "settings-app",
        width: 1100.,
        height: 700.,
        dark: true,
        demo: true,
        open: true,
        security: Security::SettingsPage("This app"),
    },
    Shot {
        name: "touch-settings-app",
        width: 390.,
        height: 1200.,
        dark: true,
        demo: true,
        open: true,
        security: Security::SettingsPage("This app"),
    },
    Shot {
        name: "room-settings-general",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::RoomSettingsPage("General"),
    },
    Shot {
        name: "touch-room-settings-general",
        width: 390.,
        height: 1000.,
        dark: true,
        demo: true,
        open: true,
        security: Security::RoomSettingsPage("General"),
    },
    Shot {
        name: "room-settings-addresses",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::RoomSettingsPage("Addresses"),
    },
    Shot {
        name: "touch-room-settings-addresses",
        width: 390.,
        height: 1000.,
        dark: true,
        demo: true,
        open: true,
        security: Security::RoomSettingsPage("Addresses"),
    },
    Shot {
        name: "room-settings-access",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::RoomSettingsPage("Access"),
    },
    Shot {
        name: "touch-room-settings-access",
        width: 390.,
        height: 1000.,
        dark: true,
        demo: true,
        open: true,
        security: Security::RoomSettingsPage("Access"),
    },
    Shot {
        name: "room-settings-advanced",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::RoomSettingsPage("Advanced"),
    },
    Shot {
        name: "touch-room-settings-advanced",
        width: 390.,
        height: 1000.,
        dark: true,
        demo: true,
        open: true,
        security: Security::RoomSettingsPage("Advanced"),
    },
    Shot {
        name: "members",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::Members,
    },
    Shot {
        name: "touch-members",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: true,
        security: Security::Members,
    },
    Shot {
        name: "row-menu",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::RowMenu,
    },
    Shot {
        name: "touch-row-menu",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: false,
        security: Security::RowMenu,
    },
    Shot {
        name: "new-chat",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::NewChat,
    },
    Shot {
        name: "touch-new-chat",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: false,
        security: Security::NewChat,
    },
    Shot {
        name: "space-rooms",
        width: 1100.,
        height: 700.,
        dark: false,
        demo: true,
        open: true,
        security: Security::SpaceRooms,
    },
    Shot {
        name: "space-settings",
        width: 1440.,
        height: 900.,
        dark: false,
        demo: true,
        open: true,
        security: Security::SpaceSettings,
    },
    Shot {
        name: "touch-space-settings",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: false,
        security: Security::SpaceSettings,
    },
    Shot {
        name: "touch-room-info",
        width: 390.,
        height: 1200.,
        dark: true,
        demo: true,
        open: true,
        security: Security::RoomInfo,
    },
    Shot {
        name: "touch-create",
        width: 390.,
        height: 800.,
        dark: true,
        demo: true,
        open: false,
        security: Security::Create,
    },
];

/// Canned events for a shot's encryption prompt.
fn security_events(security: Security) -> Vec<BackendEvent> {
    let status = |device, recovery| {
        BackendEvent::Encryption(EncryptionEvent::Encryption(EncryptionStatus {
            device,
            recovery,
        }))
    };
    match security {
        Security::AccountMenu
        | Security::Viewer
        | Security::MessageMenu
        | Security::XmppChat
        | Security::ContactRequest
        | Security::Omemo
        | Security::Room
        | Security::EmojiPicker
        | Security::Stickers
        | Security::PackEditor
        | Security::Search
        | Security::EmptySearch
        | Security::SpaceRooms
        | Security::Switcher
        | Security::Permissions
        | Security::Threads
        | Security::Reply
        | Security::Grant
        | Security::Camera
        | Security::Call
        | Security::VideoCall
        | Security::GroupCall
        | Security::Ongoing
        | Security::Ringing
        | Security::Poll
        | Security::Location
        | Security::Mentions
        | Security::ReadOnly
        | Security::SpaceEdit
        | Security::SpaceSettings
        | Security::RowMenu
        | Security::NewChat
        | Security::Create
        | Security::Playing
        | Security::About
        | Security::Licenses
        | Security::License => vec![],
        // The member list shows beside the room on wide windows.
        Security::None
        | Security::RoomInfo
        | Security::RoomSettings
        | Security::RoomSettingsPage(_)
        | Security::Members
        | Security::CallMenu
        | Security::RoomMenu
        | Security::Leave
        | Security::Settings
        | Security::SettingsPage(_) => caelum_ui::demo::design_details(),
        Security::Unlock => vec![
            status(DeviceTrust::Unverified, RecoveryStatus::Incomplete),
            BackendEvent::Encryption(EncryptionEvent::RecoveryFailed(
                "That recovery key or passphrase is not correct.".into(),
            )),
        ],
        Security::IdentityChanged => {
            let mut ana = caelum_ui::demo::ana();
            if let Some(peer) = &mut ana.peer {
                peer.trust = IdentityTrust::Changed;
            }
            vec![
                status(DeviceTrust::Verified, RecoveryStatus::Enabled),
                BackendEvent::Room(RoomEvent::ConversationUpserted(ana)),
            ]
        }
        Security::Numbers | Security::Emojis | Security::PersonEmojis => {
            let emoji = |symbol: &str, name: &str| SasEmoji {
                symbol: symbol.into(),
                name: name.into(),
            };
            let (device, recovery, with) = if security == Security::PersonEmojis {
                (
                    DeviceTrust::Verified,
                    RecoveryStatus::Enabled,
                    VerificationPeer::User("Ana".into()),
                )
            } else {
                (
                    DeviceTrust::Unverified,
                    RecoveryStatus::Disabled,
                    VerificationPeer::OwnDevice,
                )
            };
            vec![
                status(device, recovery),
                BackendEvent::Encryption(EncryptionEvent::VerificationWith(with)),
                BackendEvent::Encryption(EncryptionEvent::Verification(
                    VerificationStage::Compare {
                        emojis: if security == Security::Numbers {
                            Vec::new()
                        } else {
                            vec![
                                emoji("🐶", "Dog"),
                                emoji("🔑", "Key"),
                                emoji("🌵", "Cactus"),
                                emoji("🚀", "Rocket"),
                                emoji("🎸", "Guitar"),
                                emoji("☂️", "Umbrella"),
                                emoji("🍌", "Banana"),
                            ]
                        },
                        decimals: [1234, 5678, 9012],
                    },
                )),
            ]
        }
        Security::NewKey => vec![
            status(DeviceTrust::Verified, RecoveryStatus::Enabled),
            BackendEvent::Encryption(EncryptionEvent::RecoveryKey(
                "EsTc 4Mkf Ra8e Gk2Q P1gr L6dY h9Wn Vb3x Jq5T u7Zs Ae2K m4Cy".into(),
            )),
        ],
    }
}

/// Opens what belongs to the open conversation, once it is.
fn open_late(
    security: Security,
    view: &Entity<CaelumApp>,
    chat: &Entity<ChatState>,
    window: &mut Window,
    cx: &mut App,
) {
    let event = |event, cx: &mut App| {
        chat.update(cx, |chat, cx| chat.demo_event(Protocol::Matrix, event, cx));
    };
    match security {
        Security::ReadOnly => event(caelum_ui::demo::read_only(), cx),
        Security::RoomSettings | Security::RoomSettingsPage(_) => {
            event(caelum_ui::demo::room_settings(), cx);
            let page = match security {
                Security::RoomSettingsPage(page) => Some(page),
                _ => None,
            };
            view.update(cx, |view, cx| view.demo_room_settings(page, window, cx));
        }
        Security::SettingsPage(page) => {
            view.update(cx, |view, cx| view.demo_settings(Some(page), window, cx));
            if caelum_core::app().protocol == Protocol::Matrix {
                event(caelum_ui::demo::devices(), cx);
            }
        }
        Security::Members => view.update(cx, |view, cx| view.demo_members(window, cx)),
        Security::SpaceSettings => view.update(cx, |view, cx| view.demo_space_settings(window, cx)),
        Security::Poll => view.update(cx, |view, cx| view.demo_poll(window, cx)),
        Security::Location => view.update(cx, |view, cx| view.demo_location(window, cx)),
        Security::Mentions => {
            view.update(cx, |view, cx| view.demo_mention(window, cx));
        }
        Security::SpaceEdit => view.update(cx, |view, cx| view.demo_arrange(window, cx)),
        Security::Create => view.update(cx, |view, cx| view.demo_create(window, cx)),
        Security::Playing => view.update(cx, |view, cx| view.demo_playing(cx)),
        Security::About => view.update(cx, |view, cx| view.demo_about(cx)),
        Security::Licenses => view.update(cx, |view, cx| view.demo_licenses(None, cx)),
        Security::License => view.update(cx, |view, cx| view.demo_licenses(Some("gpui-icons"), cx)),
        _ => {}
    }
}

/// Whether the shot shows something the app's protocol has, with the demo's
/// data for it.
fn is_of(shot: &Shot, protocol: Protocol) -> bool {
    use Security::*;
    match shot.security {
        SettingsPage("Notifications" | "Sessions") => protocol == Protocol::Matrix,
        None | AccountMenu | MessageMenu | Switcher | Viewer | Reply | Leave | About | Licenses
        | License | SettingsPage(_) | Members | RowMenu | NewChat | Create => true,
        Omemo | XmppChat | Stickers | PackEditor | ContactRequest => protocol == Protocol::Xmpp,
        _ => protocol == Protocol::Matrix,
    }
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let (app, licenses) = match args.next().as_deref() {
        Some("anemo") => (
            &caelum_core::ANEMO,
            include_str!("../../../apps/anemo/licenses.json"),
        ),
        Some("vireo") => (
            &caelum_core::VIREO,
            include_str!("../../../apps/vireo/licenses.json"),
        ),
        _ => anyhow::bail!("usage: screenshots anemo|vireo [DIRECTORY]"),
    };
    caelum_core::start_app(app, caelum_core::Backend::NONE);
    caelum_core::set_licenses(licenses);
    let out = PathBuf::from(args.next().unwrap_or_else(|| "screenshots".into()));
    std::fs::create_dir_all(&out)?;
    // `SHOTS=phone-chat,desktop-light` takes only those.
    let only = std::env::var("SHOTS").ok();
    let wanted = |name: &str| {
        only.as_deref()
            .is_none_or(|only| only.split(',').any(|n| n.trim() == name))
    };
    for shot in SHOTS
        .iter()
        .filter(|shot| wanted(shot.name) && is_of(shot, app.protocol))
    {
        let text_system = Arc::new(gpui_wgpu::CosmicTextSystem::new("Inter"));
        let mut cx =
            HeadlessAppContext::with_platform(text_system, Arc::new(caelum_ui::Assets), || {
                gpui_platform::current_headless_renderer()
            });
        let data = tempfile::tempdir()?;
        let storage = Storage::new(data.path(), false)?;
        // Android's control sizes, whatever this runs on.
        caelum_ui::set_touch(shot.name.starts_with("touch-"));
        cx.update(|cx| {
            caelum_ui::init(cx);
            // One frame is taken: animations show where they end.
            cx.set_reduce_motion(true);
            caelum_ui::set_appearance(
                if shot.dark {
                    WindowAppearance::Dark
                } else {
                    WindowAppearance::Light
                },
                cx,
            );
        });
        let mut opened = None;
        let window = cx.open_window(size(px(shot.width), px(shot.height)), |window, cx| {
            let chat = cx.new(|cx| ChatState::new(storage, cx));
            let room = shot.demo.then(|| caelum_ui::demo::populate(&chat, cx));
            for event in security_events(shot.security) {
                chat.update(cx, |chat, cx| chat.demo_event(app.protocol, event, cx));
            }
            let view =
                cx.new(|cx| CaelumApp::new(chat.clone(), PlatformHooks::default(), window, cx));
            opened = Some((view.clone(), chat.clone()));
            if let Some(room) = room.filter(|_| shot.open) {
                view.update(cx, |view, cx| view.demo_open(room, cx));
            }
            if shot.security == Security::Unlock {
                view.update(cx, |view, cx| view.demo_verify(cx));
            }
            if shot.security == Security::Omemo {
                view.update(cx, |view, cx| {
                    view.demo_xmpp("juliet@example.net", true, cx)
                });
            }
            if shot.security == Security::MessageMenu {
                // Kofi's question, held or right clicked.
                let at = if shot.width < 720. {
                    gpui::point(px(150.), px(330.))
                } else {
                    gpui::point(px(560.), px(220.))
                };
                view.update(cx, |view, cx| view.demo_message_menu("4b", at, cx));
            }
            if shot.security == Security::XmppChat {
                view.update(cx, |view, cx| {
                    view.demo_xmpp("juliet@example.net", false, cx)
                });
            }
            if matches!(shot.security, Security::Stickers | Security::PackEditor) {
                view.update(cx, |view, cx| {
                    view.demo_xmpp("juliet@example.net", false, cx);
                    view.demo_stickers(window, cx);
                    if shot.security == Security::PackEditor {
                        view.demo_pack_editor(window, cx);
                    }
                });
            }
            if shot.security == Security::ContactRequest {
                view.update(cx, |view, cx| {
                    view.demo_xmpp("mercutio@example.net", false, cx)
                });
            }
            if shot.security == Security::AccountMenu {
                view.update(cx, |view, cx| {
                    // The account panel at the sidebar's foot.
                    let side = if shot.width < 720. { shot.width } else { 312. };
                    let panel = gpui::Bounds::new(
                        gpui::point(px(8.), px(shot.height - 50.)),
                        size(px(side - 52.), px(44.)),
                    );
                    view.demo_account_menu(panel, cx)
                });
            }
            if shot.security == Security::IdentityChanged {
                let ana = caelum_ui::demo::ana().id;
                view.update(cx, |view, cx| view.demo_open(ana, cx));
            }
            if matches!(
                shot.security,
                Security::Room | Security::EmojiPicker | Security::Search | Security::EmptySearch
            ) {
                let room = caelum_ui::demo::rust_room();
                view.update(cx, |view, cx| view.demo_open(room, cx));
            }
            if shot.security == Security::EmojiPicker {
                view.update(cx, |view, cx| view.demo_emoji(window, cx));
            }
            if matches!(shot.security, Security::Search | Security::EmptySearch) {
                let query = if shot.security == Security::Search {
                    "text layout"
                } else {
                    "animations"
                };
                view.update(cx, |view, cx| view.demo_search(query, window, cx));
                let results = caelum_ui::demo::search_results(query);
                chat.update(cx, |chat, cx| {
                    chat.demo_event(Protocol::Matrix, results, cx)
                });
            }
            if shot.security == Security::RoomInfo {
                view.update(cx, |view, cx| view.demo_details(window, cx));
                for event in caelum_ui::demo::design_details() {
                    chat.update(cx, |chat, cx| chat.demo_event(Protocol::Matrix, event, cx));
                }
            }
            if shot.security == Security::CallMenu {
                let ana = caelum_ui::demo::ana().id;
                // Before the search and the menu.
                let at = gpui::Bounds::new(
                    gpui::point(px(shot.width - 112.), px(8.)),
                    size(px(32.), px(32.)),
                );
                view.update(cx, |view, cx| {
                    view.demo_open(ana, cx);
                    view.demo_call_menu(at, cx)
                });
            }
            if shot.security == Security::RoomMenu {
                let at = gpui::Bounds::new(
                    gpui::point(px(shot.width - 40.), px(8.)),
                    size(px(32.), px(32.)),
                );
                view.update(cx, |view, cx| view.demo_room_menu(at, cx));
            }
            if shot.security == Security::Switcher {
                view.update(cx, |view, cx| view.demo_switcher(window, cx));
            }
            if shot.security == Security::RowMenu {
                // The second conversation of the list.
                let at = gpui::point(px(120.), px(200.));
                let id = caelum_ui::demo::listed(1, chat.read(cx));
                view.update(cx, |view, cx| view.demo_row_menu(id, at, cx));
            }
            if shot.security == Security::NewChat {
                // The pencil over the list.
                let side = if shot.width < 720. { shot.width } else { 312. };
                let at =
                    gpui::Bounds::new(gpui::point(px(side - 40.), px(8.)), size(px(32.), px(32.)));
                view.update(cx, |view, cx| view.demo_new_chat_menu(at, cx));
            }
            if shot.security == Security::Settings {
                view.update(cx, |view, cx| view.demo_settings(None, window, cx));
            }
            if matches!(
                shot.security,
                Security::Settings | Security::SettingsPage(_)
            ) && app.protocol == Protocol::Matrix
            {
                chat.update(cx, |chat, cx| {
                    chat.demo_event(Protocol::Matrix, caelum_ui::demo::devices(), cx);
                    let defaults = caelum_core::NotifyDefaults {
                        direct: Some(caelum_core::NotifyLevel::All),
                        groups: Some(caelum_core::NotifyLevel::Mentions),
                        keywords: vec!["anemone".into(), "release".into()],
                        all_off: false,
                        alerts: vec![
                            (
                                caelum_core::NotifyAbout::Direct,
                                caelum_core::Alert {
                                    sound: true,
                                    highlight: false,
                                },
                            ),
                            (
                                caelum_core::NotifyAbout::Mention,
                                caelum_core::Alert {
                                    sound: true,
                                    highlight: true,
                                },
                            ),
                            (
                                caelum_core::NotifyAbout::Invite,
                                caelum_core::Alert {
                                    sound: false,
                                    highlight: false,
                                },
                            ),
                        ],
                    };
                    let defaults =
                        BackendEvent::Account(caelum_core::AccountEvent::NotifyDefaults(defaults));
                    chat.demo_event(Protocol::Matrix, defaults, cx);
                    let status = EncryptionStatus {
                        device: DeviceTrust::Verified,
                        recovery: RecoveryStatus::Enabled,
                    };
                    let status = BackendEvent::Encryption(EncryptionEvent::Encryption(status));
                    chat.demo_event(Protocol::Matrix, status, cx)
                });
            }
            if shot.security == Security::Permissions {
                view.update(cx, |view, cx| view.demo_permissions(window, cx));
            }
            if shot.security == Security::Camera {
                view.update(cx, |view, cx| view.demo_camera(window, cx));
            }
            if matches!(
                shot.security,
                Security::Call | Security::VideoCall | Security::Ringing
            ) {
                view.update(cx, |view, cx| {
                    view.demo_open(caelum_ui::demo::ana().id, cx);
                    match shot.security {
                        Security::Ringing => view.demo_ring(true, cx),
                        with => view.demo_call(with == Security::VideoCall, cx),
                    }
                });
            }
            if matches!(shot.security, Security::GroupCall | Security::Ongoing) {
                let joined = shot.security == Security::GroupCall;
                view.update(cx, |view, cx| view.demo_group_call(joined, cx));
            }
            if shot.security == Security::Threads {
                chat.update(cx, |chat, cx| {
                    chat.list_threads(false, cx);
                    chat.demo_event(Protocol::Matrix, caelum_ui::demo::threads(), cx)
                });
            }
            if shot.security == Security::Reply {
                view.update(cx, |view, cx| view.demo_reply("4", window, cx));
                chat.update(cx, |chat, cx| {
                    chat.demo_event(app.protocol, caelum_ui::demo::failed_picture(), cx)
                });
            }
            if shot.security == Security::Leave {
                view.update(cx, |view, cx| {
                    if shot.width >= 720. {
                        view.demo_details(window, cx);
                    }
                    view.demo_leave(cx)
                });
            }
            if shot.security == Security::Grant {
                view.update(cx, |view, cx| view.demo_verify(cx));
                let stage = LoginGrant::Approve("https://account.example.org/link".into());
                chat.update(cx, |chat, cx| {
                    if let Some(id) = chat.active_account.clone() {
                        chat.login_grant(&id, GrantAction::Start, cx);
                    }
                    chat.demo_event(
                        Protocol::Matrix,
                        BackendEvent::Encryption(EncryptionEvent::LoginGrant(stage)),
                        cx,
                    )
                });
            }
            if shot.security == Security::Viewer {
                view.update(cx, |view, cx| view.demo_view("4b", window, cx));
            }
            if matches!(
                shot.security,
                Security::SpaceRooms | Security::SpaceEdit | Security::SpaceSettings
            ) {
                view.update(cx, |view, cx| {
                    view.demo_space(caelum_ui::demo::space(), window, cx)
                });
                chat.update(cx, |chat, cx| {
                    chat.demo_event(Protocol::Matrix, caelum_ui::demo::space_rooms(), cx);
                });
            }
            cx.new(|cx| gpui_base::Root::new(view, window, cx))
        })?;
        cx.run_until_parked();
        // Opening a window reports the platform appearance; override it after.
        cx.update(|cx| {
            caelum_ui::set_appearance(
                if shot.dark {
                    WindowAppearance::Dark
                } else {
                    WindowAppearance::Light
                },
                cx,
            )
        });
        // What opening the conversation would close is opened after it.
        if let Some((view, chat)) = opened {
            cx.update_window(window.into(), |_, window, cx| {
                open_late(shot.security, &view, &chat, window, cx)
            })?;
            cx.run_until_parked();
        }
        // Two frames: the first lays out lists, the second paints them measured.
        // By the second, what was chosen meanwhile has faded to its color.
        for _ in 0..2 {
            cx.update_window(window.into(), |_, window, _| window.refresh())?;
            cx.run_until_parked();
            cx.advance_clock(std::time::Duration::from_millis(250));
        }
        let image = cx.capture_screenshot(window.into())?;
        let path = out.join(format!("{}.png", shot.name));
        image.save(&path)?;
        println!("{}", path.display());
    }
    Ok(())
}
