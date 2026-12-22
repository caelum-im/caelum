//! The root view: account rail, conversation list, timeline and composer,
//! laid out in three panes on wide windows and as a stack on phones.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use crate::widgets::Button;
use crate::zoom::{self, px};
use anemo_core::{
    AccountId, Attachment, AttachmentKind, ContactStatus, Conversation, ConversationDetails,
    ConversationKind, ConversationSecurity, DeviceTrust, Features, IdentityChange, IdentityTrust,
    KeyTrust, Member, Message, MessageKind, MessageState, PeerIdentity, Protocol, Reader,
    ReplyPreview, ReportTarget, RoomCommand, ThreadSummary, format_size, group_fingerprint,
};
use chrono::{Datelike as _, Local, TimeZone as _};
use gpui::{
    AnyElement, AppContext as _, Bounds, Context, Entity, FocusHandle, Focusable as _, FollowMode,
    FontWeight, Hsla, InteractiveElement as _, IntoElement, KeyBinding, ListAlignment, ListState,
    ParentElement as _, Pixels, Point, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, StyledImage as _, Subscription, Task, Window, div, list,
    prelude::FluentBuilder as _, relative,
};
use gpui_base::input::{InputEvent, InputState, TextareaState};

use crate::icons::{Icon, icon};
use crate::ime::Field;
use crate::login::LoginView;
use crate::mention;
use crate::motion::HoverFadeExt as _;
use crate::security::SecurityPanel;
use crate::settings::SettingsPanel;
use crate::state::{ChatEvent, ChatState, Preview};
use crate::theme::{Palette, Type as _};
use crate::widgets::{
    ButtonKind, MenuItem, Tone, avatar, avatar_or_image, badge, button, button_inset,
    composer_field, empty_state, icon_button_in, notice, on_long_press, selectable,
    selectable_in_order, target_size, text_field, with_status_dot, with_tooltip,
};
use crate::{NotificationAction, PlatformHooks};

gpui::actions!(
    anemo,
    [
        /// Find a conversation by name and open it.
        QuickSwitch,
        /// Open the conversation below the open one in the list.
        NextConversation,
        /// Open the conversation above the open one in the list.
        PreviousConversation,
        /// Close the topmost panel, picker or dialog; with nothing left to
        /// close, go back to writing in the composer.
        Dismiss,
        /// Search the open conversation.
        SearchConversation,
    ]
);

/// The keyboard shortcuts of the main window.
pub fn bind_keys(cx: &mut gpui::App) {
    let context = Some("AnemoApp");
    cx.bind_keys([
        KeyBinding::new("ctrl-k", QuickSwitch, context),
        KeyBinding::new("cmd-k", QuickSwitch, context),
        KeyBinding::new("alt-down", NextConversation, context),
        KeyBinding::new("alt-up", PreviousConversation, context),
        KeyBinding::new("ctrl-tab", NextConversation, context),
        KeyBinding::new("ctrl-shift-tab", PreviousConversation, context),
        KeyBinding::new("escape", Dismiss, context),
        KeyBinding::new("ctrl-f", SearchConversation, context),
        KeyBinding::new("cmd-f", SearchConversation, context),
        KeyBinding::new("ctrl-=", zoom::ZoomIn, None),
        KeyBinding::new("ctrl-+", zoom::ZoomIn, None),
        KeyBinding::new("cmd-=", zoom::ZoomIn, None),
        KeyBinding::new("cmd-+", zoom::ZoomIn, None),
        KeyBinding::new("ctrl--", zoom::ZoomOut, None),
        KeyBinding::new("cmd--", zoom::ZoomOut, None),
        KeyBinding::new("ctrl-0", zoom::ResetZoom, None),
        KeyBinding::new("cmd-0", zoom::ResetZoom, None),
    ]);
    viewer::bind_keys(cx);
}

/// Which floating menu is open.
#[derive(Clone, Copy, PartialEq)]
enum MenuKind {
    /// The account's actions, and on phones the other accounts.
    Account,
    /// Ways to start a conversation.
    NewChat,
    /// The open conversation's actions.
    Room,
    /// A message's actions, for [`AnemoApp::selected`].
    Message,
}

fn account_avatar(
    chat: &ChatState,
    account: &crate::state::Account,
    size: f32,
    palette: &Palette,
) -> AnyElement {
    if let Some(color) = chat.account_color(&account.id) {
        return crate::widgets::initials_avatar(&account.user_id, size, gpui::rgb(color).into())
            .into_any_element();
    }
    avatar_or_image(
        account.avatar_image(account.avatar.as_deref()),
        &account.id.0,
        &account.user_id,
        size,
        palette,
    )
}

/// Windows narrower than this use the stacked phone layout.
const WIDE_LAYOUT: f32 = 720.;
const RAIL_WIDTH: f32 = 72.;
const SIDEBAR_WIDTH: f32 = 240.;
const MEMBERS_WIDTH: f32 = 240.;
/// Windows narrower than this leave out the member list beside a room.
const MEMBERS_LAYOUT: f32 = 1040.;
/// Whether Enter sends in the composer. Phones follow the mobile convention:
/// Enter starts a new line and the Send button sends.
const ENTER_SENDS: bool = !cfg!(target_os = "android");
/// Consecutive messages from one sender within this window share a header.
const GROUP_WINDOW_MS: i64 = 5 * 60 * 1000;

/// Where the texts of the timeline's message `ix` are among the texts a
/// selection takes in, which is the order they are copied in: after the
/// messages above it, its reply quote, then its sender's name, then its
/// paragraphs. Texts above the timeline come before them all, and
/// [`BELOW_TIMELINE`] after.
pub(crate) fn message_order(ix: usize) -> u64 {
    (ix as u64 + 1) << 16
}

/// Where texts under the timeline are among those a selection takes in.
const BELOW_TIMELINE: u64 = u64::MAX;
/// Side of a custom emoji in a message of custom emoji alone.
const EMOTICON_ALONE: f32 = 40.;
/// Side of a custom emoji on a reaction.
const EMOTICON_REACTION: f32 = 18.;
/// After this long without a keystroke the user counts as no longer typing.
const TYPING_IDLE: Duration = Duration::from_secs(5);
/// The reactions offered on a selected message.
const QUICK_REACTIONS: [&str; 6] = ["👍", "❤️", "😂", "🎉", "😮", "😢"];
/// The longest side of a sticker.
const STICKER_MAX: f32 = 160.;

/// A change made from a conversation's details panel.
#[derive(Clone, Copy, PartialEq)]
enum Detail {
    Name,
    Nickname,
    Topic,
    Invite,
}

/// What the box under the account header adds.
#[derive(Clone, Copy, PartialEq)]
enum AddBox {
    Room,
    Contact,
    /// A new group chat.
    Create,
}

mod content;
mod directory;
mod emoji;
mod info;
mod media;
mod members;
mod overlays;
mod rooms;
mod search;
mod sidebar;
mod spaces;
mod video;
mod viewer;

/// The visible layer that owns the next system Back action.
enum BackTarget {
    /// The picture shown over the window.
    Viewer,
    Security,
    Settings,
    Report,
    Directory,
    SignIn,
    AddAccount,
    Chat,
    SpaceRooms,
    SignOut,
    AddBox,
}

pub struct AnemoApp {
    chat: Entity<ChatState>,
    hooks: PlatformHooks,
    back_enabled: bool,
    login: Entity<LoginView>,
    security: Entity<SecurityPanel>,
    /// A Matrix account's settings.
    settings: Entity<SettingsPanel>,
    /// Managing rooms: their details' fields, confirmations and dialogs.
    rooms: rooms::RoomUi,
    adding_account: bool,
    composer: Entity<TextareaState>,
    join_input: Entity<InputState>,
    contact_input: Entity<InputState>,
    /// The new group chat's name and the people to invite to it.
    create_name_input: Entity<InputState>,
    create_invite_input: Entity<InputState>,
    /// The new group chat is private: members only, encrypted.
    create_private: bool,
    /// The details panel's fields.
    rename_input: Entity<InputState>,
    /// The user's nickname in an XMPP room.
    nick_input: Entity<InputState>,
    topic_input: Entity<InputState>,
    invite_input: Entity<InputState>,
    /// The box under the account header that joins a room or adds a contact.
    add_box: Option<AddBox>,
    confirm_sign_out: bool,
    /// The message whose menu (react, reply, edit, delete) is open, or was
    /// last open: it stays while the menu fades away.
    selected: Option<String>,
    /// Keeps the details panel's focused field above the keyboard.
    info_keep: crate::widgets::KeepInView,
    /// The message gone to from the pinned messages or a search, marked
    /// until clicked.
    jumped: Option<String>,
    /// The message menu asks to confirm deleting its message.
    confirm_delete: bool,
    /// Asking whether to leave the open group chat.
    confirm_leave: bool,
    /// The message the composer replies to.
    replying_to: Option<(String, ReplyPreview)>,
    /// The own message whose text the composer is editing.
    editing: Option<String>,
    /// What the composer held before the edit began, to bring back after.
    editing_draft: Option<String>,
    /// The conversation or thread the composer's text belongs to.
    composer_target: Option<crate::drafts::DraftKey>,
    /// The "@name" being typed in the composer of a group chat: its byte
    /// range and the name so far.
    mention_at: Option<(std::ops::Range<usize>, String)>,
    /// Members picked to mention in the message being written.
    mentions: Vec<Member>,
    /// Accounts with a push endpoint asked for.
    pushing: HashSet<AccountId>,
    /// Files being saved for the platform to move into the user's
    /// downloads, with the names they get there (Android).
    downloads: HashMap<PathBuf, String>,
    /// Audio playing, attachments downloading to play or open, and the
    /// voice message being recorded.
    media: media::MediaState,
    /// The picture shown over the window, or fading away.
    viewer: Option<viewer::Viewer>,
    /// The open conversation's encryption panel is showing.
    show_security: bool,
    /// The open conversation's notification settings are showing.
    show_notify: bool,
    /// The open conversation's details are showing.
    show_details: bool,
    /// The member list beside a group chat is showing, on wide windows.
    show_members: bool,
    /// Asking whether to remove the open chat's contact.
    confirm_remove: bool,
    /// Whether the platform was last asked to keep the app connected in
    /// the background.
    kept_alive: Option<bool>,
    /// Ends "typing" after a pause in keystrokes.
    typing_idle: Option<Task<()>>,
    /// The search field of the open conversation.
    search_input: Entity<InputState>,
    /// What the emoji picker, if showing, picks for.
    emoji: Option<emoji::EmojiTarget>,
    /// The emoji picker's search field, and the rows it shows.
    emoji_input: Entity<InputState>,
    emoji_rows: Rc<Vec<emoji::EmojiRow>>,
    /// The conversation's custom emoji and stickers, as the picker's rows
    /// were laid out from them.
    emoji_packs: Rc<Vec<anemo_core::ImagePack>>,
    /// The picker shows stickers rather than emoji.
    stickers: bool,
    emoji_columns: usize,
    decryption_help: Option<String>,
    compact: bool,
    /// The zoom factor the timeline was last measured at.
    zoom: f32,
    /// The open menu, and the button it belongs to; for a message's, the
    /// point it was asked for at.
    menu: Option<(MenuKind, Bounds<Pixels>)>,
    /// The menu last open, shown while it fades away.
    menu_last: Option<(MenuKind, Bounds<Pixels>)>,
    /// When the phone list came back from a conversation, to slide it in.
    list_returned: Option<web_time::Instant>,
    /// Whether the last frame showed a conversation on a phone.
    showed_chat: bool,
    /// Messages that arrived while the conversation was open, and when.
    arrived: HashMap<String, web_time::Instant>,
    /// Narrows the conversation list to names containing its text.
    list_filter: Entity<InputState>,
    /// The quick switcher is showing, and which of its matches is chosen.
    switcher: bool,
    switcher_input: Entity<InputState>,
    switcher_ix: usize,
    /// The switcher picks where to forward this message to, instead of a
    /// conversation to open.
    forwarding: Option<overlays::Forwarding>,
    /// The encryption panel asks to confirm turning encryption off.
    confirm_encryption_off: bool,
    /// The encryption panel lists every device.
    show_devices: bool,
    /// The details panel lists every member, not just the first.
    all_members: bool,
    /// Searches again once older messages have loaded.
    search_reload: bool,
    /// Searches a moment after the user stops typing.
    search_debounce: Option<Task<()>>,
    /// The emoji picker's list, to jump to a group.
    emoji_scroll: gpui_base::VirtualListScrollHandle,
    /// Receives key bindings when nothing inside has focus.
    focus: FocusHandle,
    /// Ids of the messages the list currently shows, to compute splices.
    shown: Vec<Message>,
    timeline: ListState,
    /// The first message that was unread when the conversation opened,
    /// which a "New messages" line stands above.
    unread_marker: Option<String>,
    /// How many messages were unread when the conversation opened, until
    /// its messages load and the marker can be placed.
    unread_pending: Option<u64>,
    /// The user scrolled up from the newest messages.
    away_from_end: bool,
    /// Messages from others that arrived while scrolled up.
    missed: usize,
    /// The conversation list's last order, so rows can move to new places.
    reorder: std::cell::RefCell<crate::motion::Reorder<anemo_core::ConversationId>>,
    _subscriptions: Vec<Subscription>,
}

impl AnemoApp {
    pub fn new(
        chat: Entity<ChatState>,
        hooks: PlatformHooks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let login = cx.new(|cx| LoginView::new(chat.clone(), hooks.clone(), window, cx));
        let security = cx.new(|cx| SecurityPanel::new(chat.clone(), hooks.clone(), window, cx));
        let settings = cx.new(|cx| SettingsPanel::new(chat.clone(), hooks.clone(), window, cx));
        let rooms = rooms::RoomUi::new(&hooks, window, cx);
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .submit_on_enter(ENTER_SENDS)
                .placeholder("Message")
        });
        let join_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("#room:server or room@conference.server")
        });
        let contact_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("friend@example.org"));
        let create_name_input = cx.new(|cx| InputState::new(window, cx).placeholder("Book club"));
        let create_invite_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("friend@example.org"));
        let rename_input = cx.new(|cx| InputState::new(window, cx));
        let nick_input = cx.new(|cx| InputState::new(window, cx));
        let topic_input = cx.new(|cx| InputState::new(window, cx).placeholder("What it is about"));
        let invite_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("friend@example.org"));
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Words to find"));
        let emoji_input = cx.new(|cx| InputState::new(window, cx).placeholder("Search emoji"));
        let list_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("Find a conversation"));
        let switcher_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Go to a conversation"));
        hooks.bind_input(&composer, Field::Prose, window, cx);
        for input in [
            &create_name_input,
            &rename_input,
            &nick_input,
            &topic_input,
            &search_input,
            &emoji_input,
            &list_filter,
            &switcher_input,
        ] {
            hooks.bind_input(input, Field::Prose, window, cx);
        }
        for input in [
            &join_input,
            &contact_input,
            &create_invite_input,
            &invite_input,
        ] {
            hooks.bind_input(input, Field::Address, window, cx);
        }
        // Messages count as read only while the window has focus.
        let active = window.is_window_active();
        chat.update(cx, |chat, cx| chat.set_window_active(active, cx));
        if let Some(back) = &hooks.back {
            let requested = back.requested.clone();
            cx.spawn_in(window, async move |this, cx| {
                while requested.recv().await.is_ok() {
                    if this
                        .update_in(cx, |this, window, cx| this.system_back(window, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        // Endpoints go to their accounts' servers.
        if let Some(push) = &hooks.push {
            let endpoints = push.endpoints.clone();
            cx.spawn(async move |this, cx| {
                while let Ok((account, endpoint)) = endpoints.recv().await {
                    let alive = this.update(cx, |this, cx| {
                        this.chat.read(cx).set_push(&AccountId(account), endpoint);
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
        // Activating a notification opens its conversation; its buttons
        // mark it read or answer it without opening it.
        if let Some(actions) = hooks.notification_actions.clone() {
            cx.spawn_in(window, async move |this, cx| {
                while let Ok((tag, action)) = actions.recv().await {
                    let Some((account, conversation, thread)) = crate::parse_notification_tag(&tag)
                    else {
                        continue;
                    };
                    let alive = this.update_in(cx, |this, window, cx| match action {
                        NotificationAction::Open | NotificationAction::Compose => {
                            this.leave_timeline(window, cx);
                            this.clear_conversation_ui();
                            this.chat.update(cx, |chat, cx| {
                                chat.notification_opened(account, conversation, thread, cx)
                            });
                            this.sync_timeline(cx);
                            window.activate_window();
                            if action == NotificationAction::Compose {
                                this.composer.update(cx, |s, cx| s.focus(window, cx));
                            }
                        }
                        NotificationAction::MarkRead => this.chat.update(cx, |chat, cx| {
                            chat.notification_mark_read(account, conversation, thread, cx)
                        }),
                        NotificationAction::Reply(body) => this.chat.update(cx, |chat, cx| {
                            chat.notification_reply(account, conversation, thread, body, cx)
                        }),
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }

        let timeline = ListState::new(0, ListAlignment::Bottom, px(800.));
        timeline.set_follow_mode(FollowMode::Tail);
        let weak_chat = chat.downgrade();
        let weak_app = cx.weak_entity();
        timeline.set_scroll_handler(move |event, _window, cx| {
            // Near the top: fetch older history.
            if event.is_scrolled
                && event.visible_range.start <= 2
                && let Some(chat) = weak_chat.upgrade()
            {
                chat.update(cx, |chat, cx| chat.load_older(cx));
            }
            // The newest message out of sight: offer to jump back to it.
            // The list is borrowed here, so only the event says where it is.
            let away = event.is_scrolled && event.visible_range.end < event.count;
            weak_app
                .update(cx, |this, cx| {
                    if this.away_from_end != away {
                        this.away_from_end = away;
                        if !away {
                            this.missed = 0;
                        }
                        cx.notify();
                    }
                })
                .ok();
        });

        let mut subscriptions = rooms.subscriptions(
            [&contact_input, &invite_input, &create_invite_input],
            window,
            cx,
        );
        subscriptions.extend([
            cx.observe(&chat, |this, chat, cx| {
                // Stay connected in the background while signed in.
                let signed_in = chat.read(cx).signed_in().next().is_some();
                if this.kept_alive != Some(signed_in) {
                    this.kept_alive = Some(signed_in);
                    this.hooks.keep_alive(signed_in);
                }
                this.update_push(cx);
                this.follow_image_packs(cx);
                cx.notify()
            }),
            // Each conversation and thread keeps its own unsent text.
            cx.observe_in(&chat, window, |this, _, window, cx| {
                this.follow_composer(window, cx)
            }),
            cx.observe(&security, |_, _, cx| cx.notify()),
            cx.observe(&settings, |_, _, cx| cx.notify()),
            cx.observe(&login, |this, login, cx| {
                if login.read(cx).cancelled {
                    this.adding_account = false;
                }
                cx.notify();
            }),
            cx.subscribe(&chat, |this, chat, event: &ChatEvent, cx| match event {
                ChatEvent::TimelineChanged(account, conversation) => {
                    let chat = chat.read(cx);
                    if chat.active_account.as_ref() == Some(account)
                        && chat.active_conversation.as_ref() == Some(conversation)
                    {
                        let research = this.search_reload
                            && chat.search.is_some()
                            && chat.active_timeline().is_some_and(|t| !t.loading_older);
                        this.sync_timeline(cx);
                        if research {
                            this.search_reload = false;
                            this.submit_search(cx);
                        }
                    }
                }
                ChatEvent::PreviewChanged(account, conversation, message_id) => {
                    let chat = chat.read(cx);
                    if chat.active_account.as_ref() == Some(account)
                        && chat.active_conversation.as_ref() == Some(conversation)
                        && let Some(ix) = this.shown.iter().position(|m| &m.id == message_id)
                    {
                        // The row changes height once the image is in.
                        this.timeline.splice(ix..ix + 1, 1);
                        cx.notify();
                    }
                }
                ChatEvent::LinkPreviewChanged(account, conversation, url) => {
                    let chat = chat.read(cx);
                    if chat.active_account.as_ref() == Some(account)
                        && chat.active_conversation.as_ref() == Some(conversation)
                    {
                        // The rows change height with the preview in.
                        let rows: Vec<usize> = this
                            .shown
                            .iter()
                            .enumerate()
                            .filter(|(_, m)| crate::state::message_link(m) == Some(url.as_str()))
                            .map(|(ix, _)| ix)
                            .collect();
                        for ix in rows {
                            this.timeline.splice(ix..ix + 1, 1);
                        }
                        cx.notify();
                    }
                }
                ChatEvent::LoginSucceeded(_) => {
                    this.adding_account = false;
                    this.sync_timeline(cx);
                }
                ChatEvent::LoginFailed(_)
                | ChatEvent::ContinueInBrowser(_)
                | ChatEvent::SignInCode(_) => {}
                ChatEvent::Notify(account, notification) => {
                    if let Some(notifier) = this.hooks.notifier.clone() {
                        let tag = crate::notification_tag(
                            account,
                            &notification.conversation,
                            notification.thread.as_deref(),
                        );
                        notifier.show(&tag, notification, cx);
                    }
                }
                ChatEvent::DismissNotification(account, conversation, thread) => {
                    if let Some(notifier) = this.hooks.notifier.clone() {
                        notifier.dismiss(
                            &crate::notification_tag(account, conversation, thread.as_deref()),
                            cx,
                        );
                    }
                }
                ChatEvent::Saved(path) => this.saved(path.clone(), cx),
                ChatEvent::SaveFailed(path) => {
                    this.downloads.remove(path);
                    this.media_save_failed(path, cx);
                }
                ChatEvent::PushKey(account, key) => {
                    if let Some(push) = &this.hooks.push {
                        (push.key)(&account.0, key.as_deref());
                    }
                }
            }),
            cx.subscribe_in(
                &composer,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    // gpui-base also reports the Enter that inserted a newline.
                    InputEvent::PressEnter { shift: false, .. } if ENTER_SENDS => {
                        // With members to mention showing, Enter picks the
                        // first.
                        match this.mention_choices(cx).into_iter().next() {
                            Some(member) => this.pick_mention(member, window, cx),
                            None => this.send(window, cx),
                        }
                    }
                    InputEvent::Change => this.composer_changed(cx),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &join_input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.submit_add_box(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &contact_input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.submit_add_box(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &create_name_input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.submit_create(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &create_invite_input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.submit_create(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &rename_input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.submit_detail(Detail::Name, window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &nick_input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.submit_detail(Detail::Nickname, window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &topic_input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.submit_detail(Detail::Topic, window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &invite_input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.submit_detail(Detail::Invite, window, cx);
                    }
                },
            ),
            cx.subscribe(
                &search_input,
                |this, _, event: &InputEvent, cx| match event {
                    InputEvent::PressEnter { .. } => {
                        this.search_debounce = None;
                        this.submit_search(cx);
                    }
                    InputEvent::Change => this.search_typed(cx),
                    _ => {}
                },
            ),
            cx.subscribe(&list_filter, |_, _, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    cx.notify();
                }
            }),
            cx.subscribe_in(
                &switcher_input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.switcher_open_chosen(window, cx),
                    InputEvent::Change => {
                        this.switcher_ix = 0;
                        cx.notify();
                    }
                    _ => {}
                },
            ),
            cx.subscribe(&emoji_input, |this, _, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    this.emoji_query_changed(cx);
                }
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                let active = window.is_window_active();
                // The app may be closed while in the background.
                if !active {
                    this.save_draft(cx);
                    // On a phone, no longer to be seen either.
                    if cfg!(target_os = "android") {
                        this.pause_film(cx);
                    }
                }
                this.chat
                    .update(cx, |chat, cx| chat.set_window_active(active, cx));
            }),
            cx.observe_window_appearance(window, |_, window, cx| {
                crate::theme::apply(window.appearance(), cx);
            }),
        ]);
        let old_media = {
            let chat = chat.read(cx);
            vec![chat.media_dir(), chat.recordings_dir()]
        };
        cx.background_executor()
            .spawn(async move { media::prune(&old_media) })
            .detach();
        // A conversation open from the start gets its draft and placeholder
        // too.
        cx.defer_in(window, |this: &mut Self, window, cx| {
            this.follow_composer(window, cx)
        });

        Self {
            chat,
            hooks,
            back_enabled: false,
            login,
            security,
            settings,
            rooms,
            adding_account: false,
            composer,
            join_input,
            contact_input,
            create_name_input,
            create_invite_input,
            create_private: true,
            rename_input,
            nick_input,
            topic_input,
            invite_input,
            add_box: None,
            confirm_sign_out: false,
            selected: None,
            info_keep: Default::default(),
            jumped: None,
            confirm_delete: false,
            confirm_leave: false,
            replying_to: None,
            editing: None,
            editing_draft: None,
            composer_target: None,
            mention_at: None,
            mentions: Vec::new(),
            downloads: HashMap::new(),
            media: Default::default(),
            viewer: None,
            pushing: HashSet::new(),
            show_security: false,
            show_notify: false,
            show_details: false,
            show_members: true,
            confirm_remove: false,
            kept_alive: None,
            typing_idle: None,
            search_input,
            emoji: None,
            emoji_input,
            emoji_rows: Rc::new(Vec::new()),
            emoji_packs: Rc::new(Vec::new()),
            stickers: false,
            emoji_columns: emoji::MAX_COLUMNS,
            decryption_help: None,
            compact: false,
            zoom: zoom::factor(),
            menu: None,
            menu_last: None,
            list_returned: None,
            showed_chat: false,
            arrived: HashMap::new(),
            list_filter,
            switcher: false,
            switcher_input,
            switcher_ix: 0,
            forwarding: None,
            confirm_encryption_off: false,
            show_devices: false,
            all_members: false,
            search_reload: false,
            search_debounce: None,
            emoji_scroll: gpui_base::VirtualListScrollHandle::new(),
            focus: cx.focus_handle(),
            shown: Vec::new(),
            timeline,
            unread_marker: None,
            unread_pending: None,
            away_from_end: false,
            missed: 0,
            reorder: Default::default(),
            _subscriptions: subscriptions,
        }
    }

    /// Brings the list in line with the active timeline by splicing only the
    /// range that changed, so the scroll position survives history loads.
    fn sync_timeline(&mut self, cx: &mut Context<Self>) {
        let messages: Vec<Message> = self
            .chat
            .read(cx)
            .active_timeline()
            .map(|t| t.messages().to_vec())
            .unwrap_or_default();
        let (start, end_old, end_new) = changed_range(&self.shown, &messages);
        if start != end_old || start != end_new {
            self.timeline.splice(start..end_old, end_new - start);
        }
        // Messages added at the end of the open conversation arrive with a
        // little motion; a first load or older history just appears.
        let now = cx.background_executor().now();
        self.arrived
            .retain(|_, at| now.saturating_duration_since(*at) < crate::motion::ARRIVE);
        if !self.shown.is_empty() && start == self.shown.len() && end_old == start {
            for message in &messages[start..end_new] {
                self.arrived.insert(message.id.clone(), now);
            }
            if self.away_from_end {
                self.missed += messages[start..end_new].iter().filter(|m| !m.own).count();
            }
        }
        self.shown = messages;
        self.place_unread_marker();
        cx.notify();
    }

    /// Puts the "New messages" line above the first of the messages that
    /// were unread when the conversation opened, once they have loaded.
    fn place_unread_marker(&mut self) {
        let Some(unread) = self.unread_pending else {
            return;
        };
        if self.shown.is_empty() {
            return;
        }
        self.unread_pending = None;
        let mut left = unread;
        let mut marker = None;
        for message in self.shown.iter().rev() {
            if message.own {
                // Something the user sent is newer: they saw what came
                // before it.
                break;
            }
            marker = Some(message.id.clone());
            left -= 1;
            if left == 0 {
                break;
            }
        }
        self.unread_marker = marker;
    }

    /// Scrolls to the newest message and follows new ones again.
    fn jump_to_end(&mut self) {
        self.timeline.scroll_to_end();
        self.timeline.set_follow_mode(FollowMode::Tail);
        self.away_from_end = false;
        self.missed = 0;
    }

    /// Opens a conversation as if the user clicked it.
    #[cfg(feature = "demo")]
    pub fn demo_open(&mut self, id: anemo_core::ConversationId, cx: &mut Context<Self>) {
        self.open_conversation(id, cx);
        let image = crate::demo::sample_image();
        self.chat
            .update(cx, |chat, cx| chat.demo_previews(&image, cx));
    }

    /// Opens an XMPP demo conversation, optionally showing encryption details.
    #[cfg(feature = "demo")]
    pub fn demo_xmpp(&mut self, address: &str, encryption: bool, cx: &mut Context<Self>) {
        let account = self
            .chat
            .read(cx)
            .accounts
            .iter()
            .find(|a| a.protocol == Protocol::Xmpp)
            .map(|a| a.id.clone());
        if let Some(account) = account {
            self.chat
                .update(cx, |chat, cx| chat.select_account(account, cx));
            self.open_conversation(anemo_core::ConversationId(address.into()), cx);
            self.show_security = encryption;
        }
    }

    /// Opens the account menu as if its button, drawn at `at`, were clicked.
    #[cfg(feature = "demo")]
    pub fn demo_account_menu(&mut self, at: Bounds<Pixels>, cx: &mut Context<Self>) {
        self.toggle_menu(MenuKind::Account, at, cx);
    }

    /// Shows the emoji picker for the composer.
    #[cfg(feature = "demo")]
    pub fn demo_emoji(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_emoji(emoji::EmojiTarget::Composer, window, cx);
    }

    /// Searches the open conversation for `query`, as if the user typed it.
    #[cfg(feature = "demo")]
    pub fn demo_search(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_search(window, cx);
        self.search_input.update(cx, |input, cx| {
            input.set_value(query.to_owned(), window, cx)
        });
        self.submit_search(cx);
    }

    /// Opens the details of the open conversation.
    #[cfg(feature = "demo")]
    pub fn demo_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_details(window, cx);
    }

    /// Opens the open conversation's menu, as if its button, drawn at `at`,
    /// were clicked.
    #[cfg(feature = "demo")]
    pub fn demo_room_menu(&mut self, at: Bounds<Pixels>, cx: &mut Context<Self>) {
        self.toggle_menu(MenuKind::Room, at, cx);
    }

    /// Opens the menu of the shown message `id`, as if it were right
    /// clicked at `at`.
    #[cfg(feature = "demo")]
    pub fn demo_message_menu(&mut self, id: &str, at: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        self.open_message_menu(id.to_owned(), at, cx);
    }

    /// Shows the picture of the shown message `id` over the window, as if
    /// it were tapped.
    #[cfg(feature = "demo")]
    pub fn demo_view(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(message) = self.shown.iter().find(|m| m.id == id).cloned() {
            self.view_media(&message, window, cx);
        }
    }

    /// Opens the conversation switcher.
    #[cfg(feature = "demo")]
    pub fn demo_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_switcher(window, cx);
    }

    /// Opens the active account's settings.
    #[cfg(feature = "demo")]
    pub fn demo_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.chat.read(cx).active_account.clone() {
            self.settings
                .update(cx, |panel, cx| panel.open(&id, window, cx));
        }
    }

    /// Replies to the shown message `id`.
    #[cfg(feature = "demo")]
    pub fn demo_reply(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(message) = self.shown.iter().find(|m| m.id == id).cloned() {
            self.reply_to(&message, window, cx);
        }
    }

    /// Asks whether to leave the open room.
    #[cfg(feature = "demo")]
    pub fn demo_leave(&mut self, cx: &mut Context<Self>) {
        self.ask_to_leave();
        cx.notify();
    }

    /// Opens the "verify this device" dialog for the active account.
    #[cfg(feature = "demo")]
    pub fn demo_verify(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.chat.read(cx).active_account.clone() {
            self.security
                .update(cx, |panel, cx| panel.demo_open(id, cx));
        }
    }

    fn open_conversation(&mut self, id: anemo_core::ConversationId, cx: &mut Context<Self>) {
        let chat = self.chat.read(cx);
        if chat.active_conversation.as_ref() == Some(&id)
            && chat.thread.is_none()
            && chat.thread_list.is_none()
        {
            return;
        }
        self.clear_conversation_ui();
        self.shown.clear();
        self.timeline.reset(0);
        let unread = chat
            .active()
            .and_then(|a| a.conversations.get(&id))
            .map_or(0, |c| c.unread);
        self.unread_marker = None;
        self.unread_pending = (unread > 0).then_some(unread);
        self.away_from_end = false;
        self.missed = 0;
        self.chat
            .update(cx, |chat, cx| chat.open_conversation(id, cx));
        self.sync_timeline(cx);
        self.load_members(cx);
    }

    /// Asks for the open group chat's members, for the list beside it.
    fn load_members(&mut self, cx: &mut Context<Self>) {
        let chat = self.chat.read(cx);
        let group = chat
            .active()
            .zip(chat.active_conversation.as_ref())
            .and_then(|(account, id)| account.conversations.get(id))
            .is_some_and(|c| c.kind == ConversationKind::Group && !c.pending());
        if group && self.show_members && chat.open_members().is_none() {
            self.chat.update(cx, |chat, _| chat.list_members());
        }
    }

    /// Shows the thread a message starts, or would start, in place of the
    /// conversation's timeline.
    fn open_thread(&mut self, root: String, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_timeline(window, cx);
        self.chat.update(cx, |chat, cx| chat.open_thread(root, cx));
        self.sync_timeline(cx);
    }

    /// Back from the open thread to its conversation.
    fn close_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_timeline(window, cx);
        self.chat.update(cx, |chat, cx| chat.close_thread(cx));
        self.sync_timeline(cx);
    }

    /// Forgets what referred to the messages shown, which another timeline
    /// is about to replace.
    fn leave_timeline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            self.cancel_editing(window, cx);
        }
        self.close_message_menu(cx);
        self.jumped = None;
        self.replying_to = None;
        self.shown.clear();
        self.timeline.reset(0);
    }

    /// Forgets what belonged to the previous conversation.
    fn clear_conversation_ui(&mut self) {
        self.decryption_help = None;
        self.jumped = None;
        self.confirm_delete = false;
        self.confirm_leave = false;
        self.replying_to = None;
        self.editing = None;
        self.show_security = false;
        self.show_notify = false;
        self.show_details = false;
        self.confirm_remove = false;
        self.confirm_encryption_off = false;
        self.show_devices = false;
        self.all_members = false;
        self.rooms.member = None;
        self.rooms.confirm = None;
        self.rooms.all_pinned = false;
        self.search_reload = false;
        self.typing_idle = None;
        self.mention_at = None;
        self.mentions.clear();
        self.emoji = None;
        self.menu = None;
    }

    fn back_target(&self, cx: &gpui::App) -> Option<BackTarget> {
        let chat = self.chat.read(cx);
        let signed_in = chat.signed_in().next().is_some();
        if self.viewing() {
            Some(BackTarget::Viewer)
        } else if signed_in && self.security.read(cx).dialog_account(chat).is_some() {
            Some(BackTarget::Security)
        } else if signed_in && self.settings.read(cx).is_open() {
            Some(BackTarget::Settings)
        } else if signed_in && self.rooms.report.is_some() {
            Some(BackTarget::Report)
        } else if !signed_in || self.adding_account {
            if self.login.read(cx).pending {
                Some(BackTarget::SignIn)
            } else {
                signed_in.then_some(BackTarget::AddAccount)
            }
        } else if chat.active_conversation.is_some() {
            Some(BackTarget::Chat)
        } else if chat.directory.is_some() {
            Some(BackTarget::Directory)
        } else if chat.space_rooms.is_some() {
            Some(BackTarget::SpaceRooms)
        } else if self.confirm_sign_out {
            Some(BackTarget::SignOut)
        } else {
            self.add_box.map(|_| BackTarget::AddBox)
        }
    }

    fn system_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.back_target(cx) else {
            return;
        };
        window.blur(cx);
        match target {
            BackTarget::Viewer => self.close_viewer(cx),
            BackTarget::Security => self.security.update(cx, |panel, cx| panel.back(cx)),
            BackTarget::Settings => self.settings.update(cx, |panel, cx| panel.back(cx)),
            BackTarget::Report => self.rooms.report = None,
            BackTarget::Directory => self.chat.update(cx, |chat, cx| chat.close_directory(cx)),
            BackTarget::SignIn => self.login.update(cx, |login, cx| login.cancel_pending(cx)),
            BackTarget::AddAccount => self.adding_account = false,
            BackTarget::SignOut => self.confirm_sign_out = false,
            BackTarget::AddBox => self.add_box = None,
            BackTarget::SpaceRooms => self.chat.update(cx, |chat, cx| chat.close_space_rooms(cx)),
            BackTarget::Chat => {
                if self.emoji.is_some() {
                    self.emoji = None;
                } else if self.chat.read(cx).search.is_some() {
                    self.close_search(cx);
                } else if self.menu.is_some() {
                    self.menu = None;
                    self.confirm_delete = false;
                } else if self.jumped.is_some() {
                    self.jumped = None;
                } else if self.confirm_leave {
                    self.confirm_leave = false;
                } else if self.show_security {
                    self.show_security = false;
                } else if self.show_notify {
                    self.show_notify = false;
                } else if self.show_details && self.confirm_remove {
                    self.confirm_remove = false;
                } else if self.show_details && self.rooms.confirm.is_some() {
                    self.rooms.confirm = None;
                } else if self.show_details && self.rooms.member.is_some() {
                    self.rooms.member = None;
                } else if self.show_details {
                    self.toggle_details(window, cx);
                } else if self.media.recording() {
                    self.cancel_recording(cx);
                } else if self.editing.is_some() {
                    self.cancel_editing(window, cx);
                } else if self.replying_to.is_some() {
                    self.replying_to = None;
                } else {
                    self.back(window, cx);
                }
            }
        }
        cx.notify();
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chat = self.chat.read(cx);
        if chat.thread.is_some() || chat.thread_list.is_some() {
            self.close_thread(window, cx);
            return;
        }
        self.clear_conversation_ui();
        self.chat.update(cx, |chat, cx| chat.close_conversation(cx));
        self.shown.clear();
        self.timeline.reset(0);
        cx.notify();
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = self.composer.read(cx).value().trim().to_string();
        if body.is_empty() {
            return;
        }
        if let Some(id) = self.editing.take() {
            let unchanged = self.shown.iter().any(|m| m.id == id && m.body == body);
            if !unchanged {
                self.chat.update(cx, |chat, _| chat.edit_message(id, body));
            }
            self.chat.update(cx, |chat, _| chat.set_typing(false));
            let draft = self.editing_draft.take().unwrap_or_default();
            self.set_composer(draft, window, cx);
            self.mention_at = None;
            self.mentions.clear();
            cx.notify();
            return;
        }
        let reply_to = self.replying_to.take().map(|(id, _)| id);
        let mentions = mention::still_mentioned(&body, &std::mem::take(&mut self.mentions));
        self.mention_at = None;
        self.chat
            .update(cx, |chat, _| chat.send_text(body, reply_to, mentions));
        self.composer
            .update(cx, |s, cx| s.set_value("", window, cx));
        if let Some(key) = self.composer_target.clone() {
            self.chat.update(cx, |chat, _| chat.set_draft(key, ""));
        }
        self.jump_to_end();
    }

    /// Puts `text` in the composer, with the cursor after it.
    fn set_composer(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let end = text.len();
        self.composer.update(cx, |s, cx| {
            s.set_value(text, window, cx);
            s.set_selected_range(end..end, cx);
        });
    }

    /// The text the composer holds for its conversation: while an own
    /// message is edited, what it held before.
    fn written(&self, cx: &gpui::App) -> String {
        match &self.editing_draft {
            Some(draft) => draft.clone(),
            None => self.composer.read(cx).value().to_string(),
        }
    }

    /// Keeps the composer's text as the draft of its conversation.
    fn save_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.composer_target.clone() {
            let written = self.written(cx);
            self.chat
                .update(cx, |chat, _| chat.set_draft(key, &written));
        }
    }

    /// Once another conversation or thread is open, keeps what was written
    /// in the one before and brings back what was written in this one.
    fn follow_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.chat.read(cx).draft_key();
        if target == self.composer_target {
            return;
        }
        self.cancel_recording(cx);
        self.save_draft(cx);
        self.editing = None;
        self.editing_draft = None;
        self.mention_at = None;
        self.mentions.clear();
        let restored = target
            .as_ref()
            .and_then(|key| self.chat.read(cx).draft(key))
            .unwrap_or_default()
            .to_owned();
        self.composer_target = target;
        self.set_composer(restored, window, cx);
        // The empty composer says where the message goes.
        let hint = {
            let chat = self.chat.read(cx);
            let name = chat
                .active()
                .zip(chat.active_conversation.as_ref())
                .and_then(|(account, id)| account.conversations.get(id))
                .map(|c| c.name.clone());
            match (chat.thread.is_some(), name) {
                (true, _) => "Reply in the thread".to_owned(),
                (false, Some(name)) if !name.is_empty() => format!("Message {name}"),
                _ => "Message".to_owned(),
            }
        };
        self.composer
            .update(cx, |s, cx| s.set_placeholder(hint, window, cx));
        cx.notify();
    }

    /// Lets the user pick a file and sends it to the open conversation.
    fn attach(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.chat.read(cx).draft_key() else {
            return;
        };
        let picked = crate::pick_file(&self.hooks, "Send", cx);
        cx.spawn(async move |this, cx| {
            let path = match picked.await {
                Ok(Some(path)) => path,
                Ok(None) => return,
                Err(e) => {
                    let _ = this.update(cx, |this, cx| {
                        this.chat.update(cx, |chat, cx| {
                            chat.error = Some(format!("Could not open the file: {e:#}"));
                            cx.notify();
                        });
                    });
                    return;
                }
            };
            let _ = this.update(cx, |this, cx| {
                if this.chat.read(cx).draft_key().as_ref() != Some(&target) {
                    this.chat.update(cx, |chat, cx| {
                        chat.set_notice("Chat changed. File not sent.".into(), cx)
                    });
                    return;
                }
                this.chat.update(cx, |chat, _| chat.send_file(path));
                this.jump_to_end();
            });
        })
        .detach();
    }

    /// Sends files dropped on the conversation, or pasted into the composer.
    fn send_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if paths.is_empty() || self.chat.read(cx).draft_key().is_none() {
            return;
        }
        for path in paths.iter().filter(|p| anemo_core::fs::is_file(p)) {
            let path = path.clone();
            self.chat.update(cx, |chat, _| chat.send_file(path));
        }
        self.jump_to_end();
        cx.notify();
    }

    /// Sends what Paste would put in the composer when it is a file or a
    /// picture rather than text. Returns whether it did.
    fn paste_attachment(&mut self, cx: &mut Context<Self>) -> bool {
        if self.editing.is_some() {
            return false;
        }
        let Some(item) = cx.read_from_clipboard() else {
            return false;
        };
        let mut paths = Vec::new();
        for entry in item.entries() {
            match entry {
                gpui::ClipboardEntry::ExternalPaths(external) => {
                    paths.extend(external.paths().iter().cloned());
                }
                gpui::ClipboardEntry::Image(image) => {
                    let dir = self.chat.read(cx).media_dir().join("pasted");
                    let name = format!(
                        "pasted-{}.{}",
                        chrono::Local::now().format("%Y%m%d-%H%M%S"),
                        image.format.extension()
                    );
                    let path = dir.join(name);
                    let written = anemo_core::fs::create_dir_all(&dir)
                        .and_then(|()| anemo_core::fs::write(&path, &image.bytes));
                    match written {
                        Ok(()) => paths.push(path),
                        Err(e) => self.chat.update(cx, |chat, cx| {
                            chat.error = Some(format!("Could not paste the picture: {e}"));
                            cx.notify();
                        }),
                    }
                }
                gpui::ClipboardEntry::String(_) => {}
            }
        }
        if paths.is_empty() {
            return false;
        }
        self.send_paths(&paths, cx);
        true
    }

    /// Asks where to save a message's attachment, then saves it there. On
    /// Android, where nothing asks, it goes to the downloads.
    fn save(&mut self, message: &Message, cx: &mut Context<Self>) {
        let Some(attachment) = &message.attachment else {
            return;
        };
        if self.hooks.save_download.is_some() {
            let id = message.id.clone();
            let name = attachment.name.clone();
            self.chat.update(cx, |chat, cx| match chat.staging_path() {
                Ok(path) => {
                    self.downloads.insert(path.clone(), name);
                    chat.save_media(id, path);
                }
                Err(e) => {
                    chat.error = Some(format!("Could not save the file: {e}"));
                    cx.notify();
                }
            });
            return;
        }
        let directory = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(std::path::PathBuf::from)
            .map(|home| {
                let downloads = home.join("Downloads");
                if downloads.is_dir() { downloads } else { home }
            })
            .unwrap_or_default();
        let Some(target) = self.chat.read(cx).draft_key() else {
            return;
        };
        let event_id = message.event_id.clone();
        let picked = cx.prompt_for_new_path(&directory, Some(&attachment.name));
        let id = message.id.clone();
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = picked.await {
                let _ = this.update(cx, |this, cx| {
                    this.chat.update(cx, |chat, cx| {
                        if chat.draft_key().as_ref() == Some(&target)
                            && event_id.as_ref().is_none_or(|event| {
                                chat.active_timeline().is_some_and(|t| {
                                    t.messages()
                                        .iter()
                                        .any(|m| m.id == id && m.event_id.as_ref() == Some(event))
                                })
                            })
                        {
                            chat.save_media(id, path);
                        } else {
                            chat.set_notice("Chat changed. File not saved.".into(), cx);
                        }
                    });
                });
            }
        })
        .detach();
    }

    /// Asks for push endpoints for the signed-in accounts, and gives up
    /// those of accounts signed out.
    fn update_push(&mut self, cx: &mut Context<Self>) {
        let Some(push) = &self.hooks.push else {
            return;
        };
        let wanted: HashSet<AccountId> = self
            .chat
            .read(cx)
            .signed_in()
            .map(|a| a.id.clone())
            .collect();
        for account in wanted.difference(&self.pushing) {
            (push.register)(&account.0, true);
        }
        for account in self.pushing.difference(&wanted) {
            (push.register)(&account.0, false);
        }
        self.pushing = wanted;
    }

    /// A file is saved: tells the user, once on Android it is in the
    /// downloads.
    fn saved(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.media_saved(&path, cx) {
            return;
        }
        let (Some(name), Some(publish)) = (
            self.downloads.remove(&path),
            self.hooks.save_download.clone(),
        ) else {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.chat
                .update(cx, |chat, cx| chat.set_notice(format!("Saved {name}"), cx));
            return;
        };
        let published = cx.background_executor().spawn(async move {
            let result = publish(&path, &name);
            let _ = anemo_core::fs::remove_file(&path);
            result.map(|place| format!("Saved {name} to {place}"))
        });
        cx.spawn(async move |this, cx| {
            let result = published.await;
            let _ = this.update(cx, |this, cx| {
                this.chat.update(cx, |chat, cx| match result {
                    Ok(notice) => chat.set_notice(notice, cx),
                    Err(e) => {
                        chat.error = Some(format!("Could not save the file: {e}"));
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// Puts an own message's text in the composer to correct it.
    fn start_editing(&mut self, message: &Message, window: &mut Window, cx: &mut Context<Self>) {
        self.replying_to = None;
        if self.editing_draft.is_none() {
            self.editing_draft = Some(self.composer.read(cx).value().to_string());
        }
        self.editing = Some(message.id.clone());
        // An action keeps its command, so it stays one.
        let body = match message.kind {
            MessageKind::Emote => format!("/me {}", message.body),
            _ => message.body.clone(),
        };
        self.composer
            .update(cx, |s, cx| s.set_value(body, window, cx));
        self.close_message_menu(cx);
        self.composer.update(cx, |s, cx| s.focus(window, cx));
    }

    fn cancel_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.take().is_some() {
            let draft = self.editing_draft.take().unwrap_or_default();
            self.set_composer(draft, window, cx);
        }
        cx.notify();
    }

    fn toggle_decryption_help(&mut self, id: &str, cx: &mut Context<Self>) {
        let previous = self.decryption_help.take();
        if previous.as_deref() != Some(id) {
            self.decryption_help = Some(id.to_owned());
        }
        for key in previous.iter().chain(self.decryption_help.iter()) {
            if let Some(index) = self.shown.iter().position(|m| &m.id == key) {
                self.timeline.remeasure_items(index..index + 1);
            }
        }
        cx.notify();
    }

    fn cancel_delete(&mut self, cx: &mut Context<Self>) {
        self.confirm_delete = false;
        cx.notify();
    }

    fn delete(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.chat
            .update(cx, |chat, _| chat.delete_message(id.clone()));
        if self.editing.as_ref() == Some(&id) {
            self.cancel_editing(window, cx);
        }
        self.close_message_menu(cx);
    }

    /// Reports typing while the composer has text, until a pause, and in
    /// group chats looks up the members an "@name" may mean.
    fn composer_changed(&mut self, cx: &mut Context<Self>) {
        let (text, cursor) = {
            let composer = self.composer.read(cx);
            (composer.value().to_string(), composer.cursor())
        };
        let chat = self.chat.read(cx);
        let group = chat
            .active()
            .zip(chat.active_conversation.as_ref())
            .and_then(|(account, id)| account.conversations.get(id))
            .is_some_and(|c| c.kind == ConversationKind::Group);
        let found = if group {
            mention::query_at(&text, cursor)
        } else {
            None
        };
        if let Some((_, query)) = &found
            && self.mention_at.as_ref().map(|(_, q)| q) != Some(query)
        {
            let query = query.clone();
            self.chat.update(cx, |chat, _| chat.find_members(query));
        }
        self.mention_at = found;
        cx.notify();
        let typing = !text.trim().is_empty();
        self.chat.update(cx, |chat, _| chat.set_typing(typing));
        self.typing_idle = typing.then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(TYPING_IDLE).await;
                let _ = this.update(cx, |this, cx| {
                    this.chat.update(cx, |chat, _| chat.set_typing(false));
                });
            })
        });
    }

    /// The members found for the "@name" being typed.
    fn mention_choices(&self, cx: &gpui::App) -> Vec<Member> {
        self.mention_at
            .as_ref()
            .map(|(_, query)| self.chat.read(cx).member_matches(query).to_vec())
            .unwrap_or_default()
    }

    /// Puts `member`'s name in place of the "@name" being typed, to
    /// mention them when the message is sent.
    fn pick_mention(&mut self, member: Member, window: &mut Window, cx: &mut Context<Self>) {
        let Some((range, _)) = self.mention_at.take() else {
            return;
        };
        let name = format!("{} ", member.name);
        self.composer.update(cx, |composer, cx| {
            composer.set_selected_range(range, cx);
            composer.replace(name, window, cx);
            composer.focus(window, cx);
        });
        if !self.mentions.iter().any(|m| m.id == member.id) {
            self.mentions.push(member);
        }
        cx.notify();
    }

    /// Opens a message's menu at `at`, as a right click or a held touch
    /// asks.
    fn open_message_menu(&mut self, id: String, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.selected = Some(id);
        self.jumped = None;
        self.confirm_delete = false;
        self.emoji = None;
        self.menu = Some((MenuKind::Message, Bounds::new(at, Default::default())));
        cx.notify();
    }

    fn close_message_menu(&mut self, cx: &mut Context<Self>) {
        if self.menu.is_some_and(|(kind, _)| kind == MenuKind::Message) {
            self.menu = None;
        }
        self.confirm_delete = false;
        cx.notify();
    }

    /// Whether `id`'s menu is open.
    fn menu_open_for(&self, id: &str) -> bool {
        self.menu.is_some_and(|(kind, _)| kind == MenuKind::Message)
            && self.selected.as_deref() == Some(id)
    }

    fn react(&mut self, id: String, key: String, cx: &mut Context<Self>) {
        self.chat
            .update(cx, |chat, _| chat.toggle_reaction(id.clone(), key));
        self.close_message_menu(cx);
    }

    fn reply_to(&mut self, message: &Message, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            self.cancel_editing(window, cx);
        }
        self.replying_to = Some((
            message.id.clone(),
            ReplyPreview {
                sender_name: message.sender_name.clone(),
                body: message.body.clone(),
            },
        ));
        self.close_message_menu(cx);
        self.composer.update(cx, |s, cx| s.focus(window, cx));
    }

    fn add_box_input(&self, kind: AddBox) -> &Entity<InputState> {
        match kind {
            AddBox::Room => &self.join_input,
            AddBox::Contact => &self.contact_input,
            AddBox::Create => &self.create_name_input,
        }
    }

    /// An example address on the active account's network.
    fn address_hint(&self, cx: &gpui::App) -> &'static str {
        match self.chat.read(cx).active().map(|a| a.protocol) {
            Some(Protocol::Matrix) => "@friend:example.org",
            _ => "friend@example.org",
        }
    }

    fn toggle_add_box(&mut self, kind: AddBox, window: &mut Window, cx: &mut Context<Self>) {
        self.add_box = (self.add_box != Some(kind)).then_some(kind);
        if self.add_box.is_some() {
            let hint = self.address_hint(cx);
            match kind {
                AddBox::Contact => self
                    .contact_input
                    .update(cx, |s, cx| s.set_placeholder(hint, window, cx)),
                AddBox::Create => self
                    .create_invite_input
                    .update(cx, |s, cx| s.set_placeholder(hint, window, cx)),
                AddBox::Room => {}
            }
            self.add_box_input(kind)
                .update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    /// Joins the room or adds the contact the box under the account header
    /// names.
    fn submit_add_box(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = self.add_box else {
            return;
        };
        let input = self.add_box_input(kind).clone();
        let target = input.read(cx).value().trim().to_string();
        if target.is_empty() {
            return;
        }
        self.chat.update(cx, |chat, _| match kind {
            AddBox::Room => chat.join(target),
            AddBox::Contact => chat.add_contact(target),
            AddBox::Create => {}
        });
        input.update(cx, |s, cx| s.set_value("", window, cx));
        self.add_box = None;
        cx.notify();
    }

    /// Creates the group chat the create box describes.
    fn submit_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.create_name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.create_name_input
                .update(cx, |s, cx| s.focus(window, cx));
            return;
        }
        let invite: Vec<String> = self
            .create_invite_input
            .read(cx)
            .value()
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|a| !a.is_empty())
            .map(str::to_owned)
            .collect();
        let private = self.create_private;
        self.chat
            .update(cx, |chat, _| chat.create_room(name, private, invite));
        for input in [&self.create_name_input, &self.create_invite_input] {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.add_box = None;
        cx.notify();
    }

    /// Asks whether to leave the open room: under its header or, where its
    /// details are open, at their foot.
    fn ask_to_leave(&mut self) {
        self.confirm_leave = true;
        if self.show_details {
            self.info_keep.handle.scroll_to_bottom();
        }
    }

    /// Opens or closes the open conversation's details, filled in with
    /// what it has now.
    fn toggle_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_details = !self.show_details;
        self.confirm_remove = false;
        self.confirm_leave = false;
        self.all_members = false;
        if self.show_details {
            self.show_security = false;
            self.show_notify = false;
            self.emoji = None;
            let (group, peer) = {
                let chat = self.chat.read(cx);
                let conversation = chat
                    .active()
                    .zip(chat.active_conversation.as_ref())
                    .and_then(|(account, id)| account.conversations.get(id));
                (
                    conversation.is_some_and(|c| c.kind == ConversationKind::Group && !c.pending()),
                    conversation.and_then(|c| c.peer.as_ref().map(|p| p.user_id.clone())),
                )
            };
            if group {
                self.chat.update(cx, |chat, _| chat.list_members());
            } else if let Some(peer) = peer {
                // A person's details show the rooms shared with them.
                self.chat.update(cx, |chat, _| chat.list_mutual_rooms(peer));
            }
            let chat = self.chat.read(cx);
            let name = chat
                .active()
                .zip(chat.active_conversation.as_ref())
                .and_then(|(account, id)| account.conversations.get(id))
                .map(|c| c.name.clone())
                .unwrap_or_default();
            let topic = chat
                .open_details()
                .and_then(|d| d.topic.clone())
                .unwrap_or_default();
            let nickname = chat
                .open_details()
                .and_then(|d| d.nickname.clone())
                .unwrap_or_default();
            let hint = self.address_hint(cx);
            self.rename_input
                .update(cx, |s, cx| s.set_value(name, window, cx));
            self.nick_input
                .update(cx, |s, cx| s.set_value(nickname, window, cx));
            self.topic_input
                .update(cx, |s, cx| s.set_value(topic, window, cx));
            self.invite_input.update(cx, |s, cx| {
                s.set_value("", window, cx);
                s.set_placeholder(hint, window, cx);
            });
        }
        cx.notify();
    }

    /// Sends one change from the details panel.
    fn submit_detail(&mut self, detail: Detail, window: &mut Window, cx: &mut Context<Self>) {
        let input = match detail {
            Detail::Name => &self.rename_input,
            Detail::Nickname => &self.nick_input,
            Detail::Topic => &self.topic_input,
            Detail::Invite => &self.invite_input,
        }
        .clone();
        let value = input.read(cx).value().trim().to_string();
        if value.is_empty() && detail != Detail::Topic {
            return;
        }
        self.chat.update(cx, |chat, _| match detail {
            Detail::Name => chat.rename(value),
            Detail::Nickname => chat.set_nickname(value),
            Detail::Topic => chat.set_topic(value),
            Detail::Invite => chat.invite(value),
        });
        if detail == Detail::Invite {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        cx.notify();
    }

    fn start_adding_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adding_account = true;
        self.login.update(cx, |login, cx| {
            login.reset(window, cx);
            login.can_cancel = true;
        });
        cx.notify();
    }

    // ── panes ──────────────────────────────────────────────────────────────

    /// Opens `kind`'s menu beside the button drawn at `at`, or closes it.
    fn toggle_menu(&mut self, kind: MenuKind, at: Bounds<Pixels>, cx: &mut Context<Self>) {
        self.menu = match self.menu {
            Some((open, _)) if open == kind => None,
            _ => Some((kind, at)),
        };
        cx.notify();
    }

    /// Under a conversation's header: an invitation to answer, the user's
    /// own request to join, the contact's request to add the user, or an
    /// offer to add them (XMPP).
    /// `own_verified` says whether this device may verify other people.
    fn render_contact_banner(
        &self,
        conversation: &Conversation,
        own_verified: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // The details, where they are open, ask themselves.
        let asked_in_details = self.show_details && !conversation.pending();
        let (tone, mark, text, actions) = if self.confirm_leave && !asked_in_details {
            let elsewhere = if self.chat.read(cx).capabilities().leaves_everywhere {
                " Your other devices leave it too."
            } else {
                ""
            };
            (
                Tone::Warning,
                Icon::DoorOpen,
                format!(
                    "Leave {}? You will stop getting its messages.{elsewhere}",
                    conversation.name
                ),
                vec![
                    button(
                        "leave-cancel",
                        "Cancel",
                        ButtonKind::Outline,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.confirm_leave = false;
                            cx.notify();
                        }),
                    ),
                    button(
                        "leave-confirm",
                        "Leave",
                        ButtonKind::Danger,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.confirm_leave = false;
                            this.chat.update(cx, |chat, _| chat.leave_conversation());
                        }),
                    ),
                ],
            )
        } else if let Some(invite) = &conversation.invite {
            let answer = |accept: bool| {
                cx.listener(move |this: &mut Self, _, _, cx| {
                    this.chat.update(cx, |chat, _| chat.answer_invite(accept))
                })
            };
            let direct = conversation.kind == ConversationKind::Direct;
            let text = match (&invite.inviter, direct) {
                (Some(inviter), true) => format!("{inviter} wants to chat with you."),
                (None, true) => format!("{} wants to chat with you.", conversation.name),
                (Some(inviter), false) => {
                    format!("{inviter} invited you to join {}.", conversation.name)
                }
                (None, false) => format!("You are invited to join {}.", conversation.name),
            };
            (
                Tone::Action,
                Icon::Inbox,
                text,
                vec![
                    button(
                        "invite-decline",
                        "Decline",
                        ButtonKind::Outline,
                        palette,
                        answer(false),
                    ),
                    button(
                        "invite-accept",
                        if direct { "Accept" } else { "Join" },
                        ButtonKind::Primary,
                        palette,
                        answer(true),
                    ),
                ],
            )
        } else if conversation.knocked {
            (
                Tone::Info,
                Icon::DoorOpen,
                format!(
                    "You asked to join {}. You can read and write here once a member lets you in.",
                    conversation.name
                ),
                vec![button(
                    "knock-cancel",
                    "Cancel request",
                    ButtonKind::Outline,
                    palette,
                    cx.listener(|this, _, _, cx| {
                        this.chat.update(cx, |chat, _| chat.leave_conversation());
                    }),
                )],
            )
        } else if conversation.contact_request {
            let answer = |accept: bool| {
                cx.listener(move |this: &mut Self, _, _, cx| {
                    this.chat
                        .update(cx, |chat, _| chat.answer_contact_request(accept))
                })
            };
            (
                Tone::Action,
                Icon::UserPlus,
                format!(
                    "{} wants to add you as a contact. If you accept, they can see when you’re online.",
                    conversation.id.0
                ),
                vec![
                    button(
                        "contact-decline",
                        "Decline",
                        ButtonKind::Outline,
                        palette,
                        answer(false),
                    ),
                    button(
                        "contact-accept",
                        "Accept",
                        ButtonKind::Primary,
                        palette,
                        answer(true),
                    ),
                ],
            )
        } else if let Some(peer) = conversation
            .peer
            .as_ref()
            .filter(|p| p.trust == IdentityTrust::Changed)
        {
            (
                Tone::Warning,
                Icon::ShieldAlert,
                format!(
                    "{}'s identity changed since you verified them. Verify them again, or \
                     withdraw the verification to keep chatting unverified.",
                    conversation.name
                ),
                self.identity_actions(peer, &conversation.name, own_verified, palette, cx),
            )
        } else if conversation.contact == Some(ContactStatus::NotAdded) {
            let address = conversation.id.0.clone();
            (
                Tone::Info,
                Icon::UserPlus,
                format!("{} is not in your contacts.", conversation.name),
                vec![button(
                    "contact-add",
                    "Add contact",
                    ButtonKind::Secondary,
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        let address = address.clone();
                        this.chat.update(cx, |chat, _| chat.add_contact(address))
                    }),
                )],
            )
        } else {
            return None;
        };
        Some(
            notice(
                tone,
                mark,
                text,
                actions.into_iter().map(|b| b.into_any_element()).collect(),
                palette,
            )
            .into_any_element(),
        )
    }

    /// People in the open chat whose identity changed: acknowledge it for
    /// someone who was not verified, or verify again or withdraw the
    /// verification for someone who was. A direct chat's peer whose
    /// verification broke has the contact banner instead.
    fn render_identity_changes(
        &self,
        conversation: &Conversation,
        own_verified: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let peer = conversation
            .peer
            .as_ref()
            .filter(|p| p.trust == IdentityTrust::Changed)
            .map(|p| p.user_id.clone());
        let changes: Vec<IdentityChange> = self
            .chat
            .read(cx)
            .open_identity_changes()
            .iter()
            .filter(|c| !(c.verified_before && peer.as_deref() == Some(c.user_id.as_str())))
            .cloned()
            .collect();
        if changes.is_empty() {
            return None;
        }
        let mut banner = div().flex().flex_col().flex_none();
        for (i, change) in changes.into_iter().enumerate() {
            let text = if change.verified_before {
                format!(
                    "{}'s identity changed since you verified them.",
                    change.name
                )
            } else {
                format!(
                    "{}'s identity was reset. This happens when they set up encryption \
                     again, or when someone tries to read their messages.",
                    change.name
                )
            };
            let mut actions = Vec::new();
            let user = change.user_id.clone();
            if change.verified_before {
                actions.push(button(
                    ("identity-change-withdraw", i),
                    "Withdraw verification",
                    ButtonKind::Outline,
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        let user = user.clone();
                        this.chat
                            .update(cx, |chat, _| chat.withdraw_verification(user))
                    }),
                ));
                if own_verified {
                    let (user, name) = (change.user_id.clone(), change.name.clone());
                    actions.push(button(
                        ("identity-change-verify", i),
                        "Verify again",
                        ButtonKind::Primary,
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            let (user, name) = (user.clone(), name.clone());
                            this.chat
                                .update(cx, |chat, cx| chat.verify_user(user, name, cx))
                        }),
                    ));
                }
            } else {
                actions.push(button(
                    ("identity-change-ok", i),
                    "OK",
                    ButtonKind::Outline,
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        let user = user.clone();
                        this.chat.update(cx, |chat, _| chat.accept_identity(user))
                    }),
                ));
            }
            banner = banner.child(notice(
                if change.verified_before {
                    Tone::Warning
                } else {
                    Tone::Info
                },
                Icon::ShieldAlert,
                text,
                actions.into_iter().map(|b| b.into_any_element()).collect(),
                palette,
            ));
        }
        Some(banner.into_any_element())
    }

    /// What can be done about a direct chat peer's identity: verify them,
    /// once this device is verified, or withdraw a verification their
    /// changed identity broke.
    fn identity_actions(
        &self,
        peer: &PeerIdentity,
        name: &str,
        can_verify: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Vec<crate::motion::HoverFade<gpui_base::Button>> {
        let mut actions = Vec::new();
        if peer.trust == IdentityTrust::Changed {
            let user = peer.user_id.clone();
            actions.push(button(
                "identity-withdraw",
                "Withdraw verification",
                ButtonKind::Outline,
                palette,
                cx.listener(move |this, _, _, cx| {
                    let user = user.clone();
                    this.chat
                        .update(cx, |chat, _| chat.withdraw_verification(user))
                }),
            ));
        }
        if can_verify && peer.trust != IdentityTrust::Verified {
            let (user, name) = (peer.user_id.clone(), name.to_owned());
            actions.push(button(
                "identity-verify",
                if peer.trust == IdentityTrust::Changed {
                    "Verify again".to_owned()
                } else {
                    format!("Verify {name}")
                },
                ButtonKind::Primary,
                palette,
                cx.listener(move |this, _, _, cx| {
                    let (user, name) = (user.clone(), name.clone());
                    this.chat
                        .update(cx, |chat, cx| chat.verify_user(user, name, cx))
                }),
            ));
        }
        actions
    }

    /// The identity panel under a Matrix direct chat's header.
    fn render_identity(
        &self,
        peer: &PeerIdentity,
        name: &str,
        own_verified: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let status = match peer.trust {
            IdentityTrust::Verified => format!(
                "You verified {name} ({}). Anemo will warn you if their identity changes.",
                peer.user_id
            ),
            IdentityTrust::Unverified => format!(
                "{name} ({}) is not verified. Compare emojis with them, in person or on a \
                 call, to make sure your messages reach them and no one else.",
                peer.user_id
            ),
            IdentityTrust::Changed => format!(
                "{name}'s identity ({}) changed since you verified them. This happens when \
                 they reset their encryption, or when someone tries to read their messages.",
                peer.user_id
            ),
        };
        let (mark, color) = match peer.trust {
            IdentityTrust::Verified => (Icon::ShieldCheck, palette.brand),
            IdentityTrust::Unverified => (Icon::Shield, palette.muted_foreground),
            IdentityTrust::Changed => (Icon::ShieldAlert, palette.destructive),
        };
        // A changed identity's banner has the actions already.
        let actions = if peer.trust == IdentityTrust::Changed {
            Vec::new()
        } else {
            self.identity_actions(peer, name, own_verified, palette, cx)
        };
        div()
            .id("identity-panel")
            .flex()
            .flex_col()
            .flex_none()
            .gap_3()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_3()
                    // The close button under the header's last one.
                    .mr(button_inset(8.) - px(16.))
                    .child(icon(mark, 18., color).flex_none())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .t_small()
                            .text_color(palette.foreground)
                            .child(status),
                    )
                    .child(
                        icon_button_in(
                            "identity-close",
                            Icon::X,
                            16.,
                            palette.muted_foreground,
                            "Close",
                            palette,
                            cx.listener(|this, _, _, cx| {
                                this.show_security = false;
                                cx.notify();
                            }),
                        )
                        // Centred on the first line without making it taller.
                        .my((px(18.) - target_size(32.)) / 2.),
                    ),
            )
            .when(
                !own_verified && peer.trust != IdentityTrust::Verified,
                |d| {
                    d.child(
                        div()
                            // Past the icon and its gap.
                            .pl(px(30.))
                            .t_meta()
                            .text_color(palette.muted_foreground)
                            .child("Verify this device first; then you can verify others."),
                    )
                },
            )
            .when(!actions.is_empty(), |d| {
                d.child(div().flex().justify_end().gap_2().children(actions))
            })
    }

    /// The open conversation's notification level, to choose from, in a
    /// strip under its header.
    fn render_notify(
        &self,
        conversation: &Conversation,
        protocol: Protocol,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("notify-panel")
            .flex()
            .flex_col()
            .flex_none()
            .gap_1()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .child(
                div()
                    .flex()
                    .items_center()
                    // The close button under the header's last one.
                    .mr(button_inset(8.) - px(16.))
                    .child(
                        div()
                            .flex_1()
                            .t_small()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.foreground)
                            .child("Notifications"),
                    )
                    .child(icon_button_in(
                        "notify-close",
                        Icon::X,
                        16.,
                        palette.muted_foreground,
                        "Close",
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.show_notify = false;
                            cx.notify();
                        }),
                    )),
            )
            .child(self.notify_choices(conversation, protocol, palette, cx))
    }

    /// The box for creating a group chat: its name, who may join, and
    /// whom to invite.
    fn render_create_box(
        &self,
        protocol: Protocol,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let mut choices = div().flex().flex_wrap().gap_2();
        for (private, label) in [(true, "Private"), (false, "Public")] {
            let mut chip = action_chip(format!("create-{label}"), label, None, palette);
            if self.create_private == private {
                chip = chip
                    .colors(palette.primary, palette.primary_hover)
                    .press(palette.primary_pressed)
                    .text_color(palette.primary_foreground);
            }
            choices = choices.child(chip.on_click(cx.listener(move |this, _, _, cx| {
                this.create_private = private;
                cx.notify();
            })));
        }
        let explanation = match (self.create_private, protocol) {
            (true, Protocol::Matrix) => {
                "Only people you invite can join, and messages are \
                                         end-to-end encrypted."
            }
            (true, Protocol::Xmpp) => {
                "Only members can join, and everyone sees each other's \
                                       address, so messages can be encrypted with OMEMO."
            }
            (false, Protocol::Matrix) => "Anyone with the room's address can join.",
            (false, Protocol::Xmpp) => "Anyone can find the room on your server and join it.",
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(text_field(
                "create-name",
                "Group chat name",
                &self.create_name_input,
                palette,
                window,
                cx,
            ))
            .child(choices)
            .child(
                div()
                    .t_meta()
                    .text_color(palette.muted_foreground)
                    .child(explanation),
            )
            .child(text_field(
                "create-invite",
                "Invite (optional; separate with commas)",
                &self.create_invite_input,
                palette,
                window,
                cx,
            ))
            .children(
                protocol
                    .capabilities()
                    .user_directory
                    .then(|| {
                        self.render_user_matches(
                            &self.create_invite_input,
                            "create-invite-match",
                            palette,
                            cx,
                            |this, member, window, cx| {
                                let input = this.create_invite_input.clone();
                                rooms::complete_address(&input, &member.id, window, cx);
                            },
                        )
                    })
                    .flatten(),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button(
                            "create-cancel",
                            "Cancel",
                            ButtonKind::Secondary,
                            palette,
                            cx.listener(|this, _, _, cx| {
                                this.add_box = None;
                                cx.notify();
                            }),
                        )
                        .flex_1(),
                    )
                    .child(
                        button(
                            "create-submit",
                            "Create",
                            ButtonKind::Primary,
                            palette,
                            cx.listener(|this, _, window, cx| this.submit_create(window, cx)),
                        )
                        .flex_1(),
                    ),
            )
    }

    /// The encryption panel under a chat's header: the switch, this
    /// device's fingerprint, and the devices messages are encrypted for.
    /// `group` for a room, whose members' devices are listed; `own` is the
    /// user's address.
    fn render_encryption(
        &self,
        security: ConversationSecurity,
        name: &str,
        group: bool,
        own: &str,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let enabled = security.enabled;
        let status = match (enabled, security.available, group) {
            (true, true, false) => {
                format!("Messages to {name} are end-to-end encrypted with OMEMO.")
            }
            (true, true, true) => {
                format!("Messages in {name} are end-to-end encrypted with OMEMO for its members.")
            }
            (true, false, false) => format!(
                "Encryption is on, but {name} has no OMEMO devices now, so messages cannot \
                 be sent. Turn it off to send them unencrypted."
            ),
            (true, false, true) => format!(
                "Encryption is on, but no member of {name} has OMEMO devices now, so messages \
                 cannot be sent. Turn it off to send them unencrypted."
            ),
            (false, true, false) => format!("Messages to {name} are not end-to-end encrypted."),
            (false, true, true) => format!("Messages in {name} are not end-to-end encrypted."),
            (false, false, false) => {
                format!("{name} has not published OMEMO keys, so messages cannot be encrypted yet.")
            }
            (false, false, true) => format!(
                "No member of {name} has published OMEMO keys, so messages cannot be encrypted \
                 yet."
            ),
        };
        let muted = palette.muted_foreground;
        let mono = gpui_base::Theme::global(cx).tokens.typography.mono.clone();
        let total = security.devices.len();
        let verified = security
            .devices
            .iter()
            .filter(|d| d.trust == KeyTrust::Verified)
            .count();
        let undecided = security
            .devices
            .iter()
            .filter(|d| d.active && d.trust == KeyTrust::Undecided)
            .count();
        let summary = match total {
            0 => "No devices known yet".to_owned(),
            1 => format!("1 device · {verified} verified"),
            n => format!("{n} devices · {verified} verified"),
        };
        let mut devices = div().flex().flex_col().gap_3();
        for device in security.devices.iter().filter(|_| self.show_devices) {
            let owner = if device.owner == own {
                "Your other device".to_owned()
            } else if group {
                format!("{}'s device", device.owner)
            } else {
                format!("{name}'s device")
            };
            let mut label = owner;
            if !device.active {
                label.push_str(" · no longer in use");
            }
            let key = format!("{}/{}", device.owner, device.device);
            let mut chips = div().flex().flex_none().gap_1();
            if device.fingerprint.is_some() {
                for (trust, text) in [
                    (KeyTrust::Verified, "Verify"),
                    (KeyTrust::Untrusted, "Distrust"),
                ] {
                    if device.trust == trust {
                        continue;
                    }
                    let (owner, id) = (device.owner.clone(), device.device.clone());
                    let danger = trust == KeyTrust::Untrusted;
                    chips = chips.child(
                        action_chip(format!("trust-{text}-{key}"), text, None, palette)
                            .when(danger, |d| {
                                d.text_color(palette.destructive)
                                    .border_color(palette.destructive.opacity(0.4))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let (owner, id) = (owner.clone(), id.clone());
                                this.chat
                                    .update(cx, |chat, _| chat.set_key_trust(owner, id, trust));
                            })),
                    );
                }
            }
            let (mark, mark_color) = match device.trust {
                KeyTrust::Verified => (Icon::ShieldCheck, palette.brand),
                KeyTrust::Untrusted => (Icon::ShieldX, palette.destructive),
                _ => (Icon::Shield, muted),
            };
            devices = devices.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .when(!device.active, |d| d.opacity(0.6))
                    .child(icon(mark, 18., mark_color))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .t_meta()
                                    .text_color(muted)
                                    .child(format!("{label} · {}", trust_label(device.trust))),
                            )
                            .child(
                                selectable(
                                    gpui::ElementId::Name(format!("fingerprint-{key}").into()),
                                    match &device.fingerprint {
                                        Some(f) => group_fingerprint(f),
                                        None => "Key not fetched yet".to_owned(),
                                    },
                                )
                                .when(device.fingerprint.is_some(), |d| {
                                    d.font_family(mono.clone())
                                })
                                .t_meta()
                                .text_color(palette.foreground),
                            ),
                    )
                    .child(chips),
            );
        }

        // Working encryption needs no more than a line; turning it off is
        // rare and waits in the expanded part. When it is off or cannot work,
        // the whole story and the way to turn it on lead.
        let healthy = enabled && security.available;
        let headline = if healthy {
            "End-to-end encrypted with OMEMO".to_owned()
        } else {
            status
        };
        let turn_on = (!enabled && !self.confirm_encryption_off).then(|| {
            button(
                "encryption-toggle",
                "Turn on",
                ButtonKind::Primary,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.chat.update(cx, |chat, _| chat.set_encryption(true));
                }),
            )
        });
        let turn_off = (enabled && !self.confirm_encryption_off).then(|| {
            button(
                "encryption-toggle",
                "Turn off encryption…",
                ButtonKind::Ghost,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.confirm_encryption_off = true;
                    this.show_devices = true;
                    cx.notify();
                }),
            )
            .text_color(palette.destructive)
            .h(target_size(32.))
        });
        let show_devices = self.show_devices;
        let hover = palette.accent;
        // Past the icons (18px and a 12px gap) that lead the other lines.
        let text_inset = 30.;
        let own_fingerprint = div()
            .flex()
            .flex_col()
            .pl(px(text_inset))
            .gap(px(2.))
            .child(
                div()
                    .t_meta()
                    .text_color(muted)
                    .child(format!("This device · {}", security.own_device)),
            )
            .child(
                selectable(
                    "own-fingerprint",
                    group_fingerprint(&security.own_fingerprint),
                )
                .font_family(mono)
                .t_meta()
                .text_color(palette.foreground),
            );

        div()
            .id("encryption-panel")
            .flex()
            .flex_col()
            .flex_none()
            .gap_3()
            .px_4()
            .py_2()
            .max_h(px(380.))
            .overflow_y_scroll()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .child(
                div()
                    .flex()
                    .items_center()
                    // With the button's own padding, the text starts where
                    // the devices' does below.
                    .gap_1()
                    // The close button under the header's last one.
                    .mr(button_inset(8.) - px(16.))
                    .child(icon(
                        if enabled { Icon::Lock } else { Icon::LockOpen },
                        18.,
                        if healthy {
                            palette.brand
                        } else {
                            palette.warning
                        },
                    ))
                    .child(
                        Button::new("devices-toggle")
                            .hover_fade(gpui::transparent_black(), hover)
                            .accessibility_label(if show_devices {
                                "Hide keys and devices"
                            } else {
                                "Show keys and devices"
                            })
                            .flex()
                            .items_center()
                            .justify_start()
                            .gap_2()
                            .flex_1()
                            .min_w_0()
                            .min_h(target_size(40.))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_devices = !this.show_devices;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .t_small()
                                            .text_color(palette.foreground)
                                            .child(headline),
                                    )
                                    .child(div().t_meta().text_color(muted).child(summary)),
                            )
                            .when(undecided > 0, |d| {
                                d.child(badge(
                                    format!("{undecided} new"),
                                    palette.warning,
                                    palette.background,
                                ))
                            })
                            .child(icon(
                                if show_devices {
                                    Icon::ChevronUp
                                } else {
                                    Icon::ChevronDown
                                },
                                16.,
                                muted,
                            )),
                    )
                    .children(turn_on.map(|b| b.mr_1()))
                    .child(icon_button_in(
                        "encryption-close",
                        Icon::X,
                        16.,
                        muted,
                        "Close",
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.show_security = false;
                            this.confirm_encryption_off = false;
                            cx.notify();
                        }),
                    )),
            )
            .when(show_devices, |d| {
                d.child(own_fingerprint)
                    .when(total > 0, |d| d.child(devices))
                    .child(div().pl(px(text_inset)).t_meta().text_color(muted).child(format!(
                        "Compare these fingerprints with the ones {name}'s devices show, then \
                     verify them. Once a device is verified, new ones aren't encrypted for \
                     until you verify them too."
                    )))
                    // Its label, not its edge, on the texts' line.
                    .children(turn_off.map(|b| div().flex().pl(px(text_inset - 12.)).child(b)))
            })
            .when(self.confirm_encryption_off, |d| {
                d.child(self.render_encryption_confirm(palette, cx))
            })
    }

    /// The question before encryption is turned off.
    fn render_encryption_confirm(&self, palette: &Palette, cx: &Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_2()
            .gap_y_3()
            .p_3()
            .rounded(px(10.))
            .bg(palette.warning.opacity(0.12))
            .child(
                div()
                    .flex_1()
                    .min_w(px(200.))
                    .t_small()
                    .text_color(palette.foreground)
                    .child(
                        "Turn off encryption? What you send from now on can be read on the \
                         servers it passes through.",
                    ),
            )
            // Together, so neither wraps without the other.
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap_2()
                    .ml_auto()
                    .child(button(
                        "encryption-off-cancel",
                        "Keep it on",
                        ButtonKind::Outline,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.confirm_encryption_off = false;
                            cx.notify();
                        }),
                    ))
                    .child(button(
                        "encryption-off",
                        "Turn off",
                        ButtonKind::Danger,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.confirm_encryption_off = false;
                            this.chat.update(cx, |chat, _| chat.set_encryption(false));
                        }),
                    )),
            )
            .into_any_element()
    }

    fn render_chat(
        &self,
        palette: &Palette,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let send_hover = palette.primary_hover;
        let written = !self.composer.read(cx).value().trim().is_empty();
        // With nothing typed, the button records a voice message instead.
        let voice = self.hooks.audio.is_some() && self.editing.is_none() && !written;
        let chat = self.chat.read(cx);
        let Some(account) = chat.active() else {
            return self
                .render_placeholder(palette, false, cx)
                .into_any_element();
        };
        let Some(conversation) = chat
            .active_conversation
            .as_ref()
            .and_then(|id| account.conversations.get(id))
            .cloned()
        else {
            return self
                .render_placeholder(palette, true, cx)
                .into_any_element();
        };
        let details = account.details.get(&conversation.id).cloned();
        let protocol = account.protocol;
        let pending = conversation.pending();
        if self.show_details && !pending {
            let info = self.render_info(
                &conversation,
                details.as_ref(),
                protocol,
                narrow,
                palette,
                window,
                cx,
            );
            use gpui::AnimationExt as _;
            if narrow {
                // On phones the details slide in over the conversation.
                return div()
                    .relative()
                    .size_full()
                    .child(info)
                    .with_animation(
                        gpui::ElementId::Name(format!("info-open-{}", conversation.id).into()),
                        gpui::Animation::new(Duration::from_millis(220))
                            .with_easing(crate::motion::ease_out),
                        |d, t| d.opacity(0.4 + 0.6 * t).left(px(48. * (1. - t))),
                    )
                    .into_any_element();
            }
            // Beside the conversation, the details panel eases in from the
            // right edge.
            let info = div()
                .relative()
                .flex_none()
                .h_full()
                .child(info)
                .with_animation(
                    gpui::ElementId::Name(format!("info-open-{}", conversation.id).into()),
                    gpui::Animation::new(Duration::from_millis(200))
                        .with_easing(crate::motion::ease_out),
                    |d, t| d.opacity(t).left(px(24. * (1. - t))),
                );
            let pane = self.render_chat_column(
                &conversation,
                details,
                palette,
                narrow,
                written,
                voice,
                send_hover,
                window,
                cx,
            );
            return switch_fade(
                &conversation.id,
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(pane)
                    .child(info),
            );
        }
        let pane = self.render_chat_column(
            &conversation,
            details,
            palette,
            narrow,
            written,
            voice,
            send_hover,
            window,
            cx,
        );
        if narrow {
            // On phones the conversation slides in over the list.
            use gpui::AnimationExt as _;
            return div()
                .relative()
                .size_full()
                .child(pane)
                .with_animation(
                    gpui::ElementId::Name(format!("chat-open-{}", conversation.id).into()),
                    gpui::Animation::new(Duration::from_millis(220))
                        .with_easing(crate::motion::ease_out),
                    |d, t| d.opacity(0.4 + 0.6 * t).left(px(48. * (1. - t))),
                )
                .into_any_element();
        }
        let members = self
            .members_shown(zoom::viewport_width(window), cx)
            .then(|| self.render_members(palette, window, cx));
        switch_fade(
            &conversation.id,
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(pane)
                .children(members),
        )
    }

    /// Whether the member list shows beside the open conversation, in a
    /// window `width` wide.
    fn members_shown(&self, width: f32, cx: &gpui::App) -> bool {
        if width < MEMBERS_LAYOUT || !self.show_members || self.show_details {
            return false;
        }
        let chat = self.chat.read(cx);
        chat.thread.is_none()
            && chat
                .active()
                .zip(chat.active_conversation.as_ref())
                .and_then(|(account, id)| account.conversations.get(id))
                .is_some_and(|c| c.kind == ConversationKind::Group && !c.pending())
    }

    #[allow(clippy::too_many_arguments)]
    fn render_chat_column(
        &self,
        conversation: &Conversation,
        details: Option<ConversationDetails>,
        palette: &Palette,
        narrow: bool,
        written: bool,
        voice: bool,
        send_hover: Hsla,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let emoji_shown = crate::motion::presence(
            "emoji-picker",
            self.emoji.is_some(),
            Duration::from_millis(200),
            window,
            cx,
        );
        let chat = self.chat.read(cx);
        let Some(account) = chat.active() else {
            return div().into_any_element();
        };
        if let Some(list) = &chat.thread_list {
            return self.render_threads(conversation, list, narrow, palette, cx);
        }
        if let Some(search) = &chat.search {
            return self.render_search(conversation, search, palette, window, cx);
        }
        let conversation = conversation.clone();
        let timeline = chat.active_timeline();
        let loading = timeline.is_some_and(|t| t.loading_older);
        let at_start = timeline.is_some_and(|t| t.at_start);
        let empty = timeline.is_none_or(|t| t.is_empty());
        let typing = timeline.and_then(|t| typing_line(&t.typing));
        let security = chat.open_security().cloned();
        let keyboard = self.hooks.keyboard_height();
        let group = conversation.kind == ConversationKind::Group;
        // A Matrix direct chat shows the person's ID rather than the room's,
        // which before joining only the invitation knows.
        let invited_by = conversation
            .invite
            .as_ref()
            .filter(|_| conversation.kind == ConversationKind::Direct)
            .and_then(|i| i.inviter_address.as_deref());
        let address = conversation
            .peer
            .as_ref()
            .map(|p| p.user_id.as_str())
            .or(invited_by)
            .unwrap_or(conversation.id.0.as_str());
        let topic = details.as_ref().and_then(|d| d.topic.clone());
        let members = chat.open_members().map(<[_]>::len);
        // A room's own ID means nothing to people: the topic, else how many
        // are in it. A person's address does, so it stays.
        let subtitle = if group {
            topic
                .or_else(|| {
                    members.map(|n| match n {
                        1 => "1 member".to_owned(),
                        n => format!("{n} members"),
                    })
                })
                .unwrap_or_default()
        } else {
            // Someone without a name shows by address already: the line
            // under it does not repeat it.
            let address = (address != conversation.name).then_some(address);
            let parts: Vec<String> = match (conversation.presence, conversation.contact) {
                // What the person says they are up to says more than where.
                (Some(presence), _) => match &conversation.status {
                    Some(status) => vec![format!("{} · {status}", presence.label())],
                    None => vec![presence.label().to_owned()],
                },
                (None, Some(ContactStatus::Requested)) => vec!["Contact request sent".to_owned()],
                _ => Vec::new(),
            }
            .into_iter()
            .chain(address.map(str::to_owned))
            .collect();
            parts.join(" · ")
        };
        let own_id = account.user_id.clone();
        let protocol = account.protocol;
        let in_thread = chat.thread.is_some();
        let own_verified = account
            .encryption
            .is_some_and(|e| e.device == DeviceTrust::Verified);
        let header_image = account.avatar_image(conversation.avatar.as_deref());
        let contact_banner = self.render_contact_banner(&conversation, own_verified, palette, cx);
        let identity_banner =
            self.render_identity_changes(&conversation, own_verified, palette, cx);
        let room_banners = if in_thread || conversation.pending() {
            Vec::new()
        } else {
            self.render_room_banners(details.as_ref().and_then(|d| d.room.as_ref()), palette, cx)
        };
        // Until the user answers an invitation, or is let in, there is
        // nothing to show or send.
        let pending = conversation.pending();
        let choices = self.mention_choices(cx);
        let mention_list = (!choices.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .children(choices.into_iter().enumerate().map(|(ix, member)| {
                    // An XMPP occupant's address is just the room and nickname.
                    let address = (!member.id.ends_with(&format!("/{}", member.name)))
                        .then(|| member.id.clone());
                    div()
                        .id(("mention", ix))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover_fade(gpui::transparent_black(), palette.fill_hover)
                        .child(avatar(&member.id, &member.name, 24., palette))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .text_sm()
                                        .text_color(palette.foreground)
                                        .child(member.name.clone()),
                                )
                                .children(address.map(|address| {
                                    div()
                                        .truncate()
                                        .text_xs()
                                        .text_color(palette.muted_foreground)
                                        .child(address)
                                })),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.pick_mention(member.clone(), window, cx)
                        }))
                }))
        });
        let changed = conversation
            .peer
            .as_ref()
            .is_some_and(|p| p.trust == IdentityTrust::Changed);
        let clickable = !pending && !in_thread;
        let title = if in_thread {
            "Thread".to_owned()
        } else {
            conversation.name.clone()
        };
        let subtitle = if in_thread {
            conversation.name.clone()
        } else {
            subtitle
        };
        let lead = if group || in_thread {
            icon(
                if in_thread {
                    Icon::MessagesSquare
                } else if conversation.encrypted {
                    Icon::LockKeyhole
                } else {
                    Icon::Hash
                },
                20.,
                palette.faint,
            )
            .into_any_element()
        } else {
            with_status_dot(
                avatar_or_image(
                    header_image,
                    &conversation.id.0,
                    &conversation.name,
                    24.,
                    palette,
                ),
                24.,
                conversation.presence.map(|p| palette.presence(p)),
                palette.background,
            )
            .into_any_element()
        };
        let members_toggle = group
            && !in_thread
            && !pending
            && !self.show_details
            && zoom::viewport_width(window) >= MEMBERS_LAYOUT;
        let menu_anchor = crate::widgets::Anchor::default();
        let header = div()
            .flex()
            .items_center()
            .gap_1()
            .h(px(sidebar::HEADER_HEIGHT))
            .pl(if narrow || in_thread {
                button_inset(8.)
            } else {
                px(8.)
            })
            .pr(button_inset(8.))
            .flex_none()
            .border_b_1()
            .border_color(palette.border)
            .when(narrow || in_thread, |d| {
                d.child(icon_button_in(
                    "back",
                    Icon::ArrowLeft,
                    18.,
                    palette.muted_foreground,
                    if in_thread {
                        "Back to the conversation"
                    } else {
                        "Back"
                    },
                    palette,
                    cx.listener(|this, _, window, cx| this.back(window, cx)),
                ))
            })
            .child(
                Button::new("chat-title")
                    .hover_fade(
                        gpui::transparent_black(),
                        if clickable {
                            palette.fill_hover
                        } else {
                            gpui::transparent_black()
                        },
                    )
                    .accessibility_label(format!("{}: details", conversation.name))
                    .flex()
                    .items_center()
                    .justify_start()
                    .gap_2()
                    .min_w_0()
                    .flex_shrink_0()
                    .when(!narrow, |d| d.max_w(relative(0.5)))
                    .h(px(36.))
                    .px_2()
                    .rounded(px(6.))
                    .when(narrow, |d| d.flex_1())
                    .when(clickable, |d| {
                        d.cursor_pointer().on_click(
                            cx.listener(|this, _, window, cx| this.toggle_details(window, cx)),
                        )
                    })
                    .child(lead)
                    .child(title_lines(
                        title,
                        narrow.then(|| subtitle.clone()),
                        palette,
                    )),
            )
            .when(!narrow, |d| {
                d.child(beside_title(subtitle.clone(), palette))
            })
            .when(changed, |d| {
                d.child(icon_button_in(
                    "identity",
                    Icon::ShieldAlert,
                    18.,
                    palette.destructive,
                    "Identity changed",
                    palette,
                    cx.listener(|this, _, _, cx| {
                        this.show_security = !this.show_security;
                        cx.notify();
                    }),
                ))
            })
            .when(
                !narrow && protocol.features().threads && !in_thread && !pending,
                |d| {
                    d.child(icon_button_in(
                        "threads",
                        Icon::MessagesSquare,
                        18.,
                        if conversation.thread_unread.is_empty() {
                            palette.muted_foreground
                        } else {
                            palette.brand
                        },
                        "Threads",
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.leave_timeline(window, cx);
                            this.clear_conversation_ui();
                            this.chat
                                .update(cx, |chat, cx| chat.list_threads(false, cx));
                        }),
                    ))
                },
            )
            .when(members_toggle, |d| {
                let on = self.show_members;
                d.child(
                    icon_button_in(
                        "members",
                        Icon::Users,
                        18.,
                        if on {
                            palette.foreground
                        } else {
                            palette.muted_foreground
                        },
                        if on {
                            "Hide the member list"
                        } else {
                            "Show the member list"
                        },
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.show_members = !this.show_members;
                            this.load_members(cx);
                            cx.notify();
                        }),
                    )
                    .colors(
                        if on {
                            palette.fill_selected
                        } else {
                            gpui::transparent_black()
                        },
                        if on {
                            palette.fill_selected
                        } else {
                            palette.fill_hover
                        },
                    ),
                )
            })
            .when(!in_thread && !pending, |d| {
                d.child(icon_button_in(
                    "search",
                    Icon::Search,
                    18.,
                    palette.muted_foreground,
                    "Search this conversation",
                    palette,
                    cx.listener(|this, _, window, cx| this.open_search(window, cx)),
                ))
            })
            .when(!pending && !in_thread, |d| {
                let anchor = menu_anchor.clone();
                d.child(
                    icon_button_in(
                        "room-menu",
                        Icon::EllipsisVertical,
                        18.,
                        palette.muted_foreground,
                        "More",
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.toggle_menu(MenuKind::Room, anchor.bounds(), cx)
                        }),
                    )
                    .child(menu_anchor.mark()),
                )
            });

        let timeline_area = div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(
                list(
                    self.timeline.clone(),
                    cx.processor(|this, ix: usize, _window, cx| this.render_message(ix, cx)),
                )
                .size_full()
                // Space between the newest message and the composer.
                .pb_4(),
            )
            .when(loading && !pending, |d| {
                d.child(
                    div()
                        .absolute()
                        .top_2()
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(
                            // Floats over the messages, so it stands apart from
                            // them rather than mixing with their text.
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_3()
                                .py_1()
                                .rounded_full()
                                .bg(palette.elevated)
                                .border_1()
                                .border_color(palette.border)
                                .shadow(palette.popover_shadow())
                                .t_meta()
                                .text_color(palette.muted_foreground)
                                .child(icon(Icon::Loader, 12., palette.muted_foreground))
                                .child("Loading history…"),
                        ),
                )
            })
            .when(empty && !loading && !pending, |d| {
                let request = conversation.contact_request;
                let (title, text) = if request {
                    (
                        "No messages yet".to_owned(),
                        format!(
                            "Answer {}'s request above, or say hello first.",
                            conversation.name
                        ),
                    )
                } else if at_start {
                    (
                        format!("This is the start of {}", conversation.name),
                        if group {
                            "Say hello, or share something with the room.".to_owned()
                        } else {
                            format!("Messages you send to {} show here.", conversation.name)
                        },
                    )
                } else {
                    (
                        "Loading messages".to_owned(),
                        "They show here in a moment.".to_owned(),
                    )
                };
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(empty_state(
                            if at_start || request {
                                Icon::MessageCircle
                            } else {
                                Icon::Loader
                            },
                            title,
                            text,
                            Vec::new(),
                            palette,
                        )),
                )
            })
            .when(self.away_from_end && !empty, |d| {
                let missed = self.missed;
                d.child(
                    div().absolute().bottom_3().right_4().child(
                        div()
                            .relative()
                            .child(
                                icon_button_in(
                                    "jump-to-latest",
                                    Icon::ArrowDown,
                                    18.,
                                    palette.foreground,
                                    "Jump to the newest message",
                                    palette,
                                    cx.listener(|this, _, _, cx| {
                                        this.jump_to_end();
                                        cx.notify();
                                    }),
                                )
                                .size(target_size(36.))
                                .rounded(px(10.))
                                .colors(palette.elevated, palette.fill_selected)
                                .border_1()
                                .border_color(palette.border)
                                .shadow(palette.popover_shadow()),
                            )
                            .when(missed > 0, |d| {
                                d.child(div().absolute().top(px(-6.)).right(px(-4.)).child(badge(
                                    missed.min(99).to_string(),
                                    palette.primary,
                                    palette.primary_foreground,
                                )))
                            }),
                    ),
                )
            })
            .when_some(emoji_shown, |d, shown| {
                let closing = self.emoji.is_none();
                let scrim = palette.scrim;
                d.child(
                    div()
                        .id("emoji-scrim")
                        .absolute()
                        .inset_0()
                        .bg(scrim.opacity(scrim.a * shown * 0.5))
                        .when(!closing, |d| {
                            d.occlude().on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.emoji = None;
                                    cx.notify();
                                }),
                            )
                        }),
                )
                .child(self.render_emoji_picker(palette, shown, window, cx))
            });

        let typing_row = typing.map(|typing| self.render_typing(typing, palette, cx));

        let composer = (!pending).then(|| {
            let editable_last = self.last_editable(cx);
            let focused = self.composer.read(cx).focus_handle(cx).is_focused(window);
            let input_row = if self.media.recording() {
                self.render_recording(palette, cx)
            } else {
                div()
                    .flex()
                    .items_end()
                    .gap_1()
                    .px_1()
                    .py(px(4.))
                    .child(icon_button_in(
                        "attach",
                        Icon::CirclePlus,
                        20.,
                        palette.muted_foreground,
                        "Send a file",
                        palette,
                        cx.listener(|this, _, _, cx| this.attach(cx)),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            // As tall as the buttons beside it, so one line
                            // of text centers on their icons.
                            .min_h(target_size(32.))
                            .items_center()
                            // A file or picture on the clipboard is sent
                            // rather than pasted as text.
                            .capture_action(cx.listener(
                                |this, _: &gpui_base::input::Paste, _, cx| {
                                    if this.paste_attachment(cx) {
                                        cx.stop_propagation();
                                    }
                                },
                            ))
                            // Up in an empty composer edits the last
                            // message the user sent.
                            .capture_key_down(cx.listener(
                                move |this, event: &gpui::KeyDownEvent, window, cx| {
                                    let k = &event.keystroke;
                                    if k.key == "up"
                                        && !k.modifiers.modified()
                                        && this.editing.is_none()
                                        && this.composer.read(cx).value().is_empty()
                                        && let Some(message) = editable_last.clone()
                                    {
                                        this.start_editing(&message, window, cx);
                                        cx.stop_propagation();
                                    }
                                },
                            ))
                            .child(composer_field(&self.composer, palette, window, cx)),
                    )
                    .child(icon_button_in(
                        "composer-emoji",
                        Icon::FaceSlightlySmiling,
                        20.,
                        palette.muted_foreground,
                        "Emoji",
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.toggle_emoji(emoji::EmojiTarget::Composer, window, cx)
                        }),
                    ))
                    .child(if voice {
                        icon_button_in(
                            "record",
                            Icon::Mic,
                            20.,
                            palette.muted_foreground,
                            "Record a voice message",
                            palette,
                            cx.listener(|this, _, _, cx| this.start_recording(cx)),
                        )
                    } else if written {
                        icon_button_in(
                            "send",
                            Icon::SendHorizontal,
                            18.,
                            palette.primary_foreground,
                            "Send",
                            palette,
                            cx.listener(|this, _, window, cx| this.send(window, cx)),
                        )
                        .colors(palette.primary, send_hover)
                        .press(palette.primary_pressed)
                    } else {
                        // Nothing to send yet: the button rests.
                        icon_button_in(
                            "send",
                            Icon::SendHorizontal,
                            18.,
                            palette.disabled,
                            "Write a message to send",
                            palette,
                            |_, _, _| {},
                        )
                        .cursor_default()
                        .disabled(true)
                    })
                    .into_any_element()
            };
            let strip = |glyph: Icon, label: String, detail: Option<AnyElement>, close| {
                div()
                    .flex()
                    .items_center()
                    // The composer's columns: its first button, the text and
                    // its last button.
                    .gap_1()
                    .px_1()
                    .h(target_size(36.))
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .justify_center()
                            .w(target_size(32.))
                            .child(icon(glyph, 14., palette.muted_foreground)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_1()
                            .min_w_0()
                            .t_small()
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(palette.muted_foreground)
                                    .child(label),
                            )
                            .children(detail),
                    )
                    .child(close)
            };
            let reply_strip = self.replying_to.as_ref().map(|(_, preview)| {
                strip(
                    Icon::Reply,
                    format!("Replying to {}", preview.sender_name),
                    Some(
                        selectable_in_order("reply-preview", preview.body.clone(), BELOW_TIMELINE)
                            .min_w_0()
                            .truncate()
                            .text_color(palette.faint)
                            .into_any_element(),
                    ),
                    icon_button_in(
                        "cancel-reply",
                        Icon::X,
                        16.,
                        palette.muted_foreground,
                        "Cancel reply",
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.replying_to = None;
                            cx.notify();
                        }),
                    ),
                )
            });
            let edit_strip = self.editing.as_ref().map(|_| {
                strip(
                    Icon::Pencil,
                    "Editing your message".to_owned(),
                    None,
                    icon_button_in(
                        "cancel-edit",
                        Icon::X,
                        16.,
                        palette.muted_foreground,
                        "Cancel editing",
                        palette,
                        cx.listener(|this, _, window, cx| this.cancel_editing(window, cx)),
                    ),
                )
            });
            let mention_list = mention_list.map(|list| {
                div()
                    .p_1()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.elevated)
                    .shadow(palette.popover_shadow())
                    .child(list)
            });
            div()
                .flex()
                .flex_col()
                .gap_2()
                .flex_none()
                .px_4()
                .pt_1()
                .pb(px(16. + keyboard))
                .children(mention_list)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .rounded(px(10.))
                        .border_1()
                        .border_color(if focused {
                            palette.border_strong
                        } else {
                            palette.border
                        })
                        .bg(palette.field)
                        .overflow_hidden()
                        .children(reply_strip)
                        .children(edit_strip)
                        .child(input_row),
                )
        });

        let accepts_files = !pending;
        let drop_wash = palette.brand_wash;
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(palette.background)
            // Files dragged here from the desktop are sent when dropped.
            .when(accepts_files, |d| {
                d.drag_over::<gpui::ExternalPaths>(move |style, _, _, _| style.bg(drop_wash))
                    .on_drop(cx.listener(|this, paths: &gpui::ExternalPaths, _, cx| {
                        this.send_paths(paths.paths(), cx)
                    }))
            })
            .child(header)
            .children(contact_banner)
            .children(identity_banner)
            .children(room_banners)
            .when(self.show_notify && !pending, |d| {
                d.child(self.render_notify(&conversation, protocol, palette, cx))
            })
            .when_some(security.filter(|_| self.show_security), |d, security| {
                d.child(self.render_encryption(
                    security,
                    &conversation.name,
                    conversation.kind == ConversationKind::Group,
                    &own_id,
                    palette,
                    cx,
                ))
            })
            .when_some(
                conversation.peer.clone().filter(|_| self.show_security),
                |d, peer| {
                    d.child(self.render_identity(
                        &peer,
                        &conversation.name,
                        own_verified,
                        palette,
                        cx,
                    ))
                },
            )
            .child(timeline_area)
            .children(typing_row)
            .children(composer)
            .into_any_element()
    }

    /// The last message the user sent that can still be edited, for Up in
    /// an empty composer.
    fn last_editable(&self, cx: &gpui::App) -> Option<Message> {
        let edits = self
            .chat
            .read(cx)
            .active()
            .is_some_and(|a| a.protocol.features().edits);
        if !edits {
            return None;
        }
        self.shown
            .iter()
            .rev()
            .find(|m| {
                m.own
                    && matches!(m.kind, MessageKind::Text | MessageKind::Emote)
                    && m.attachment.is_none()
                    && m.poll.is_none()
                    && m.state != MessageState::Sending
            })
            .cloned()
    }

    /// "Kofi is typing" with three dots that pulse, in a small bubble where
    /// the next message will show.
    fn render_typing(&self, typing: String, palette: &Palette, cx: &Context<Self>) -> AnyElement {
        use gpui::AnimationExt as _;
        let still = cx.reduce_motion();
        let dots = (0..3u32).map(|i| {
            let dot = div()
                .size(px(5.))
                .rounded_full()
                .bg(palette.muted_foreground);
            if still {
                dot.into_any_element()
            } else {
                dot.with_animation(
                    ("typing-dot", i),
                    gpui::Animation::new(Duration::from_millis(1200)).repeat(),
                    move |d, t| {
                        // Each dot brightens in turn.
                        let phase = (t * 3. - i as f32).rem_euclid(3.);
                        let lit = if phase < 1. {
                            1. - (phase - 0.5).abs() * 2.
                        } else {
                            0.
                        };
                        d.opacity(0.35 + 0.65 * lit)
                    },
                )
                .into_any_element()
            }
        });
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_4()
            .h(px(22.))
            .child(div().flex().items_center().gap(px(3.)).children(dots))
            .child(
                div()
                    .truncate()
                    .t_meta()
                    .text_color(palette.muted_foreground)
                    .child(typing),
            )
            .into_any_element()
    }

    fn render_threads(
        &self,
        conversation: &Conversation,
        list: &crate::state::ThreadList,
        narrow: bool,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let hover = palette.accent;
        let entries = list
            .entries
            .iter()
            .enumerate()
            .map(|(ix, entry)| {
                let root = entry.root.clone();
                let replies = match entry.summary.replies {
                    1 => "1 reply".to_string(),
                    n => format!("{n} replies"),
                };
                Button::new(("thread-entry", ix))
                    .hover_fade(gpui::transparent_black(), hover)
                    .accessibility_label(format!("{} · {} · {replies}", entry.sender, entry.body))
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_1()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(palette.border)
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_thread(root.clone(), window, cx)
                    }))
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .items_end()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .truncate()
                                    .t_name()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(entry.sender.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .t_meta()
                                    // Its baseline on the name's.
                                    .line_height(px(16.))
                                    .text_color(palette.muted_foreground)
                                    .child(replies),
                            )
                            .when_some(conversation.thread_unread.get(&entry.root), |d, n| {
                                d.child(badge(
                                    n.to_string(),
                                    palette.primary,
                                    palette.primary_foreground,
                                ))
                            }),
                    )
                    .child(div().truncate().w_full().t_body().child(entry.body.clone()))
                    .when_some(entry.summary.latest.as_ref(), |d, (sender, body)| {
                        d.child(
                            div()
                                .truncate()
                                .w_full()
                                .t_small()
                                .text_color(palette.muted_foreground)
                                .child(format!("{sender} · {body}")),
                        )
                    })
            })
            .collect::<Vec<_>>();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.background)
            .text_color(palette.foreground)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .h(px(sidebar::HEADER_HEIGHT))
                    .pl(button_inset(8.))
                    .pr_2()
                    .flex_none()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(icon_button_in(
                        "back",
                        Icon::ArrowLeft,
                        18.,
                        palette.muted_foreground,
                        "Back to the conversation",
                        palette,
                        cx.listener(|this, _, window, cx| this.back(window, cx)),
                    ))
                    // Laid out as an open thread's header.
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .min_w_0()
                            .map(|d| if narrow { d.flex_1() } else { d.flex_none() })
                            .child(icon(Icon::MessagesSquare, 20., palette.faint).flex_none())
                            .child(title_lines(
                                "Threads".to_owned(),
                                narrow.then(|| conversation.name.clone()),
                                palette,
                            )),
                    )
                    .when(!narrow, |d| {
                        d.child(beside_title(conversation.name.clone(), palette))
                    }),
            )
            .child(
                div()
                    .id("thread-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(entries)
                    .when(list.loading, |d| {
                        d.child(div().p_4().t_small().child("Loading threads…"))
                    })
                    .when(
                        list.entries.is_empty()
                            && !list.loading
                            && !list.more
                            && list.error.is_none(),
                        |d| {
                            d.child(div().flex().justify_center().pt_10().child(empty_state(
                                Icon::MessagesSquare,
                                "No threads yet",
                                "Choose Thread on a message to start one.",
                                Vec::new(),
                                palette,
                            )))
                        },
                    )
                    .when_some(list.error.as_ref(), |d, _| {
                        d.child(
                            div()
                                .p_4()
                                .t_small()
                                .text_color(palette.destructive)
                                .child("Couldn’t load threads."),
                        )
                    })
                    .when(list.more && !list.loading, |d| {
                        d.child(div().px_4().py_3().child(button(
                            "more-threads",
                            if list.error.is_some() {
                                "Try again"
                            } else {
                                "Load more threads"
                            },
                            ButtonKind::Secondary,
                            palette,
                            cx.listener(|this, _, _, cx| {
                                this.chat.update(cx, |chat, cx| chat.list_threads(true, cx));
                            }),
                        )))
                    }),
            )
            .into_any_element()
    }

    fn render_message(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let palette = Palette::get(cx);
        let Some(message) = self.shown.get(ix) else {
            return div().into_any_element();
        };
        let order = message_order(ix);
        let previous = ix.checked_sub(1).and_then(|i| self.shown.get(i));
        let continued = previous.is_some_and(|p| {
            p.sender_id == message.sender_id
                && message.timestamp_ms - p.timestamp_ms < GROUP_WINDOW_MS
        });
        let new_day = previous.is_none_or(|p| day(p.timestamp_ms) != day(message.timestamp_ms));
        let marker = self.unread_marker.as_ref() == Some(&message.id);
        // A message starts a group with its sender's picture and name.
        let first = !continued || new_day || marker || message.reply_to.is_some();
        let fg = palette.foreground;
        let (encrypted_room, own_verified, account_id, sender_image) = {
            let chat = self.chat.read(cx);
            let account = chat.active();
            let conversation = account
                .zip(chat.active_conversation.as_ref())
                .and_then(|(a, id)| a.conversations.get(id));
            let encrypted = conversation.is_some_and(|c| c.encrypted);
            let verified = account
                .and_then(|a| a.encryption)
                .is_none_or(|e| e.device == DeviceTrust::Verified);
            let image = account.and_then(|a| a.avatar_image(message.sender_avatar.as_deref()));
            (encrypted, verified, account.map(|a| a.id.clone()), image)
        };
        let undecryptable = message.kind == MessageKind::Undecryptable;
        let italic = matches!(
            message.kind,
            MessageKind::Undecryptable | MessageKind::Redacted | MessageKind::Unsupported
        );
        let body = match message.kind {
            MessageKind::Emote => format!("* {} {}", message.sender_name, message.body),
            _ => message.body.clone(),
        };
        let rich = self.message_rich(message, cx);
        let sending = message.state == MessageState::Sending;
        // What follows the text: edited, or failed.
        let state_note =
            (message.state == MessageState::Failed).then_some(("Not sent", palette.destructive));
        let features = self
            .chat
            .read(cx)
            .active()
            .map(|a| a.protocol.features())
            .unwrap_or(Features::NONE);
        let actionable = features.any()
            && matches!(
                message.kind,
                MessageKind::Text | MessageKind::Notice | MessageKind::Emote
            );
        let selected = (actionable && self.menu_open_for(&message.id))
            || self.jumped.as_ref() == Some(&message.id);
        let reactions = self.render_reactions(message, features.reactions, &palette, cx);
        let in_thread = self.chat.read(cx).thread.is_some();
        let thread = message
            .thread
            .as_ref()
            .filter(|_| features.threads && !in_thread)
            .zip(message.event_id.as_ref())
            .map(|(summary, root)| {
                self.render_thread_summary(message, root.clone(), summary, &palette, cx)
            });
        let poll = message
            .poll
            .as_ref()
            .map(|poll| self.render_poll(message, poll, fg, &palette, cx));
        let link = self.render_link_preview(message, &palette, cx);
        // The message replied to, on a line above the sender's name.
        let reply = message.reply_to.clone().map(|reply| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .min_w_0()
                .t_small()
                .child(icon(Icon::CornerUpRight, 14., palette.faint))
                .when(!reply.sender_name.is_empty(), |d| {
                    d.child(
                        div()
                            .flex_none()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.muted_foreground)
                            .child(reply.sender_name),
                    )
                })
                .child(
                    selectable_in_order("quote", reply.body.replace('\n', " "), order)
                        .min_w_0()
                        .truncate()
                        .text_color(palette.faint),
                )
        });
        let message_id = message.id.clone();
        // Attachments keep their own width rather than the row's.
        let attachment = message.attachment.as_ref().map(|a| {
            div()
                .flex()
                .w_full()
                .max_w(px(480.))
                .child(self.render_attachment(message, a, fg, &palette, cx))
        });
        let show_body =
            poll.is_none() && !undecryptable && (!body.is_empty() || message.attachment.is_none());
        // A message that could not be read says why, and what may help.
        let unreadable = undecryptable.then(|| {
            let expanded = self.decryption_help.as_ref() == Some(&message.id);
            let id = message.id.clone();
            let status = div()
                .flex()
                .items_center()
                .gap_2()
                .min_w_0()
                .text_color(palette.muted_foreground)
                .child(icon(Icon::LockKeyhole, 14., palette.muted_foreground).flex_none())
                .child(div().min_w_0().t_body().italic().child("Couldn’t decrypt this message."));

            let status = if own_verified {
                let label = if expanded { "Hide decryption help" } else { "Show decryption help" };
                let toggle = Button::new(gpui::ElementId::Name(format!("decrypt-help-{id}").into()))
                    .accessibility_label(format!("Couldn’t decrypt this message. {label}"))
                    .flex()
                    .items_center()
                    .gap_2()
                    .max_w_full()
                    // The text wraps beside the receipts on a phone, with
                    // the same space around it.
                    .py((target_size(28.) - px(20.)) / 2.)
                    .cursor_pointer()
                    .rounded(px(6.))
                    .child(status)
                    .child(
                        icon(if expanded { Icon::ChevronUp } else { Icon::ChevronDown }, 16., palette.muted_foreground)
                            .flex_none(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_decryption_help(&id, cx);
                        cx.stop_propagation();
                    }));
                with_tooltip(toggle, label).into_any_element()
            } else {
                status.into_any_element()
            };
            div()
                .flex()
                .flex_col()
                .items_start()
                .gap_2()
                .max_w(px(420.))
                .child(status)
                .when(expanded && own_verified, |d| {
                    d.child(div().t_small().text_color(palette.muted_foreground).child(
                        "The key may still arrive. If the message stays locked, ask the sender to send it again."
                    ))
                })
                .when_some(
                    account_id.clone().filter(|_| !own_verified),
                    |d, account| {
                        d.child(
                            button(
                                gpui::ElementId::Name(format!("utd-{}", message.id).into()),
                                "Verify this device",
                                ButtonKind::Outline,
                                &palette,
                                cx.listener(move |this, _, window, cx| {
                                    this.security
                                        .update(cx, |panel, cx| panel.open(&account, window, cx));
                                    cx.stop_propagation();
                                }),
                            )
                            .h(target_size(32.)),
                        )
                    },
                )
        });
        // Only what stands out is marked: a message sent in the clear in an
        // encrypted conversation.
        let in_clear = encrypted_room
            && !message.encrypted
            && !sending
            && !matches!(
                message.kind,
                MessageKind::Redacted | MessageKind::Undecryptable
            );
        let tail = (message.edited || state_note.is_some() || in_clear).then(|| {
            div()
                .flex()
                .flex_none()
                // On the text's baseline, as the time is on the name's.
                .items_end()
                .gap_1()
                .h(px(20.))
                .t_meta()
                .line_height(px(18.))
                .text_color(palette.faint)
                .when(in_clear, |d| {
                    d.child(
                        div()
                            .id(gpui::ElementId::Name(
                                format!("clear-{}", message.id).into(),
                            ))
                            .flex()
                            .items_center()
                            .h(px(20.))
                            .child(icon(Icon::LockOpen, 12., palette.faint))
                            .map(|d| with_tooltip(d, "Not encrypted")),
                    )
                })
                .when(message.edited, |d| d.child("(edited)"))
                .when_some(state_note, |d, (note, color)| {
                    d.child(div().text_color(color).child(note))
                })
        });
        // Short text puts the edit mark right after its words;
        // anything taller puts them below.
        let inline_tail = show_body
            && message.attachment.is_none()
            && link.is_none()
            && matches!(rich.blocks.as_slice(), [b] if b.kind == anemo_core::markup::BlockKind::Paragraph);
        let on_link: crate::rich::LinkHandler = {
            let app = cx.entity().downgrade();
            Rc::new(move |url: &str, _: &mut Window, cx: &mut gpui::App| {
                let url = url.to_owned();
                app.update(cx, |this, cx| this.hooks.open_url(&url, cx))
                    .ok();
            })
        };
        let gutter = if self.compact { 28. } else { 40. };
        let gap = if self.compact { 12. } else { 16. };
        let group = SharedString::from(format!("msg-row-{}", message.id));
        let time = format_time(message.timestamp_ms);
        // A picture by the first message, the time on hover by the rest.
        let lead = if first {
            div()
                .flex_none()
                .w(px(gutter))
                .pt(px(2.))
                // A name and one line are as tall as the picture: moving it
                // down leaves the row, and what is at its end, in place.
                .mb(px(-2.))
                .child(avatar_or_image(
                    sender_image,
                    &message.sender_id,
                    &message.sender_name,
                    gutter,
                    &palette,
                ))
                .into_any_element()
        } else {
            let faint = palette.faint;
            div()
                .flex_none()
                .w(px(gutter))
                .h(px(20.))
                .flex()
                // On the text's baseline.
                .items_end()
                .justify_end()
                .t_meta()
                .line_height(px(18.))
                .text_color(gpui::transparent_black())
                .group_hover(group.clone(), move |s| s.text_color(faint))
                .when(selected, |d| d.text_color(faint))
                .child(time.clone())
                .into_any_element()
        };
        let header = first.then(|| {
            div()
                .flex()
                // Taffy gets no baselines from gpui's text, so the boxes line
                // up at the bottom, and the time's line is as tall as puts
                // its baseline on the name's.
                .items_end()
                .gap_2()
                .min_w_0()
                .child(
                    selectable_in_order(
                        gpui::ElementId::Name(format!("sender-{}", message.id).into()),
                        message.sender_name.clone(),
                        order + 1,
                    )
                    .min_w_0()
                    .truncate()
                    .t_name()
                    .line_height(px(20.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.sender(&message.sender_id)),
                )
                .child(
                    div()
                        .flex_none()
                        .t_meta()
                        .line_height(px(18.))
                        .text_color(palette.faint)
                        .child(time.clone()),
                )
        });
        // Without `min_w_0` a flex item is at least as wide as its longest
        // line, so the text never wraps and runs out of the row.
        let colors = crate::rich::RichColors {
            text: if italic || sending || message.kind == MessageKind::Notice {
                palette.muted_foreground
            } else {
                fg
            },
            link: palette.brand,
            code: palette.muted,
        };
        // The loaded pictures of custom emoji.
        let pictures: crate::rich::Pictures = {
            let chat = self.chat.read(cx);
            rich.emoticon_keys()
                .filter_map(|key| {
                    let picture = chat.active()?.avatar_image(Some(key))?;
                    Some((key.clone(), picture))
                })
                .collect()
        };
        // Custom emoji on their own show as their pictures, large.
        let emoticons = rich.only_emoticons().map(|found| {
            found
                .into_iter()
                .map(|(key, text)| (pictures.get(key).cloned(), text.to_owned()))
                .collect::<Vec<_>>()
        });
        // Focus lets Copy reach the selection even when the composer has
        // its own (see `selectable`).
        let text = div()
            .id("body")
            .when(cfg!(not(target_os = "android")), |d| d.focusable())
            .min_w_0()
            .t_body()
            .text_color(colors.text)
            .map(|d| match emoticons {
                Some(emoticons) => d.child(
                    div().flex().flex_wrap().items_center().gap_1().children(
                        emoticons.into_iter().map(|(picture, text)| match picture {
                            Some(picture) => picture
                                .contain(EMOTICON_ALONE, EMOTICON_ALONE)
                                .into_any_element(),
                            None => div().child(text).into_any_element(),
                        }),
                    ),
                ),
                None => d.child(crate::rich::render(
                    &rich,
                    colors,
                    gpui_base::Theme::global(cx).tokens.typography.mono.clone(),
                    italic,
                    on_link.clone(),
                    &pictures,
                    order + 2,
                )),
            });
        let content = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .text_color(fg)
            .children(header)
            .children(attachment)
            .children(poll)
            .children(unreadable)
            .map(|d| {
                if inline_tail {
                    d.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_end()
                            .gap_x_2()
                            .child(text)
                            .children(tail),
                    )
                } else {
                    d.when(show_body, |d| d.child(text))
                        .children(link)
                        .children(tail)
                }
            })
            .children(reactions)
            .children(thread);
        // At the row's end: who read up to here, or that it arrived. The line
        // that opens the decryption help is taller than a line of text.
        let lift = if undecryptable && own_verified {
            (target_size(28.) - px(20.)) / 2.
        } else {
            px(0.)
        };
        let receipts = self.render_receipts(ix, message, selected, &group, &palette, cx);
        let hover = palette.fill_hover;
        let line = || div().flex_1().h(px(1.)).bg(palette.border);
        let row = div()
            .flex()
            .flex_col()
            .w_full()
            .pt(px(if first && !new_day && !marker {
                if self.compact { 8. } else { 16. }
            } else {
                0.
            }))
            .when(new_day, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_4()
                        .pt_4()
                        .pb_2()
                        .child(line())
                        .child(
                            div()
                                .flex_none()
                                .t_meta()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.muted_foreground)
                                .child(format_day(message.timestamp_ms)),
                        )
                        .child(line()),
                )
            })
            .when(marker, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .pl_4()
                        .pr_4()
                        .py_2()
                        .child(div().flex_1().h(px(1.)).bg(palette.brand))
                        .child(
                            div()
                                .flex_none()
                                .t_meta()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.brand)
                                .child("New messages"),
                        ),
                )
            })
            .when(reply.is_some(), |d| {
                d.child(
                    div()
                        .flex()
                        // The quoted name starts where the text does, with the
                        // arrow (14px and its gap) before it.
                        .pl(px(16. + gutter + gap - 18.))
                        .pr_4()
                        .pb(px(2.))
                        .children(reply),
                )
            })
            .child(
                div()
                    .id(gpui::ElementId::Name(format!("msg-{}", message.id).into()))
                    .group(group)
                    .flex()
                    .items_start()
                    .gap(px(gap))
                    .px_4()
                    .py(px(2.))
                    .when(message.state == MessageState::Failed, |d| {
                        d.bg(palette.danger_subtle)
                    })
                    .when(selected, |d| d.bg(palette.fill_selected))
                    .when(!selected, |d| d.hover(move |s| s.bg(hover)))
                    .relative()
                    .when(self.jumped.as_ref() == Some(&message.id), |d| {
                        d.on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.jumped = None;
                                cx.notify();
                            }),
                        )
                    })
                    .child(lead)
                    .child(content)
                    .children(receipts.map(|r| div().flex_none().self_end().mb(lift).child(r)))
                    .when(actionable, |d| {
                        let id = message_id.clone();
                        let app = cx.entity().downgrade();
                        d.on_mouse_down(
                            gpui::MouseButton::Right,
                            cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                                this.open_message_menu(id.clone(), event.position, cx);
                                cx.stop_propagation();
                            }),
                        )
                        .child(on_long_press(move |at, _, cx| {
                            app.update(cx, |this, cx| {
                                this.open_message_menu(message_id.clone(), at, cx)
                            })
                            .ok();
                        }))
                    }),
            );
        let arriving = self.arrived.get(&message.id).is_some_and(|at| {
            cx.background_executor()
                .now()
                .saturating_duration_since(*at)
                < crate::motion::ARRIVE
        });
        if arriving {
            // Rises into place; `top` moves it without changing the list's
            // measured height.
            use gpui::AnimationExt as _;
            row.relative()
                .with_animation(
                    gpui::ElementId::Name(format!("arrive-{}", message.id).into()),
                    gpui::Animation::new(crate::motion::ARRIVE)
                        .with_easing(crate::motion::ease_out),
                    |d, t| d.opacity(t).top(px(8. * (1. - t))),
                )
                .into_any_element()
        } else {
            row.into_any_element()
        }
    }

    /// Who read up to the shown message `ix`, as the protocol says; in an
    /// XMPP direct chat, the contact by the last own message they saw.
    fn readers_of(&self, ix: usize, message: &Message, cx: &gpui::App) -> Vec<Reader> {
        if !message.read_by.is_empty() {
            return message.read_by.clone();
        }
        if !message.own || message.state != MessageState::Read {
            return Vec::new();
        }
        let chat = self.chat.read(cx);
        let Some(account) = chat
            .active()
            .filter(|a| !a.protocol.capabilities().names_readers)
        else {
            return Vec::new();
        };
        let Some(peer) = chat
            .active_conversation
            .as_ref()
            .and_then(|id| account.conversations.get(id))
            .filter(|c| c.kind == ConversationKind::Direct)
        else {
            return Vec::new();
        };
        let later = self.shown.get(ix + 1..).unwrap_or_default();
        if later.iter().any(|m| m.own && m.state == MessageState::Read) {
            return Vec::new();
        }
        vec![Reader {
            id: peer.id.0.clone(),
            name: peer.name.clone(),
            avatar: peer.avatar.clone(),
        }]
    }

    /// At the end of a message's row: the pictures of who read up to it,
    /// overlapping, the first three and how many more; or, for an own XMPP
    /// message that arrived but is not read yet, a check.
    fn render_receipts(
        &self,
        ix: usize,
        message: &Message,
        selected: bool,
        group: &SharedString,
        palette: &Palette,
        cx: &gpui::App,
    ) -> Option<AnyElement> {
        /// Side of a reader's picture, inside its ring.
        const SIDE: f32 = 16.;
        /// The ring that parts overlapping pictures.
        const RING: f32 = 2.;
        /// How far each picture tucks under the one before.
        const OVERLAP: f32 = 6.;
        /// Pictures shown before "+n".
        const SHOWN: usize = 3;
        let slot = || {
            div()
                .flex_none()
                .self_end()
                .flex()
                .items_center()
                .justify_end()
                .h(px(20.))
                .pl_2()
        };
        let readers = self.readers_of(ix, message, cx);
        if readers.is_empty() {
            return (message.own && message.state == MessageState::Delivered).then(|| {
                slot()
                    .id(gpui::ElementId::Name(
                        format!("delivered-{}", message.id).into(),
                    ))
                    .child(icon(Icon::Check, 14., palette.faint))
                    .map(|d| with_tooltip(d, "Delivered"))
                    .into_any_element()
            });
        }
        // The ring takes the row's color, which changes under the pointer.
        let ring = if message.state == MessageState::Failed {
            palette.background.blend(palette.danger_subtle)
        } else if selected {
            palette.background.blend(palette.fill_selected)
        } else {
            palette.background
        };
        let hover = palette.background.blend(palette.fill_hover);
        let ringed = |child: AnyElement, first: bool| {
            div()
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .min_w(px(SIDE + 2. * RING))
                .h(px(SIDE + 2. * RING))
                .rounded_full()
                .border(px(RING))
                .border_color(ring)
                .when(!selected, |d| {
                    d.group_hover(group.clone(), move |s| s.border_color(hover))
                })
                .when(!first, |d| d.ml(px(-OVERLAP)))
                .child(child)
        };
        let account = self.chat.read(cx).active();
        let more = readers.len().saturating_sub(SHOWN);
        let names = match readers.as_slice() {
            [one] => one.name.clone(),
            [rest @ .., last] if more == 0 => format!(
                "{} and {}",
                rest.iter()
                    .map(|r| r.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                last.name
            ),
            shown => format!(
                "{} and {more} more",
                shown[..SHOWN]
                    .iter()
                    .map(|r| r.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
        };
        let pictures = readers.iter().take(SHOWN).enumerate().map(|(i, reader)| {
            let image = account.and_then(|a| a.avatar_image(reader.avatar.as_deref()));
            ringed(
                avatar_or_image(image, &reader.id, &reader.name, SIDE, palette),
                i == 0,
            )
            .into_any_element()
        });
        let count = (more > 0).then(|| {
            ringed(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .min_w(px(SIDE))
                    .h(px(SIDE))
                    .px(px(2.))
                    .rounded_full()
                    .bg(palette.muted)
                    .text_size(px(9.))
                    .line_height(px(SIDE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.muted_foreground)
                    .child(format!("+{more}"))
                    .into_any_element(),
                false,
            )
        });
        Some(
            slot()
                .id(gpui::ElementId::Name(format!("read-{}", message.id).into()))
                .children(pictures)
                .children(count)
                .map(|d| with_tooltip(d, format!("Read by {names}")))
                .into_any_element(),
        )
    }

    /// A message's text with its formatting: as the protocol sent it, or
    /// as XMPP marks it up in the text (XEP-0393). Messages that only say
    /// why there is no text are shown as they are.
    fn message_rich(&self, message: &Message, cx: &gpui::App) -> anemo_core::markup::Rich {
        use anemo_core::markup::{Block, BlockKind, Rich};
        let styled = self.chat.read(cx).capabilities().styled_bodies;
        let mut rich = match message.kind {
            MessageKind::Text | MessageKind::Notice | MessageKind::Emote => {
                match &message.formatted {
                    Some(formatted) => formatted.clone(),
                    None if styled => Rich::styled(&message.body),
                    None => Rich::plain(&message.body),
                }
            }
            _ => Rich {
                blocks: vec![Block::new(BlockKind::Paragraph, message.body.clone())],
            },
        };
        if message.kind == MessageKind::Emote {
            let prefix = format!("* {} ", message.sender_name);
            match rich.blocks.first_mut() {
                Some(first) if first.kind == BlockKind::Paragraph => {
                    first.text.insert_str(0, &prefix);
                    for span in &mut first.spans {
                        span.range = span.range.start + prefix.len()..span.range.end + prefix.len();
                    }
                }
                _ => rich
                    .blocks
                    .insert(0, Block::new(BlockKind::Paragraph, prefix.trim_end())),
            }
        }
        rich
    }

    /// Under a message that starts a thread: how many replies, and the
    /// latest; tapping it opens the thread.
    fn render_thread_summary(
        &self,
        message: &Message,
        root: String,
        summary: &ThreadSummary,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let replies = match summary.replies {
            1 => "1 reply".to_owned(),
            n => format!("{n} replies"),
        };
        div()
            .flex()
            .w_full()
            .pt_1()
            .child(
                Button::new(gpui::ElementId::Name(
                    format!("thread-{}", message.id).into(),
                ))
                .accessibility_label(format!("Open the thread, {replies}"))
                .flex()
                .items_center()
                .gap_2()
                .max_w(px(420.))
                .min_w_0()
                .px_2()
                .h(target_size(32.))
                .rounded(px(8.))
                .border_1()
                .border_color(palette.border)
                .cursor_pointer()
                .hover_fade(palette.field, palette.fill_selected)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_thread(root.clone(), window, cx);
                }))
                .child(icon(Icon::MessagesSquare, 14., palette.brand))
                .child(
                    div()
                        .flex_none()
                        .t_small()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.brand)
                        .child(replies),
                )
                .when_some(summary.latest.clone(), |d, (sender, line)| {
                    d.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .t_small()
                            .text_color(palette.muted_foreground)
                            .child(format!("{sender}: {line}")),
                    )
                }),
            )
            .into_any_element()
    }

    /// Shows a picture or video over the window, or opens a video in
    /// another app where Anemo has no player.
    fn open_attachment(&mut self, message: &Message, window: &mut Window, cx: &mut Context<Self>) {
        let picture = message
            .attachment
            .as_ref()
            .is_some_and(|a| a.kind == AttachmentKind::Image);
        if picture || self.hooks.video.is_some() {
            self.view_media(message, window, cx);
        } else {
            self.open_media(message, cx);
        }
    }

    /// An attachment inside a bubble: the image itself, or a file line.
    fn render_attachment(
        &self,
        message: &Message,
        attachment: &Attachment,
        fg: Hsla,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if attachment.kind == AttachmentKind::Audio {
            return self.render_audio(message, attachment, fg, cx);
        }
        let preview = self.chat.read(cx).preview(&message.id).cloned();
        let video = attachment.kind == AttachmentKind::Video;
        // Videos show as files unless they came with a picture.
        if attachment.kind == AttachmentKind::Image
            || (video && matches!(preview, Some(Preview::Ready { .. })))
        {
            let (w, h) = image_box(match &preview {
                Some(Preview::Ready { size, .. }) => Some(*size),
                _ => attachment.dimensions,
            });
            let (w, h) = if attachment.sticker {
                let scale = (STICKER_MAX / w).min(STICKER_MAX / h).min(1.);
                (w * scale, h * scale)
            } else {
                (w, h)
            };
            let frame = div()
                .my_1()
                .w(px(w))
                .h(px(h))
                .rounded(px(8.))
                .overflow_hidden()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .relative()
                .bg(palette.muted);
            return match preview {
                Some(Preview::Ready { image, .. }) => frame
                    .id(gpui::ElementId::Name(format!("open-{}", message.id).into()))
                    .cursor_pointer()
                    .on_click({
                        let message = message.clone();
                        cx.listener(move |this, _, window, cx| {
                            this.open_attachment(&message, window, cx);
                            cx.stop_propagation();
                        })
                    })
                    .child(
                        image
                            .cover(w, h)
                            .id("attachment")
                            .with_fallback(|| {
                                div().child("Cannot display image").into_any_element()
                            })
                            .rounded(px(8.)),
                    )
                    .when(video, |d| d.children(play_overlay(attachment.duration_ms)))
                    .into_any_element(),
                Some(Preview::Failed(reason)) => {
                    let id = message.id.clone();
                    frame
                        // At least what the reason and the button take.
                        .w(px(w.max(160.)))
                        .h(px(h).max(px(66.) + target_size(28.)))
                        .p_2()
                        .child(icon(Icon::Image, 22., palette.muted_foreground))
                        .child(
                            div()
                                .t_meta()
                                .text_center()
                                .text_color(palette.muted_foreground)
                                .child(reason),
                        )
                        .child(
                            action_chip(
                                format!("load-{}", message.id),
                                "Load image",
                                None,
                                palette,
                            )
                            .h(target_size(28.))
                            .colors(palette.background, palette.fill_selected)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.chat.update(cx, |chat, _| chat.load_media(id.clone()));
                                    cx.stop_propagation();
                                },
                            )),
                        )
                        .into_any_element()
                }
                Some(Preview::Loading) | None => frame
                    .child(icon(Icon::Image, 22., palette.muted_foreground))
                    // A small picture's box has room for the icon alone.
                    .when(w >= 140. && h >= 56., |d| {
                        d.child(div().t_meta().text_color(palette.muted_foreground).child(
                            if message.state == MessageState::Sending {
                                "Uploading…".to_owned()
                            } else {
                                match self.chat.read(cx).download(&message.id) {
                                    Some((received, total)) => format!(
                                        "Loading image… {}",
                                        media::progress(received, total)
                                    ),
                                    None => "Loading image…".to_owned(),
                                }
                            },
                        ))
                    })
                    .into_any_element(),
            };
        }
        let download = self.chat.read(cx).download(&message.id);
        let detail = match (attachment.size, message.state) {
            (_, MessageState::Sending) => "Uploading…".to_owned(),
            _ if let Some((received, total)) = download => {
                format!("Downloading… {}", media::progress(received, total))
            }
            (size, _) => {
                let duration = attachment.duration_ms.filter(|_| video);
                let parts: Vec<_> = duration
                    .map(anemo_core::format_duration)
                    .into_iter()
                    .chain(size.map(format_size))
                    .collect();
                if parts.is_empty() {
                    attachment.kind.label().to_owned()
                } else {
                    parts.join(" · ")
                }
            }
        };
        let plays = video && self.hooks.video.is_some();
        // Videos play, here or in another app; other files only save.
        let openable =
            message.state != MessageState::Sending && media::openable_mime(attachment).is_some();
        let tap = message.clone();
        div()
            .id(gpui::ElementId::Name(format!("open-{}", message.id).into()))
            .my_1()
            .flex()
            .items_center()
            .gap_3()
            .min_w(px(220.))
            .max_w(px(420.))
            .p_3()
            .rounded(px(8.))
            .border_1()
            .border_color(palette.border)
            .bg(palette.field)
            .when(openable, |d| {
                d.cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_attachment(&tap, window, cx);
                        cx.stop_propagation();
                    }))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(36.))
                    .rounded(px(8.))
                    .bg(palette.muted)
                    .child(icon(
                        match attachment.kind {
                            AttachmentKind::Image => Icon::Image,
                            AttachmentKind::Video if plays => Icon::Play,
                            AttachmentKind::Video => Icon::Video,
                            AttachmentKind::Audio => Icon::Music,
                            AttachmentKind::File => Icon::File,
                        },
                        18.,
                        palette.muted_foreground,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(
                        div()
                            .t_name()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if openable { palette.brand } else { fg })
                            .truncate()
                            .child(attachment.name.clone()),
                    )
                    .child(
                        div()
                            .t_meta()
                            .text_color(palette.muted_foreground)
                            .child(detail),
                    ),
            )
            .into_any_element()
    }

    /// The reaction chips under a message. Tapping one toggles the user's
    /// own reaction when the protocol supports reacting.
    fn render_reactions(
        &self,
        message: &Message,
        can_react: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if message.reactions.is_empty() {
            return None;
        }
        let mut row = div().flex().flex_wrap().gap_1().pt_1().w_full();
        let chat = self.chat.read(cx);
        let account = chat.active();
        // What custom emoji are called, from the packs of the conversation.
        let shortcode = |key: &str| {
            chat.image_packs()
                .iter()
                .flat_map(|pack| &pack.images)
                .find(|image| image.key == key)
                .map(|image| format!(":{}:", image.shortcode))
        };
        let shown: Vec<(AnyElement, String)> = message
            .reactions
            .iter()
            .map(|reaction| {
                if !reaction.key.starts_with("mxc://") {
                    return (
                        reaction.key.clone().into_any_element(),
                        reaction.key.clone(),
                    );
                }
                let name = shortcode(&reaction.key).unwrap_or_else(|| "Custom emoji".into());
                let label = name.clone();
                let shown = match account.and_then(|a| a.avatar_image(Some(&reaction.key))) {
                    Some(picture) => picture
                        .contain(EMOTICON_REACTION, EMOTICON_REACTION)
                        .into_any_element(),
                    None => name.into_any_element(),
                };
                (shown, label)
            })
            .collect();
        for (reaction, (shown, label)) in message.reactions.iter().zip(shown) {
            let id = message.id.clone();
            let key = reaction.key.clone();
            row = row.child(
                Button::new(gpui::ElementId::Name(
                    format!("reaction-{}-{}", message.id, reaction.key).into(),
                ))
                .accessibility_label(format!("{label} {}", reaction.count))
                .flex()
                .items_center()
                .gap_1()
                .px(px(6.))
                .h(target_size(24.))
                .rounded(px(8.))
                .border_1()
                .border_color(if reaction.own {
                    palette.brand
                } else {
                    gpui::transparent_black()
                })
                .hover_fade(
                    if reaction.own {
                        palette.accent_subtle
                    } else {
                        palette.muted
                    },
                    match (can_react, reaction.own) {
                        (true, false) => palette.fill_selected,
                        (_, true) => palette.accent_subtle,
                        (false, false) => palette.muted,
                    },
                )
                .t_small()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if reaction.own {
                    palette.brand
                } else {
                    palette.muted_foreground
                })
                .when(can_react, |d| {
                    d.cursor_pointer().on_click(
                        cx.listener(move |this, _, _, cx| this.react(id.clone(), key.clone(), cx)),
                    )
                })
                .child(shown)
                .child(reaction.count.to_string()),
            );
        }
        Some(row.into_any_element())
    }

    /// The menu of the message [`Self::selected`]: quick reactions, then
    /// what can be done with it; or, once Delete was chosen, whether to.
    pub(super) fn message_menu(&self, cx: &Context<Self>) -> Vec<MenuItem> {
        let palette = Palette::get(cx);
        let mut items = Vec::new();
        let Some(message) = self
            .selected
            .as_ref()
            .and_then(|id| self.shown.iter().find(|m| &m.id == id))
            .cloned()
        else {
            return items;
        };
        let features = self
            .chat
            .read(cx)
            .active()
            .map(|a| a.protocol.features())
            .unwrap_or(Features::NONE);
        let entity = cx.entity();
        // Leaves the menu open, as for asking before deleting.
        let stay = |act: fn(&mut Self, &mut Context<Self>)| {
            let entity = entity.clone();
            move |_: &mut Window, cx: &mut gpui::App| {
                entity.update(cx, |this, cx| {
                    act(this, cx);
                    cx.notify();
                })
            }
        };
        if self.confirm_delete {
            items.push(MenuItem::Element(
                div()
                    .px_2()
                    .py_1()
                    .t_small()
                    .text_color(palette.muted_foreground)
                    .child(if message.own {
                        "Delete this message for everyone?"
                    } else {
                        "Delete this message for everyone? Its sender is not told."
                    })
                    .into_any_element(),
            ));
            let id = message.id.clone();
            items.push(MenuItem::danger(
                format!("confirm-delete-{}", message.id),
                Icon::Trash2,
                "Delete",
                self.menu_action(cx, move |this, window, cx| {
                    this.delete(id.clone(), window, cx)
                }),
            ));
            items.push(MenuItem::action(
                format!("cancel-delete-{}", message.id),
                Icon::X,
                "Cancel",
                stay(|this, cx| this.cancel_delete(cx)),
            ));
            return items;
        }
        if features.reactions {
            let hover = palette.accent;
            let reaction = |id: SharedString, label: SharedString| {
                Button::new(gpui::ElementId::Name(id))
                    .accessibility_label(label)
                    .flex()
                    // Narrower than a touch target's height where the menu
                    // has no room for all of them.
                    .min_w_0()
                    .items_center()
                    .justify_center()
                    .size(target_size(32.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover_fade(gpui::transparent_black(), hover)
            };
            let mut row = div().flex().items_center().justify_between().gap(px(2.));
            for key in QUICK_REACTIONS {
                let (id, entity) = (message.id.clone(), entity.clone());
                row = row.child(
                    reaction(
                        format!("react-{}-{key}", message.id).into(),
                        format!("React {key}").into(),
                    )
                    .text_xl()
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |this, cx| this.react(id.clone(), key.to_owned(), cx))
                    })
                    .child(key),
                );
            }
            let (id, entity) = (message.id.clone(), entity.clone());
            row = row.child(
                reaction(
                    format!("react-more-{}", message.id).into(),
                    "More reactions".into(),
                )
                .on_click(move |_, window, cx| {
                    entity.update(cx, |this, cx| {
                        this.close_message_menu(cx);
                        this.toggle_emoji(emoji::EmojiTarget::Reaction(id.clone()), window, cx)
                    })
                })
                .child(icon(
                    Icon::FaceSlightlySmilingPlus,
                    18.,
                    palette.foreground,
                )),
            );
            items.push(MenuItem::Element(row.into_any_element()));
            items.push(MenuItem::Separator);
        }
        if features.replies {
            let message = message.clone();
            items.push(MenuItem::action(
                format!("reply-{}", message.id),
                Icon::Reply,
                "Reply",
                self.menu_action(cx, move |this, window, cx| {
                    this.reply_to(&message, window, cx)
                }),
            ));
        }
        let sent = matches!(
            message.state,
            MessageState::Sent | MessageState::Delivered | MessageState::Read
        );
        if features.threads
            && sent
            && self.chat.read(cx).thread.is_none()
            && let Some(root) = message.event_id.clone()
        {
            items.push(MenuItem::action(
                format!("reply-in-thread-{}", message.id),
                Icon::MessagesSquare,
                "Reply in a thread",
                self.menu_action(cx, move |this, window, cx| {
                    this.open_thread(root.clone(), window, cx);
                    this.composer
                        .update(cx, |composer, cx| composer.focus(window, cx));
                }),
            ));
        }
        let editable = matches!(message.kind, MessageKind::Text | MessageKind::Emote)
            && message.attachment.is_none()
            && message.poll.is_none()
            && message.state != MessageState::Sending;
        if message.own && features.edits && editable {
            let message = message.clone();
            items.push(MenuItem::action(
                format!("edit-{}", message.id),
                Icon::Pencil,
                "Edit",
                self.menu_action(cx, move |this, window, cx| {
                    this.start_editing(&message, window, cx)
                }),
            ));
        }
        // The text as it reads, where the platform cannot select it.
        if !message.body.trim().is_empty()
            && message.poll.is_none()
            && matches!(
                message.kind,
                MessageKind::Text | MessageKind::Notice | MessageKind::Emote
            )
        {
            let text = match message.kind {
                MessageKind::Emote => format!("* {} {}", message.sender_name, message.body),
                _ => message.body.clone(),
            };
            items.push(MenuItem::action(
                format!("copy-{}", message.id),
                Icon::Copy,
                "Copy text",
                self.menu_action(cx, move |_, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()))
                }),
            ));
        }
        // A copy of a sent message, text or file, to another conversation.
        let forwardable = matches!(
            message.kind,
            MessageKind::Text | MessageKind::Notice | MessageKind::Emote
        ) && message.poll.is_none()
            && !message.attachment.as_ref().is_some_and(|a| a.sticker)
            && (message.attachment.is_some() || !message.body.trim().is_empty())
            && !matches!(message.state, MessageState::Sending | MessageState::Failed);
        if forwardable {
            let id = message.id.clone();
            items.push(MenuItem::action(
                format!("forward-{}", message.id),
                Icon::Forward,
                "Forward",
                self.menu_action(cx, move |this, window, cx| {
                    this.start_forward(id.clone(), window, cx)
                }),
            ));
        }
        // Android has no dialog to ask where; it saves to the downloads.
        let can_save = self.hooks.save_download.is_some() || !cfg!(target_os = "android");
        if message.attachment.is_some() && can_save && message.state != MessageState::Sending {
            let message = message.clone();
            items.push(MenuItem::action(
                format!("save-{}", message.id),
                Icon::Download,
                "Save",
                self.menu_action(cx, move |this, _, cx| this.save(&message, cx)),
            ));
        }
        // Pinning, for those the room lets, reporting others' messages
        // (Matrix), and deleting them for moderators.
        let (can_pin, pinned, room_id, protocol, moderates) = {
            let chat = self.chat.read(cx);
            let details = chat
                .active_conversation
                .as_ref()
                .and_then(|id| chat.active().and_then(|a| a.details.get(id)));
            let room = details.and_then(|d| d.room.as_ref());
            (
                room.is_some_and(|r| r.can_pin),
                room.is_some_and(|r| {
                    message
                        .event_id
                        .as_ref()
                        .is_some_and(|id| r.pinned.contains(id))
                }),
                chat.active_conversation.clone(),
                chat.active().map(|a| a.protocol),
                room.is_some_and(|r| r.can_delete_others()),
            )
        };
        if let Some(event_id) = message.event_id.clone().filter(|_| can_pin && sent) {
            items.push(MenuItem::action(
                format!("pin-{}", message.id),
                if pinned { Icon::PinOff } else { Icon::Pin },
                if pinned { "Unpin" } else { "Pin" },
                self.menu_action(cx, move |this, _, cx| {
                    let event_id = event_id.clone();
                    this.chat.update(cx, |chat, _| {
                        chat.send_open(|conversation| RoomCommand::SetPinned {
                            conversation,
                            event_id,
                            pinned: !pinned,
                        })
                    });
                }),
            ));
        }
        // A Matrix message by its event ID; an XMPP one by the id the
        // backend knows it by, as XMPP reports block its sender too.
        let report_id = match protocol {
            Some(Protocol::Matrix) => message.event_id.clone(),
            Some(Protocol::Xmpp) => Some(message.id.clone()),
            None => None,
        };
        let deletable = (message.own || moderates)
            && features.deletes
            && message.state != MessageState::Sending
            && message.kind != MessageKind::Redacted;
        let report = report_id
            .zip(room_id)
            .filter(|_| !message.own && message.state != MessageState::Sending);
        if (report.is_some() || deletable)
            && items
                .last()
                .is_some_and(|i| !matches!(i, MenuItem::Separator))
        {
            items.push(MenuItem::Separator);
        }
        if let Some((event_id, conversation)) = report {
            let sender = message.sender_name.clone();
            items.push(MenuItem::action(
                format!("report-{}", message.id),
                Icon::Flag,
                "Report",
                self.menu_action(cx, move |this, window, cx| {
                    this.start_report(
                        ReportTarget::Message {
                            conversation: conversation.clone(),
                            event_id: event_id.clone(),
                        },
                        sender.clone(),
                        window,
                        cx,
                    )
                }),
            ));
        }
        // Moderators delete others' messages too.
        if deletable {
            items.push(MenuItem::danger(
                format!("delete-{}", message.id),
                Icon::Trash2,
                "Delete…",
                stay(|this, _| this.confirm_delete = true),
            ));
        }
        if items
            .last()
            .is_some_and(|i| matches!(i, MenuItem::Separator))
        {
            items.pop();
        }
        items
    }

    /// The pane where a conversation would be: what to do to see one.
    fn render_placeholder(
        &self,
        palette: &Palette,
        signed_in: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let shortcut = if cfg!(target_os = "macos") {
            "⌘K"
        } else {
            "Ctrl+K"
        };
        let anchor = crate::widgets::Anchor::default();
        let (glyph, title, text, actions) = if signed_in {
            (
                Icon::MessagesSquare,
                "Pick a conversation".to_owned(),
                format!(
                    "Choose one on the left, or press {shortcut} to find one by name. \
                     Alt+↑ and Alt+↓ move through the list."
                ),
                vec![
                    button(
                        "placeholder-new",
                        "New conversation",
                        ButtonKind::Primary,
                        palette,
                        cx.listener({
                            let anchor = anchor.clone();
                            move |this, _, _, cx| {
                                this.toggle_menu(MenuKind::NewChat, anchor.bounds(), cx)
                            }
                        }),
                    )
                    .child(anchor.mark())
                    .into_any_element(),
                    button(
                        "placeholder-find",
                        format!("Find ({shortcut})"),
                        ButtonKind::Outline,
                        palette,
                        cx.listener(|this, _, window, cx| this.open_switcher(window, cx)),
                    )
                    .into_any_element(),
                ],
            )
        } else {
            (
                Icon::UserPlus,
                "No account yet".to_owned(),
                "Add a Matrix or XMPP account to start chatting.".to_owned(),
                Vec::new(),
            )
        };
        div()
            .flex_1()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(palette.background)
            .child(empty_state(glyph, title, text, actions, palette))
    }

    /// The error banner. It floats over the content, so it keeps clear of
    /// the status bar itself, and wraps to the window's width.
    fn render_error(
        &self,
        palette: &Palette,
        insets: crate::Insets,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let chat = self.chat.read(cx);
        let (text, error) = match (&chat.error, &chat.notice) {
            (Some(error), _) => (crate::errors::readable(error).into_owned(), true),
            (None, Some(notice)) => (notice.clone(), false),
            (None, None) => return None,
        };
        let (background, foreground) = if error {
            (palette.destructive, palette.destructive_foreground)
        } else {
            (palette.foreground, palette.background)
        };
        Some(
            div()
                .absolute()
                .top(px(insets.top + 12.))
                .left(px(insets.left))
                .right(px(insets.right))
                .flex()
                .justify_center()
                .px_3()
                .child(
                    div()
                        .id("error-banner")
                        .flex()
                        .items_center()
                        .gap_3()
                        .w_full()
                        .max_w(px(560.))
                        .px_4()
                        .py_2()
                        .rounded(px(10.))
                        .bg(background)
                        .text_color(foreground)
                        .text_sm()
                        .shadow_md()
                        .child(selectable("banner-text", text).flex_1().min_w_0())
                        .child(
                            div()
                                .id("error-dismiss")
                                .flex()
                                .flex_none()
                                .items_center()
                                .justify_center()
                                // Room for a finger without a taller banner.
                                .size(target_size(24.))
                                .m((px(24.) - target_size(24.)) / 2.)
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.chat.update(cx, |chat, cx| {
                                        if error {
                                            chat.dismiss_error(cx)
                                        } else {
                                            chat.dismiss_notice(cx)
                                        }
                                    });
                                }))
                                .child(icon(Icon::X, 16., foreground)),
                        ),
                ),
        )
    }
}

impl Render for AnemoApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        zoom::apply_rem(window);
        if let Some(back) = &self.hooks.back {
            let enabled = self.back_target(cx).is_some();
            if self.back_enabled != enabled {
                self.back_enabled = enabled;
                (back.set_enabled)(enabled);
            }
        }
        let palette = Palette::get(cx);
        let insets = self.hooks.safe_area();
        let width = window.viewport_size().width;
        let narrow = width < px(WIDE_LAYOUT);
        if self.emoji.is_some() {
            let width = zoom::viewport_width(window) - insets.left - insets.right;
            let pane = if narrow {
                width
            } else {
                width
                    - RAIL_WIDTH
                    - SIDEBAR_WIDTH
                    - if self.show_details {
                        info::INFO_WIDTH
                    } else if self.members_shown(width, cx) {
                        MEMBERS_WIDTH
                    } else {
                        0.
                    }
            };
            self.fit_emoji(pane, cx);
        }
        let compact = !narrow && self.chat.read(cx).compact();
        if self.compact != compact || self.zoom != zoom::factor() {
            self.compact = compact;
            self.zoom = zoom::factor();
            self.timeline.remeasure();
        }
        let chat = self.chat.read(cx);
        let has_accounts = chat.signed_in().next().is_some();
        let conversation_open = chat.active_conversation.is_some();
        let showing_chat = narrow && conversation_open;
        if narrow && !conversation_open && self.showed_chat {
            self.list_returned = Some(cx.background_executor().now());
        }
        self.showed_chat = showing_chat;

        let signing_in = !has_accounts || self.adding_account;
        // On a phone the conversation list runs under the status and
        // navigation bars; there they continue the rail, its darkest part.
        let window_bg = if narrow && !signing_in && !conversation_open {
            palette.rail
        } else {
            palette.background
        };
        let content = if signing_in {
            // Shrink the login area above the soft keyboard so the focused
            // field stays visible; the form itself scrolls if still too tall.
            div()
                .size_full()
                .pb(px(self.hooks.keyboard_height()))
                .child(self.login.clone())
                .into_any_element()
        } else if narrow {
            if conversation_open {
                self.render_chat(&palette, true, window, cx)
                    .into_any_element()
            } else {
                // Back from a conversation, the list slides in from the
                // side it left by. The wrapper stays put otherwise, so the
                // list keeps its state; at launch it rests.
                let returning = self.list_returned.is_some_and(|at| {
                    cx.background_executor().now().saturating_duration_since(at)
                        < Duration::from_millis(220)
                });
                let list = div()
                    .flex()
                    .size_full()
                    .child(self.render_side(&palette, true, window, cx));
                use gpui::AnimationExt as _;
                div()
                    .relative()
                    .size_full()
                    .child(list)
                    .with_animation(
                        "phone-list",
                        gpui::Animation::new(Duration::from_millis(220))
                            .with_easing(crate::motion::ease_out),
                        move |d, t| {
                            let t = if returning { t } else { 1. };
                            d.opacity(0.4 + 0.6 * t).left(px(-48. * (1. - t)))
                        },
                    )
                    .into_any_element()
            }
        } else {
            div()
                .flex()
                .size_full()
                .child(self.render_side(&palette, false, window, cx))
                .child(self.render_chat(&palette, false, window, cx))
                .into_any_element()
        };

        let menu_shown = crate::motion::presence(
            "menu",
            self.menu.is_some(),
            Duration::from_millis(160),
            window,
            cx,
        );
        if self.menu.is_some() {
            self.menu_last = self.menu;
        }
        let menu =
            menu_shown.and_then(|shown| self.render_menu(&palette, narrow, shown, window, cx));
        if menu_shown.is_none() {
            self.menu_last = None;
        }
        let switcher_shown = crate::motion::presence(
            "switcher",
            self.switcher,
            Duration::from_millis(180),
            window,
            cx,
        );
        let switcher =
            switcher_shown.and_then(|shown| self.render_switcher(&palette, shown, window, cx));
        let viewer = self.render_viewer(&palette, narrow, window, cx);
        let ui_font = gpui_base::Theme::global(cx).tokens.typography.sans.clone();
        div()
            .id("anemo")
            .key_context("AnemoApp")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &QuickSwitch, window, cx| {
                if this.chat.read(cx).signed_in().next().is_some() {
                    this.open_switcher(window, cx)
                }
            }))
            .on_action(
                cx.listener(|this, _: &NextConversation, _, cx| this.step_conversation(1, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PreviousConversation, _, cx| this.step_conversation(-1, cx)),
            )
            .on_action(
                cx.listener(move |this, _: &Dismiss, window, cx| this.dismiss(narrow, window, cx)),
            )
            .on_action(cx.listener(|this, _: &SearchConversation, window, cx| {
                let chat = this.chat.read(cx);
                let open = chat.active_conversation.as_ref().is_some_and(|id| {
                    chat.active()
                        .and_then(|a| a.conversations.get(id))
                        .is_some_and(|c| !c.pending())
                });
                if open && chat.thread.is_none() {
                    this.open_search(window, cx);
                }
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(window_bg)
            .text_color(palette.foreground)
            .font(gpui::Font {
                family: ui_font,
                features: Default::default(),
                fallbacks: Some(crate::theme::font_fallbacks()),
                weight: Default::default(),
                style: Default::default(),
            })
            .pt(px(insets.top))
            .pb(px(insets.bottom))
            .pl(px(insets.left))
            .pr(px(insets.right))
            .child(div().flex_1().min_h_0().child(content))
            .when(has_accounts, |d| {
                d.child(self.security.clone())
                    .child(self.settings.clone())
                    .children(self.render_report_dialog(&palette, window, cx))
            })
            .children(viewer)
            .children(menu)
            .children(switcher)
            .children(self.render_error(&palette, insets, cx))
    }
}

/// The range that differs between two message lists: returns
/// `(start, old_end, new_end)` where `old[start..old_end]` was replaced by
/// `new[start..new_end]`.
pub fn changed_range(old: &[Message], new: &[Message]) -> (usize, usize, usize) {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let max_suffix = old.len().min(new.len()) - prefix;
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(max_suffix)
        .take_while(|(a, b)| a == b)
        .count();
    (prefix, old.len() - suffix, new.len() - suffix)
}

/// On desktop, a conversation chosen from the list fades in over where the
/// last one was. Keyed by the conversation, so opening its details beside
/// it does not fade it again.
fn switch_fade(id: &anemo_core::ConversationId, pane: gpui::Div) -> AnyElement {
    use gpui::AnimationExt as _;
    pane.with_animation(
        gpui::ElementId::Name(format!("chat-switch-{id}").into()),
        gpui::Animation::new(Duration::from_millis(160)).with_easing(crate::motion::ease_out),
        |d, t| d.opacity(0.25 + 0.75 * t),
    )
    .into_any_element()
}

/// Largest size an image shows at in a bubble.
const IMAGE_MAX: (f32, f32) = (260., 320.);

/// The size an image shows at: its own, scaled down to fit, or a default
/// box while its size is unknown.
fn image_box(size: Option<(u32, u32)>) -> (f32, f32) {
    let Some((w, h)) = size.filter(|&(w, h)| w > 0 && h > 0) else {
        return (240., 180.);
    };
    let (w, h) = (w as f32, h as f32);
    let scale = (IMAGE_MAX.0 / w).min(IMAGE_MAX.1 / h).min(1.);
    ((w * scale).max(48.), (h * scale).max(48.))
}

/// Over a video's picture in the timeline: that it plays, and for how long.
fn play_overlay(duration_ms: Option<u64>) -> impl Iterator<Item = gpui::Div> {
    let shade = gpui::black().opacity(0.55);
    let play = div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(44.))
                .rounded_full()
                .bg(shade)
                .child(icon(Icon::Play, 20., gpui::white())),
        );
    let duration = duration_ms.map(|ms| {
        div()
            .absolute()
            .left(px(6.))
            .bottom(px(6.))
            .px(px(6.))
            .rounded(px(6.))
            .bg(shade)
            .t_meta()
            .text_color(gpui::white())
            .child(anemo_core::format_duration(ms))
    });
    [play].into_iter().chain(duration)
}

/// What a device's trust means, in a few words.
fn trust_label(trust: KeyTrust) -> &'static str {
    match trust {
        KeyTrust::Undecided => "Not trusted yet",
        KeyTrust::Blind => "Trusted, not verified",
        KeyTrust::Verified => "Verified",
        KeyTrust::Untrusted => "Distrusted",
    }
}

/// A pane's title, with `under` on a line below it where there is no room
/// beside it.
fn title_lines(title: String, under: Option<String>, palette: &Palette) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .child(
            div()
                .truncate()
                .t_title()
                .text_color(palette.foreground)
                .child(title),
        )
        .children(under.filter(|under| !under.is_empty()).map(|under| {
            div()
                .truncate()
                .t_meta()
                .text_color(palette.muted_foreground)
                .child(under)
        }))
}

/// What a wide pane's header says beside its title, after a rule.
fn beside_title(text: String, palette: &Palette) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        .flex_1()
        .min_w_0()
        .when(!text.is_empty(), |d| {
            d.child(div().flex_none().w(px(1.)).h(px(20.)).bg(palette.border))
                .child(
                    selectable("chat-subtitle", text)
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .t_small()
                        .text_color(palette.muted_foreground),
                )
        })
}

fn action_chip(
    id: String,
    label: impl Into<SharedString>,
    leading: Option<gpui::Svg>,
    palette: &Palette,
) -> crate::motion::HoverFade<gpui_base::Button> {
    let label = label.into();
    Button::new(gpui::ElementId::Name(id.into()))
        .hover_fade(gpui::transparent_black(), palette.fill_hover)
        .accessibility_label(label.clone())
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .h(target_size(28.))
        .rounded(px(6.))
        .t_small()
        .text_color(palette.foreground)
        .cursor_pointer()
        .children(leading)
        .child(label)
}

/// "Ana is typing…" for the people typing, or `None` when nobody is.
fn typing_line(users: &[String]) -> Option<String> {
    Some(match users {
        [] => return None,
        [one] => format!("{one} is typing…"),
        [one, two] => format!("{one} and {two} are typing…"),
        [one, two, three] => format!("{one}, {two} and {three} are typing…"),
        _ => "Several people are typing…".to_owned(),
    })
}

fn local(ms: i64) -> Option<chrono::DateTime<Local>> {
    Local.timestamp_millis_opt(ms).single()
}

fn day(ms: i64) -> Option<(i32, u32)> {
    local(ms).map(|t| (t.year(), t.ordinal()))
}

fn format_time(ms: i64) -> String {
    local(ms)
        .map(|t| t.format("%H:%M").to_string())
        .unwrap_or_default()
}

fn format_day(ms: i64) -> String {
    let Some(t) = local(ms) else {
        return String::new();
    };
    let today = Local::now();
    if (t.year(), t.ordinal()) == (today.year(), today.ordinal()) {
        "Today".into()
    } else if t.year() == today.year() {
        t.format("%A, %B %-d").to_string()
    } else {
        t.format("%B %-d, %Y").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anemo_core::{
        BackendCommand, BackendEvent, ConversationCommand, ConversationId, MediaCommand,
        MediaEvent, MessageCommand, RoomEvent, Storage, ThreadCommand, TimelineEvent,
    };
    use gpui::{TestAppContext, VisualTestContext};

    #[gpui::test]
    fn system_back_unwinds_one_layer_at_a_time(cx: &mut TestAppContext) {
        cx.update(gpui_base::init);
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        let (press, requested) = async_channel::unbounded();
        let (enabled, changes) = async_channel::unbounded();
        let hooks = PlatformHooks {
            back: Some(crate::BackHooks {
                requested,
                set_enabled: Rc::new(move |on| enabled.try_send(on).unwrap()),
            }),
            ..Default::default()
        };
        let mut view = None;
        let window = cx.add_window(|window, cx| {
            let app = cx.new(|cx| AnemoApp::new(chat.clone(), hooks, window, cx));
            view = Some(app.clone());
            gpui_base::Root::new(app, window, cx)
        });
        let app = view.unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let draw = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| {
                let _ = window.draw(cx);
            });
        };
        let back = |cx: &mut VisualTestContext| {
            press.try_send(()).unwrap();
            draw(cx);
        };
        draw(&mut cx);
        assert!(changes.is_empty(), "initial sign-in is a root screen");

        let room = Conversation::new("!room:example.org", "Room", ConversationKind::Group);
        let id = room.id.clone();
        chat.update(&mut cx, |chat, cx| {
            chat.add_demo_account(
                Protocol::Matrix,
                "@me:example.org",
                vec![BackendEvent::Room(RoomEvent::ConversationUpserted(room))],
                cx,
            );
        });
        draw(&mut cx);
        assert!(changes.is_empty(), "the conversation list is a root screen");
        app.update_in(&mut cx, |app, window, cx| {
            app.open_conversation(id.clone(), cx);
            app.open_thread("$root".into(), window, cx);
            app.show_notify = true;
        });
        draw(&mut cx);
        assert!(changes.try_recv().unwrap());
        back(&mut cx);
        assert!(!app.read_with(&cx, |app, _| app.show_notify));
        assert!(chat.read_with(&cx, |chat, _| chat.thread.is_some()));
        back(&mut cx);
        chat.read_with(&cx, |chat, _| {
            assert!(chat.thread.is_none());
            assert_eq!(chat.active_conversation.as_ref(), Some(&id));
        });
        chat.update(&mut cx, |chat, cx| chat.list_threads(false, cx));
        back(&mut cx);
        chat.read_with(&cx, |chat, _| {
            assert!(chat.thread_list.is_none());
            assert_eq!(chat.active_conversation.as_ref(), Some(&id));
        });
        assert!(changes.is_empty(), "Back stays enabled inside the chat");
        back(&mut cx);
        assert!(chat.read_with(&cx, |chat, _| chat.active_conversation.is_none()));
        assert!(!changes.try_recv().unwrap());

        app.update_in(&mut cx, |app, window, cx| {
            app.start_adding_account(window, cx)
        });
        draw(&mut cx);
        assert!(changes.try_recv().unwrap());
        back(&mut cx);
        assert!(!app.read_with(&cx, |app, _| app.adding_account));
        assert!(!changes.try_recv().unwrap());

        app.update_in(&mut cx, |app, window, cx| {
            let account = chat.read(cx).active_account.clone().unwrap();
            app.security
                .update(cx, |panel, cx| panel.open(&account, window, cx));
        });
        draw(&mut cx);
        assert!(changes.try_recv().unwrap());
        back(&mut cx);
        assert!(!changes.try_recv().unwrap());

        chat.update(&mut cx, |chat, cx| {
            chat.accounts[0].recovery = crate::state::RecoveryTask::NewKey("test key".into());
            cx.notify();
        });
        draw(&mut cx);
        assert!(changes.try_recv().unwrap());
        back(&mut cx);
        assert!(chat.read_with(&cx, |chat, _| matches!(
            chat.accounts[0].recovery,
            crate::state::RecoveryTask::NewKey(_)
        )));
        assert!(changes.is_empty());
    }

    #[gpui::test]
    fn each_conversation_keeps_its_own_draft(cx: &mut TestAppContext) {
        cx.update(gpui_base::init);
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        let mut view = None;
        let window = cx.add_window(|window, cx| {
            let app =
                cx.new(|cx| AnemoApp::new(chat.clone(), PlatformHooks::default(), window, cx));
            view = Some(app.clone());
            gpui_base::Root::new(app, window, cx)
        });
        let app = view.unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let ana = Conversation::new("ana@example.net", "Ana", ConversationKind::Direct);
        let bo = Conversation::new("bo@example.net", "Bo", ConversationKind::Direct);
        let (a, b) = (ana.id.clone(), bo.id.clone());
        chat.update(&mut cx, |chat, cx| {
            chat.add_demo_account(
                Protocol::Xmpp,
                "me@example.net",
                vec![
                    BackendEvent::Room(RoomEvent::ConversationUpserted(ana)),
                    BackendEvent::Room(RoomEvent::ConversationUpserted(bo)),
                ],
                cx,
            );
        });
        let write = |cx: &mut VisualTestContext, text: &str| {
            app.update_in(cx, |app, window, cx| {
                app.composer
                    .update(cx, |s, cx| s.set_value(text.to_owned(), window, cx))
            });
        };
        let open = |cx: &mut VisualTestContext, id: &anemo_core::ConversationId| {
            app.update(cx, |app, cx| app.open_conversation(id.clone(), cx));
            cx.run_until_parked();
        };
        let written = |cx: &mut VisualTestContext| {
            app.read_with(cx, |app, cx| app.composer.read(cx).value().to_string())
        };

        open(&mut cx, &a);
        write(&mut cx, "for Ana");
        open(&mut cx, &b);
        assert_eq!(
            written(&mut cx),
            "",
            "Ana's text does not follow into Bo's chat"
        );
        write(&mut cx, "for Bo");
        open(&mut cx, &a);
        assert_eq!(written(&mut cx), "for Ana");

        // Editing a message borrows the composer; leaving keeps the draft
        // from before the edit, not the edited text.
        let mut own = Message::text("m1", "me@example.net", "sent earlier", 1);
        own.own = true;
        app.update_in(&mut cx, |app, window, cx| {
            app.start_editing(&own, window, cx)
        });
        assert_eq!(written(&mut cx), "sent earlier");
        open(&mut cx, &b);
        assert_eq!(written(&mut cx), "for Bo");
        open(&mut cx, &a);
        assert_eq!(written(&mut cx), "for Ana");

        // Drafts outlive the app.
        chat.read_with(&cx, |chat, _| {
            let account = chat.active_account.clone().unwrap();
            let reloaded = crate::drafts::Drafts::load(dir.path().join("drafts.json"));
            assert_eq!(reloaded.get(&(account, b.clone(), None)), Some("for Bo"));
        });
    }

    fn m(id: &str) -> Message {
        Message::text(id, "s", id, 0)
    }

    #[test]
    fn typing_line_names_up_to_three() {
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(typing_line(&[]), None);
        assert_eq!(typing_line(&names(&["Ana"])).unwrap(), "Ana is typing…");
        assert_eq!(
            typing_line(&names(&["Ana", "Kofi"])).unwrap(),
            "Ana and Kofi are typing…"
        );
        assert_eq!(
            typing_line(&names(&["A", "B", "C", "D"])).unwrap(),
            "Several people are typing…"
        );
    }

    #[test]
    fn changed_range_finds_prepend_append_and_edit() {
        let old = vec![m("a"), m("b")];
        assert_eq!(changed_range(&old, &[m("x"), m("a"), m("b")]), (0, 0, 1));
        assert_eq!(changed_range(&old, &[m("a"), m("b"), m("c")]), (2, 2, 3));
        let mut edited = m("b");
        edited.body = "changed".into();
        assert_eq!(changed_range(&old, &[m("a"), edited]), (1, 2, 2));
        assert_eq!(changed_range(&old, &old), (2, 2, 2));
        assert_eq!(changed_range(&[], &[m("a")]), (0, 0, 1));
        assert_eq!(changed_range(&[m("a"), m("a")], &[m("a")]), (1, 2, 1));
    }

    struct DummyAudio;
    impl crate::AudioDevice for DummyAudio {
        fn play(&self, _: &std::path::Path) -> Result<(), String> {
            Ok(())
        }
        fn pause(&self) {}
        fn resume(&self) {}
        fn stop(&self) {}
        fn seek(&self, _: u64) {}
        fn status(&self) -> Option<crate::PlaybackStatus> {
            None
        }
        fn recording_extension(&self) -> String {
            "ogg".into()
        }
        fn start_recording(&self, _: &std::path::Path) -> Result<(), String> {
            Ok(())
        }
        fn level(&self) -> f32 {
            0.7
        }
        fn finish_recording(&self) -> Result<u64, String> {
            Ok(2400)
        }
        fn cancel_recording(&self) {}
    }

    /// A player whose video, 16 × 8 for 4 seconds, moves only when told.
    #[derive(Default)]
    struct DummyVideo {
        /// What it was asked to do.
        asked: std::cell::RefCell<Vec<String>>,
        state: std::cell::RefCell<Option<crate::VideoStatus>>,
        new_frame: std::cell::Cell<bool>,
    }

    impl DummyVideo {
        fn ask(&self, what: impl Into<String>, change: impl FnOnce(&mut crate::VideoStatus)) {
            self.asked.borrow_mut().push(what.into());
            change(self.state.borrow_mut().as_mut().unwrap());
        }

        fn asked(&self) -> Vec<String> {
            self.asked.take()
        }
    }

    struct DummyDevice(Rc<DummyVideo>);

    impl crate::VideoDevice for DummyDevice {
        fn open(
            &self,
            path: &std::path::Path,
            mime: &str,
        ) -> Result<Rc<dyn crate::VideoPlayer>, String> {
            assert!(path.is_file());
            self.0.state.replace(Some(crate::VideoStatus {
                playback: crate::PlaybackStatus {
                    position_ms: 0,
                    duration_ms: Some(4000),
                    playing: true,
                    finished: false,
                },
                loading: false,
                muted: false,
                size: Some((16, 8)),
                error: None,
            }));
            self.0.new_frame.set(true);
            self.0.ask(format!("open {mime}"), |_| {});
            Ok(self.0.clone())
        }
    }

    impl crate::VideoPlayer for DummyVideo {
        fn play(&self) {
            self.ask("play", |s| s.playback.playing = true);
        }
        fn pause(&self) {
            self.ask("pause", |s| s.playback.playing = false);
        }
        fn seek(&self, ms: u64) {
            self.ask(format!("seek {ms}"), |s| s.playback.position_ms = ms);
        }
        fn set_muted(&self, muted: bool) {
            self.ask(format!("mute {muted}"), |s| s.muted = muted);
        }
        fn status(&self) -> crate::VideoStatus {
            self.state.borrow().clone().unwrap()
        }
        fn frame(&self, _: (u32, u32)) -> Option<crate::VideoFrame> {
            self.new_frame.take().then(|| crate::VideoFrame {
                width: 16,
                height: 8,
                bgra: vec![255; 16 * 8 * 4],
            })
        }
    }

    #[allow(clippy::type_complexity)]
    fn chat_fixture(
        cx: &mut TestAppContext,
    ) -> (
        VisualTestContext,
        Entity<AnemoApp>,
        Entity<ChatState>,
        async_channel::Receiver<BackendCommand>,
        tempfile::TempDir,
        AccountId,
    ) {
        cx.update(gpui_base::init);
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        let mut view = None;
        let window = cx.add_window(|window, cx| {
            let app = cx.new(|cx| {
                AnemoApp::new(
                    chat.clone(),
                    PlatformHooks {
                        audio: Some(Rc::new(DummyAudio)),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            view = Some(app.clone());
            gpui_base::Root::new(app, window, cx)
        });
        let app = view.unwrap();
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let (id, rx) = chat.update(&mut vcx, |chat, cx| {
            chat.add_offline_account(
                Protocol::Matrix,
                "@me:example.org",
                vec![
                    BackendEvent::Room(RoomEvent::ConversationUpserted(Conversation::new(
                        "!a:example.org",
                        "A",
                        ConversationKind::Group,
                    ))),
                    BackendEvent::Room(RoomEvent::ConversationUpserted(Conversation::new(
                        "!b:example.org",
                        "B",
                        ConversationKind::Group,
                    ))),
                ],
                cx,
            )
        });
        app.update(&mut vcx, |app, cx| {
            app.open_conversation(ConversationId("!a:example.org".into()), cx)
        });
        vcx.run_until_parked();
        while rx.try_recv().is_ok() {}
        (vcx, app, chat, rx, dir, id)
    }

    fn photo() -> Message {
        let mut m = Message::text("42", "@bo:example.org", "", 100);
        m.attachment = Some(Attachment {
            kind: AttachmentKind::Image,
            name: "photo.jpg".into(),
            mime: Some("image/jpeg".into()),
            ..Default::default()
        });
        m
    }

    #[gpui::test]
    fn failed_download_preserves_existing_file(cx: &mut TestAppContext) {
        let (mut cx, app, chat, rx, dir, id) = chat_fixture(cx);
        let p = dir.path().join("photo.jpg");
        std::fs::write(&p, b"original").unwrap();
        app.update(&mut cx, |app, cx| app.save(&photo(), cx));
        cx.simulate_new_path_selection(|_| Some(p.clone()));
        cx.run_until_parked();
        let mut failed = false;
        while let Ok(cmd) = rx.try_recv() {
            if let BackendCommand::Media(MediaCommand::SaveMedia { path, .. }) = cmd {
                assert_eq!(path, p);
                failed = true;
                chat.update(&mut cx, |chat, cx| {
                    chat.apply_test_event(
                        id.clone(),
                        BackendEvent::Media(MediaEvent::SaveFailed {
                            path,
                            error: "download failed".into(),
                        }),
                        cx,
                    )
                });
            }
        }
        cx.run_until_parked();
        assert!(failed);
        assert_eq!(
            std::fs::read(&p).ok().as_deref(),
            Some(b"original".as_slice()),
            "original file should survive download failure"
        );
    }

    #[gpui::test]
    fn changing_conversation_cancels_pending_file_picker(cx: &mut TestAppContext) {
        let (mut cx, app, chat, rx, dir, id) = chat_fixture(cx);
        app.update(&mut cx, |app, cx| app.attach(cx));
        assert!(cx.did_prompt_for_paths());
        chat.update(&mut cx, |chat, cx| {
            chat.notification_opened(id, ConversationId("!b:example.org".into()), None, cx)
        });
        cx.run_until_parked();
        cx.simulate_path_prompt_response(|_| Some(vec![dir.path().join("photo.jpg")]));
        cx.run_until_parked();
        assert!(
            !std::iter::from_fn(|| rx.try_recv().ok()).any(|cmd| matches!(
                cmd,
                BackendCommand::Message(MessageCommand::SendFile { .. })
            ))
        );
    }

    #[gpui::test]
    fn changing_threads_cancels_pending_save_as(cx: &mut TestAppContext) {
        let (mut cx, app, _chat, rx, dir, _id) = chat_fixture(cx);
        app.update_in(&mut cx, |app, window, cx| {
            app.open_thread("$one".into(), window, cx);
            app.save(&photo(), cx);
        });
        app.update_in(&mut cx, |app, window, cx| {
            app.open_thread("$two".into(), window, cx);
        });
        cx.simulate_new_path_selection(|_| Some(dir.path().join("photo.jpg")));
        cx.run_until_parked();
        assert!(
            !std::iter::from_fn(|| rx.try_recv().ok())
                .any(|cmd| matches!(cmd, BackendCommand::Media(MediaCommand::SaveMedia { .. })))
        );
    }

    #[gpui::test]
    fn leaving_thread_cancels_recording(cx: &mut TestAppContext) {
        let (mut cx, app, _chat, rx, _dir, _id) = chat_fixture(cx);
        app.update_in(&mut cx, |app, window, cx| {
            app.open_thread("$one".into(), window, cx)
        });
        app.update(&mut cx, |app, cx| app.start_recording(cx));
        cx.executor().advance_clock(Duration::from_secs(2));
        assert!(app.read_with(&cx, |app, _| app.media.recording()));
        app.update_in(&mut cx, |app, window, cx| app.back(window, cx));
        cx.executor().advance_clock(Duration::from_secs(1));
        assert!(!app.read_with(&cx, |app, _| app.media.recording()));
        assert!(
            !std::iter::from_fn(|| rx.try_recv().ok()).any(|cmd| matches!(
                cmd,
                BackendCommand::Message(MessageCommand::SendVoice { .. })
            ))
        );
    }

    #[gpui::test]
    fn reopening_room_restarts_history_pagination(cx: &mut TestAppContext) {
        let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
        let room = ConversationId("!a:example.org".into());
        let page = |start| {
            BackendEvent::Timeline(TimelineEvent::TimelineReset {
                conversation: room.clone(),
                messages: (start..60)
                    .map(|n| Message::text(n.to_string(), "@bo:example.org", "text", n))
                    .collect(),
            })
        };
        chat.update(&mut cx, |chat, cx| {
            chat.apply_test_event(id.clone(), page(0), cx);
            chat.apply_test_event(
                id.clone(),
                BackendEvent::Timeline(TimelineEvent::HistoryExhausted(room.clone())),
                cx,
            );
        });
        app.update(&mut cx, |app, cx| {
            app.open_conversation(ConversationId("!b:example.org".into()), cx)
        });
        while rx.try_recv().is_ok() {}
        app.update(&mut cx, |app, cx| app.open_conversation(room.clone(), cx));
        chat.update(&mut cx, |chat, cx| {
            chat.apply_test_event(id, page(40), cx);
            chat.load_older(cx);
            assert_eq!(chat.active_timeline().unwrap().len(), 20);
        });
        let mut loaded = false;
        while let Ok(cmd) = rx.try_recv() {
            if matches!(cmd, BackendCommand::Conversation(ConversationCommand::LoadOlder(ref r)) if r == &room)
            {
                loaded = true
            }
        }
        assert!(
            loaded,
            "reopening room with shorter timeline prevented automatic and manual pagination"
        );
    }

    #[gpui::test]
    fn reselecting_room_preserves_edit(cx: &mut TestAppContext) {
        let (mut cx, app, _chat, rx, _dir, _id) = chat_fixture(cx);
        let mut m = Message::text("m1", "@me:example.org", "sent earlier", 1);
        m.own = true;
        app.update_in(&mut cx, |app, window, cx| {
            app.set_composer("saved draft".into(), window, cx);
            app.start_editing(&m, window, cx);
            app.set_composer("edited".into(), window, cx);
        });
        app.update(&mut cx, |app, cx| {
            app.open_conversation(ConversationId("!a:example.org".into()), cx)
        });
        cx.run_until_parked();
        app.update_in(&mut cx, |app, window, cx| app.send(window, cx));
        assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(|cmd| {
            matches!(cmd, BackendCommand::Message(MessageCommand::EditMessage { message_id, body, .. })
                if message_id == "m1" && body == "edited")
        }));
    }

    #[gpui::test]
    fn logging_out_discards_unsaved_draft(cx: &mut TestAppContext) {
        let (mut cx, app, chat, _rx, dir, id) = chat_fixture(cx);
        app.update_in(&mut cx, |app, window, cx| {
            app.set_composer("unsubmitted".into(), window, cx)
        });
        chat.update(&mut cx, |chat, cx| {
            chat.apply_test_event(id.clone(), BackendEvent::LoggedOut, cx);
            cx.notify();
        });
        cx.run_until_parked();
        let reloaded = crate::drafts::Drafts::load(dir.path().join("drafts.json"));
        assert_eq!(
            reloaded.get(&(id, ConversationId("!a:example.org".into()), None)),
            None
        );
    }

    #[gpui::test]
    fn thread_media_cache_distinguishes_events(cx: &mut TestAppContext) {
        use std::sync::{Arc, Mutex};
        let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
        let opened = Arc::new(Mutex::new(Vec::new()));
        app.update(&mut cx, |app, _| {
            let record = opened.clone();
            app.hooks.open_file = Some(Arc::new(move |p, _| {
                record.lock().unwrap().push(std::fs::read(p).unwrap());
                Ok(())
            }));
        });
        for (root, event, bytes) in [("$one", "$photo1", "first"), ("$two", "$photo2", "second")] {
            let mut m = photo();
            m.id = "thread-1".into();
            m.event_id = Some(event.into());
            app.update_in(&mut cx, |app, window, cx| {
                app.open_thread(root.into(), window, cx)
            });
            chat.update(&mut cx, |chat, cx| {
                chat.apply_test_event(
                    id.clone(),
                    BackendEvent::Timeline(TimelineEvent::ThreadReset {
                        conversation: ConversationId("!a:example.org".into()),
                        root: root.into(),
                        messages: vec![m.clone()],
                    }),
                    cx,
                )
            });
            app.update(&mut cx, |app, cx| app.open_media(&m, cx));
            while let Ok(cmd) = rx.try_recv() {
                if let BackendCommand::Media(MediaCommand::SaveMedia { path, .. }) = cmd {
                    std::fs::write(&path, bytes).unwrap();
                    chat.update(&mut cx, |chat, cx| {
                        chat.apply_test_event(
                            id.clone(),
                            BackendEvent::Media(MediaEvent::Saved(path)),
                            cx,
                        )
                    });
                }
            }
            cx.run_until_parked();
            app.update_in(&mut cx, |app, window, cx| app.back(window, cx));
        }
        let seen = opened
            .lock()
            .unwrap()
            .iter()
            .map(|s| String::from_utf8_lossy(s).to_string())
            .collect::<Vec<_>>();
        assert_eq!(seen, vec!["first", "second"]);
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbaImage::from_pixel(width, height, image::Rgba([40, 120, 200, 255]))
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    fn saves(rx: &async_channel::Receiver<BackendCommand>) -> Vec<std::path::PathBuf> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|cmd| match cmd {
                BackendCommand::Media(MediaCommand::SaveMedia { path, .. }) => Some(path),
                _ => None,
            })
            .collect()
    }

    #[gpui::test]
    fn a_viewed_picture_downloads_once_and_back_closes_it(cx: &mut TestAppContext) {
        let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
        let m = photo();
        chat.update(&mut cx, |chat, cx| {
            chat.apply_test_event(
                id.clone(),
                BackendEvent::Timeline(TimelineEvent::TimelineReset {
                    conversation: ConversationId("!a:example.org".into()),
                    messages: vec![m.clone()],
                }),
                cx,
            )
        });
        cx.run_until_parked();
        while rx.try_recv().is_ok() {}
        // Two quick taps share one download.
        app.update_in(&mut cx, |app, window, cx| {
            app.view_media(&m, window, cx);
            app.view_media(&m, window, cx);
        });
        let saved = saves(&rx);
        assert_eq!(saved.len(), 1, "{saved:?}");
        assert!(app.read_with(&cx, |app, _| app.viewing()));
        assert_eq!(app.read_with(&cx, |app, _| app.viewed_pixels()), None);
        std::fs::write(&saved[0], png(6, 4)).unwrap();
        chat.update(&mut cx, |chat, cx| {
            chat.apply_test_event(
                id.clone(),
                BackendEvent::Media(MediaEvent::Saved(saved[0].clone())),
                cx,
            )
        });
        cx.run_until_parked();
        assert_eq!(
            app.read_with(&cx, |app, _| app.viewed_pixels()),
            Some((6, 4))
        );
        // Viewed again, it comes from the cache.
        app.update_in(&mut cx, |app, window, cx| app.view_media(&m, window, cx));
        cx.run_until_parked();
        assert_eq!(saves(&rx), Vec::<std::path::PathBuf>::new());
        assert_eq!(
            app.read_with(&cx, |app, _| app.viewed_pixels()),
            Some((6, 4))
        );
        app.update_in(&mut cx, |app, window, cx| app.system_back(window, cx));
        assert!(!app.read_with(&cx, |app, _| app.viewing()));
    }

    #[gpui::test]
    fn a_whole_preview_is_viewed_without_downloading(cx: &mut TestAppContext) {
        let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
        let m = photo();
        let conversation = ConversationId("!a:example.org".into());
        chat.update(&mut cx, |chat, cx| {
            chat.apply_test_event(
                id.clone(),
                BackendEvent::Timeline(TimelineEvent::TimelineReset {
                    conversation: conversation.clone(),
                    messages: vec![m.clone()],
                }),
                cx,
            );
            chat.load_media(m.id.clone());
            // As XMPP sends every preview.
            chat.apply_test_event(
                id.clone(),
                BackendEvent::Media(MediaEvent::Media {
                    conversation,
                    message_id: m.id.clone(),
                    thumbnail: true,
                    whole: true,
                    result: Ok(std::sync::Arc::new(png(5, 3))),
                }),
                cx,
            );
        });
        cx.run_until_parked();
        while rx.try_recv().is_ok() {}
        app.update_in(&mut cx, |app, window, cx| app.view_media(&m, window, cx));
        cx.run_until_parked();
        assert_eq!(saves(&rx), Vec::<std::path::PathBuf>::new());
        assert_eq!(
            app.read_with(&cx, |app, _| app.viewed_pixels()),
            Some((5, 3))
        );
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    /// The viewer open on the first of two pictures, 1200 × 900, whose
    /// previews are whole.
    fn viewing_two_pictures(
        cx: &mut TestAppContext,
    ) -> (
        VisualTestContext,
        Entity<AnemoApp>,
        Vec<Message>,
        tempfile::TempDir,
    ) {
        cx.update(bind_keys);
        let (mut cx, app, chat, _rx, dir, id) = chat_fixture(cx);
        let conversation = ConversationId("!a:example.org".into());
        let pictures: Vec<Message> = ["p1", "p2"]
            .into_iter()
            .map(|name| {
                let mut m = photo();
                m.id = name.into();
                m
            })
            .collect();
        chat.update(&mut cx, |chat, cx| {
            chat.apply_test_event(
                id.clone(),
                BackendEvent::Timeline(TimelineEvent::TimelineReset {
                    conversation: conversation.clone(),
                    messages: pictures.clone(),
                }),
                cx,
            );
            for m in &pictures {
                chat.load_media(m.id.clone());
                chat.apply_test_event(
                    id.clone(),
                    BackendEvent::Media(MediaEvent::Media {
                        conversation: conversation.clone(),
                        message_id: m.id.clone(),
                        thumbnail: true,
                        whole: true,
                        result: Ok(std::sync::Arc::new(png(1200, 900))),
                    }),
                    cx,
                );
            }
        });
        draw(&mut cx);
        app.update_in(&mut cx, |app, window, cx| {
            app.view_media(&pictures[0], window, cx)
        });
        draw(&mut cx);
        (cx, app, pictures, dir)
    }

    fn clip(id: &str) -> Message {
        let mut m = Message::text(id, "@bo:example.org", "", 100);
        m.attachment = Some(Attachment {
            kind: AttachmentKind::Video,
            name: "clip.mp4".into(),
            mime: Some("video/mp4".into()),
            ..Default::default()
        });
        m
    }

    #[gpui::test]
    fn a_video_plays_in_the_viewer(cx: &mut TestAppContext) {
        cx.update(bind_keys);
        let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
        let video = Rc::new(DummyVideo::default());
        let device = Rc::new(DummyDevice(video.clone()));
        app.update(&mut cx, |app, _| app.hooks.video = Some(device));
        let conversation = ConversationId("!a:example.org".into());
        let clips = [clip("v1"), clip("v2")];
        chat.update(&mut cx, |chat, cx| {
            chat.apply_test_event(
                id.clone(),
                BackendEvent::Timeline(TimelineEvent::TimelineReset {
                    conversation: conversation.clone(),
                    messages: clips.to_vec(),
                }),
                cx,
            );
        });
        draw(&mut cx);
        while rx.try_recv().is_ok() {}

        app.update_in(&mut cx, |app, window, cx| {
            app.open_attachment(&clips[0], window, cx)
        });
        draw(&mut cx);
        assert!(app.read_with(&cx, |app, _| app.viewing()));
        assert_eq!(app.read_with(&cx, |app, _| app.film_status()), None);
        let saved = saves(&rx);
        assert_eq!(saved.len(), 1, "{saved:?}");
        std::fs::write(&saved[0], b"a video").unwrap();
        chat.update(&mut cx, |chat, cx| {
            chat.apply_test_event(
                id.clone(),
                BackendEvent::Media(MediaEvent::Saved(saved[0].clone())),
                cx,
            )
        });
        draw(&mut cx);
        assert_eq!(video.asked(), ["open video/mp4"]);

        // The space bar and a click on the picture pause it and go on.
        cx.simulate_keystrokes("space");
        draw(&mut cx);
        let middle = app.update_in(&mut cx, |app, window, cx| app.viewer_middle(window, cx));
        cx.simulate_click(middle, gpui::Modifiers::default());
        draw(&mut cx);
        cx.simulate_keystrokes("m");
        assert_eq!(video.asked(), ["pause", "play", "mute true"]);

        // What the player says shows a tick later.
        video
            .state
            .borrow_mut()
            .as_mut()
            .unwrap()
            .playback
            .position_ms = 2500;
        cx.executor().advance_clock(Duration::from_millis(20));
        draw(&mut cx);
        let status = app.read_with(&cx, |app, _| app.film_status()).unwrap();
        assert_eq!(status.playback.position_ms, 2500);

        // Dragging the slider pauses, and lets it play on after.
        app.update(&mut cx, |app, cx| {
            app.drag_film(1., cx);
            app.drag_film(2., cx);
            app.drop_film(3., cx);
        });
        assert_eq!(
            video.asked(),
            ["pause", "seek 1000", "seek 2000", "seek 3000", "play"]
        );

        // One that turns out not to be playable stops, and stays so: its
        // sound would play alone.
        video.state.borrow_mut().as_mut().unwrap().error = Some("no decoder".into());
        cx.executor().advance_clock(Duration::from_millis(20));
        draw(&mut cx);
        cx.simulate_keystrokes("space");
        assert_eq!(video.asked(), ["pause"]);

        // The next one stops this one, and closing the viewer both.
        cx.simulate_keystrokes("right");
        draw(&mut cx);
        assert_eq!(Rc::strong_count(&video), 2, "the test's and the device's");
        assert_eq!(saves(&rx).len(), 1);
        cx.simulate_keystrokes("escape");
        draw(&mut cx);
        assert!(!app.read_with(&cx, |app, _| app.viewing()));
    }

    #[gpui::test]
    fn a_video_opens_in_another_app_without_a_player(cx: &mut TestAppContext) {
        let (mut cx, app, _chat, rx, _dir, _id) = chat_fixture(cx);
        app.update_in(&mut cx, |app, window, cx| {
            app.open_attachment(&clip("v1"), window, cx)
        });
        assert!(!app.read_with(&cx, |app, _| app.viewing()));
        assert_eq!(saves(&rx).len(), 1);
    }

    #[gpui::test]
    fn the_viewer_answers_keys_the_wheel_pinches_drags_and_clicks(cx: &mut TestAppContext) {
        use gpui::{
            Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PinchEvent, ScrollDelta,
            ScrollEvent, TouchPhase, point, px,
        };
        let (mut cx, app, pictures, _dir) = viewing_two_pictures(cx);
        let state = |cx: &mut VisualTestContext| {
            app.read_with(cx, |app, _| app.viewer_state())
                .expect("viewing")
        };
        let zoom = |cx: &mut VisualTestContext| state(cx).1;
        let middle = app.update_in(&mut cx, |app, window, cx| app.viewer_middle(window, cx));

        cx.simulate_keystrokes("=");
        draw(&mut cx);
        assert!((zoom(&mut cx) - 1.5).abs() < 1e-4, "{:?}", state(&mut cx));
        cx.simulate_keystrokes("0");
        draw(&mut cx);
        assert_eq!(zoom(&mut cx), 1.);

        cx.simulate_event(ScrollEvent {
            position: middle,
            delta: ScrollDelta::Lines(point(0., 1.)),
            ..Default::default()
        });
        draw(&mut cx);
        assert_ne!(zoom(&mut cx), 1., "the wheel zooms");
        cx.simulate_keystrokes("0");
        draw(&mut cx);

        for (delta, phase) in [
            (0., TouchPhase::Started),
            (0.5, TouchPhase::Moved),
            (0., TouchPhase::Ended),
        ] {
            cx.simulate_event(PinchEvent {
                position: middle,
                delta,
                modifiers: Modifiers::default(),
                phase,
            });
        }
        draw(&mut cx);
        assert!((zoom(&mut cx) - 1.5).abs() < 1e-4, "{:?}", state(&mut cx));

        // The test window is 1920 wide at scale 2: zoomed in all the way,
        // two of its pixels to one of the picture's, it is 2400 wide.
        cx.simulate_keystrokes("0 = =");
        draw(&mut cx);
        assert_eq!(state(&mut cx).2, (0., 0.));
        let to = middle + point(px(-100.), px(-50.));
        cx.simulate_mouse_down(middle, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        draw(&mut cx);
        assert_eq!(state(&mut cx).2, (-100., -50.));

        // A double click shows the whole picture again.
        for click_count in [1, 2] {
            cx.simulate_event(MouseDownEvent {
                position: middle,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count,
                first_mouse: false,
            });
            cx.simulate_event(MouseUpEvent {
                position: middle,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count,
            });
        }
        draw(&mut cx);
        assert_eq!((zoom(&mut cx), state(&mut cx).2), (1., (0., 0.)));

        cx.simulate_keystrokes("right");
        draw(&mut cx);
        assert_eq!(state(&mut cx).0, "p2");
        cx.simulate_keystrokes("right");
        draw(&mut cx);
        assert_eq!(state(&mut cx).0, "p2", "nothing after the last");
        cx.simulate_keystrokes("left");
        draw(&mut cx);
        assert_eq!(state(&mut cx).0, "p1");

        // A click on the picture leaves it; one beside it closes.
        cx.simulate_click(middle, Modifiers::default());
        draw(&mut cx);
        assert!(app.read_with(&cx, |app, _| app.viewing()));
        cx.simulate_click(middle - point(px(700.), px(0.)), Modifiers::default());
        draw(&mut cx);
        assert!(!app.read_with(&cx, |app, _| app.viewing()));

        app.update_in(&mut cx, |app, window, cx| {
            app.view_media(&pictures[1], window, cx)
        });
        draw(&mut cx);
        cx.simulate_keystrokes("escape");
        draw(&mut cx);
        assert!(!app.read_with(&cx, |app, _| app.viewing()));
    }

    #[gpui::test]
    fn the_viewer_follows_a_finger(cx: &mut TestAppContext) {
        use gpui::{Pixels, Point, TouchDragEvent, TouchPhase, point, px};
        let (mut cx, app, _pictures, _dir) = viewing_two_pictures(cx);
        let state = |cx: &mut VisualTestContext| app.read_with(cx, |app, _| app.viewer_state());
        let middle = app.update_in(&mut cx, |app, window, cx| app.viewer_middle(window, cx));
        // A finger from `from` moved by `by`, in four steps, then lifted.
        let slide = |cx: &mut VisualTestContext, from: Point<Pixels>, by: Point<Pixels>| {
            let event = |phase, position| TouchDragEvent {
                phase,
                start_position: from,
                position,
            };
            cx.simulate_event(event(TouchPhase::Started, from));
            for step in 1..=4 {
                cx.simulate_event(event(TouchPhase::Moved, from + by * (step as f32 / 4.)));
            }
            cx.simulate_event(event(TouchPhase::Ended, from + by));
            draw(cx);
        };

        // Past a fifth of the width, a swipe steps; at the end, nothing.
        slide(&mut cx, middle, point(px(-600.), px(0.)));
        assert_eq!(state(&mut cx).unwrap().0, "p2");
        slide(&mut cx, middle, point(px(-600.), px(0.)));
        assert_eq!(state(&mut cx).unwrap().0, "p2");
        slide(&mut cx, middle, point(px(200.), px(0.)));
        assert_eq!(state(&mut cx).unwrap().0, "p2", "too short to step");
        slide(&mut cx, middle, point(px(600.), px(0.)));
        assert_eq!(state(&mut cx).unwrap(), ("p1".into(), 1., (0., 0.)));

        // A double tap zooms in; then the finger moves the picture.
        slide(&mut cx, middle, Point::default());
        slide(&mut cx, middle, Point::default());
        assert_eq!(state(&mut cx).unwrap().1, 2.);
        slide(&mut cx, middle, point(px(-100.), px(-50.)));
        assert_eq!(state(&mut cx).unwrap().2, (-100., -50.));
        slide(&mut cx, middle, Point::default());
        slide(&mut cx, middle, Point::default());
        assert_eq!(state(&mut cx).unwrap().1, 1.);

        // Pulled a little, it stays; pulled further, it goes.
        slide(&mut cx, middle, point(px(0.), px(60.)));
        assert!(state(&mut cx).is_some());
        slide(&mut cx, middle, point(px(0.), px(200.)));
        assert_eq!(state(&mut cx), None);
    }

    #[gpui::test]
    fn failed_history_request_can_be_retried(cx: &mut TestAppContext) {
        let (mut cx, _app, chat, rx, _dir, id) = chat_fixture(cx);
        let room = ConversationId("!a:example.org".into());
        chat.update(&mut cx, |chat, cx| {
            chat.apply_test_event(
                id.clone(),
                BackendEvent::Timeline(TimelineEvent::TimelineReset {
                    conversation: room.clone(),
                    messages: vec![Message::text("42", "@someone:example.org", "Hi", 42)],
                }),
                cx,
            );
            chat.load_older(cx);
            assert!(chat.active_timeline().unwrap().loading_older);
            while rx.try_recv().is_ok() {}
            chat.apply_test_event(
                id,
                BackendEvent::Timeline(TimelineEvent::HistoryPageFinished {
                    conversation: room.clone(),
                    thread: None,
                    error: Some("Loading history failed: timeout".to_string()),
                }),
                cx,
            );
            chat.load_older(cx);
        });
        assert!(
            matches!(
                rx.try_recv(),
                Ok(BackendCommand::Conversation(
                    ConversationCommand::LoadOlder(_)
                ))
            ),
            "cannot retry loading history after error"
        );
    }

    #[gpui::test]
    fn history_completion_only_releases_its_own_timeline(cx: &mut TestAppContext) {
        let (mut cx, _app, chat, rx, _dir, id) = chat_fixture(cx);
        let room = ConversationId("!a:example.org".into());
        chat.update(&mut cx, |chat, cx| {
            chat.open_thread("$current".into(), cx);
            while rx.try_recv().is_ok() {}
            for thread in [
                None,
                Some("$previous".to_string()),
                Some("$current".to_string()),
            ] {
                let current = thread.as_deref() == Some("$current");
                chat.apply_test_event(
                    id.clone(),
                    BackendEvent::Timeline(TimelineEvent::HistoryPageFinished {
                        conversation: room.clone(),
                        thread,
                        error: Some("timeout".into()),
                    }),
                    cx,
                );
                assert_eq!(chat.active_timeline().unwrap().loading_older, !current);
                chat.load_older(cx);
                if !current {
                    assert!(rx.is_empty());
                }
            }
        });
        assert!(
            matches!(rx.try_recv(), Ok(BackendCommand::Thread(ThreadCommand::LoadOlderInThread(c))) if c == room)
        );
    }

    #[gpui::test]
    fn reselecting_active_account_preserves_conversation(cx: &mut TestAppContext) {
        let (mut cx, app, chat, _rx, _dir, id) = chat_fixture(cx);
        let room = ConversationId("!a:example.org".into());
        chat.update(&mut cx, |chat, cx| {
            chat.apply_test_event(
                id.clone(),
                BackendEvent::Timeline(TimelineEvent::TimelineReset {
                    conversation: room.clone(),
                    messages: vec![Message::text("42", "@someone:example.org", "Hi", 42)],
                }),
                cx,
            );
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(window.viewport_size().width >= px(WIDE_LAYOUT));
            let _ = window.draw(cx);
        });
        assert_eq!(app.read_with(&cx, |app, _| app.shown.len()), 1);
        cx.simulate_click(gpui::point(px(32.), px(36.)), gpui::Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert_eq!(
            chat.read_with(&cx, |chat, _| chat.active_timeline().map(|t| t.len())),
            Some(1)
        );
        assert_eq!(
            app.read_with(&cx, |app, _| app.shown.len()),
            1,
            "reselecting active account hides the timeline"
        );
    }
}
