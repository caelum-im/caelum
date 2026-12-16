//! The root view: account rail, conversation list, timeline and composer,
//! laid out in three panes on wide windows and as a stack on phones.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use crate::widgets::Button;
use chrono::{Datelike as _, Local, TimeZone as _};
use conflux_core::{
    AccountId, Attachment, AttachmentKind, BackendCommand, ContactStatus, Conversation,
    ConversationDetails, ConversationKind, ConversationSecurity, DeviceTrust, Features,
    IdentityChange, IdentityTrust, KeyTrust, Member, Message, MessageKind, MessageState,
    NotifyLevel, PeerIdentity, Protocol, ReplyPreview, ReportTarget, ThreadSummary, format_size,
    group_fingerprint,
};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, FocusHandle, Focusable as _, FollowMode,
    FontWeight, Hsla, InteractiveElement as _, IntoElement, KeyBinding, ListAlignment, ListState,
    ObjectFit, ParentElement as _, PathPromptOptions, Pixels, Point, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Subscription, Task, Window,
    div, img, list, prelude::FluentBuilder as _, px, relative, size,
};
use gpui_base::input::{Input, InputEvent, InputState, TextareaState};
use gpui_base::{InputBase, v_virtual_list};

use crate::icons::{Icon, icon};
use crate::ime::Field;
use crate::login::LoginView;
use crate::mention;
use crate::motion::HoverFadeExt as _;
use crate::security::SecurityPanel;
use crate::settings::SettingsPanel;
use crate::state::{ChatEvent, ChatState, Connection, Preview};
use crate::theme::{Palette, Type as _};
use crate::widgets::{
    ButtonKind, Tone, avatar, avatar_or_image, badge, button, composer_field, empty_state,
    icon_button, icon_button_in, notice, on_text_click, selectable, target_size, text_field,
    with_status_dot, with_tooltip,
};
use crate::{NotificationAction, PlatformHooks};

gpui::actions!(
    conflux,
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
    let context = Some("ConfluxApp");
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
    ]);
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
const RAIL_WIDTH: f32 = 64.;
const SIDEBAR_WIDTH: f32 = 300.;
const CONVERSATION_ROW: f32 = 68.;
/// Whether Enter sends in the composer. Phones follow the mobile convention:
/// Enter starts a new line and the Send button sends.
const ENTER_SENDS: bool = !cfg!(target_os = "android");
/// Consecutive messages from one sender within this window share a header.
const GROUP_WINDOW_MS: i64 = 5 * 60 * 1000;
/// How wide the messages and the composer get: on a wide window, lines
/// that run across the whole screen are hard to follow.
const TIMELINE_MAX_WIDTH: f32 = 960.;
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
mod overlays;
mod rooms;
mod search;
mod spaces;

/// The visible layer that owns the next system Back action.
enum BackTarget {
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

pub struct ConfluxApp {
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
    topic_input: Entity<InputState>,
    invite_input: Entity<InputState>,
    /// The box under the account header that joins a room or adds a contact.
    add_box: Option<AddBox>,
    confirm_sign_out: bool,
    /// The message whose actions (react, reply, edit, delete) are showing.
    selected: Option<String>,
    /// The selected message's actions ask to confirm deleting it.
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
    /// The open conversation's encryption panel is showing.
    show_security: bool,
    /// The open conversation's notification settings are showing.
    show_notify: bool,
    /// The open conversation's details are showing.
    show_details: bool,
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
    emoji_columns: usize,
    decryption_help: Option<String>,
    compact: bool,
    /// The open menu, and where it was asked for.
    menu: Option<(MenuKind, Point<Pixels>)>,
    /// The menu last open, shown while it fades away.
    menu_last: Option<(MenuKind, Point<Pixels>)>,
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
    reorder: std::cell::RefCell<crate::motion::Reorder<conflux_core::ConversationId>>,
    _subscriptions: Vec<Subscription>,
}

impl ConfluxApp {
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
        let topic_input = cx.new(|cx| InputState::new(window, cx).placeholder("What it is about"));
        let invite_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("friend@example.org"));
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Words to find"));
        let emoji_input = cx.new(|cx| InputState::new(window, cx).placeholder("Search emoji"));
        let list_filter = cx.new(|cx| InputState::new(window, cx).placeholder("Search chats"));
        let switcher_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Go to a conversation"));
        hooks.bind_input(&composer, Field::Prose, window, cx);
        for input in [
            &create_name_input,
            &rename_input,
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
                ChatEvent::LoginFailed(_) | ChatEvent::ContinueInBrowser(_) => {}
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
            topic_input,
            invite_input,
            add_box: None,
            confirm_sign_out: false,
            selected: None,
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
            pushing: HashSet::new(),
            show_security: false,
            show_notify: false,
            show_details: false,
            confirm_remove: false,
            kept_alive: None,
            typing_idle: None,
            search_input,
            emoji: None,
            emoji_input,
            emoji_rows: Rc::new(Vec::new()),
            emoji_columns: emoji::MAX_COLUMNS,
            decryption_help: None,
            compact: false,
            menu: None,
            menu_last: None,
            list_returned: None,
            showed_chat: false,
            arrived: HashMap::new(),
            list_filter,
            switcher: false,
            switcher_input,
            switcher_ix: 0,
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
    pub fn demo_open(&mut self, id: conflux_core::ConversationId, cx: &mut Context<Self>) {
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
            self.open_conversation(conflux_core::ConversationId(address.into()), cx);
            self.show_security = encryption;
        }
    }

    /// Opens the account menu at the supplied location.
    #[cfg(feature = "demo")]
    pub fn demo_account_menu(&mut self, at: gpui::Point<Pixels>, cx: &mut Context<Self>) {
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

    /// Opens the open conversation's menu, as if its button were clicked at
    /// `at`.
    #[cfg(feature = "demo")]
    pub fn demo_room_menu(&mut self, at: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        self.toggle_menu(MenuKind::Room, at, cx);
    }

    /// Opens the conversation switcher.
    #[cfg(feature = "demo")]
    pub fn demo_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_switcher(window, cx);
    }

    /// Opens the "verify this device" dialog for the active account.
    #[cfg(feature = "demo")]
    pub fn demo_verify(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.chat.read(cx).active_account.clone() {
            self.security
                .update(cx, |panel, cx| panel.demo_open(id, cx));
        }
    }

    fn open_conversation(&mut self, id: conflux_core::ConversationId, cx: &mut Context<Self>) {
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
        self.selected = None;
        self.confirm_delete = false;
        self.replying_to = None;
        self.shown.clear();
        self.timeline.reset(0);
    }

    /// Forgets what belonged to the previous conversation.
    fn clear_conversation_ui(&mut self) {
        self.decryption_help = None;
        self.selected = None;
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
        if signed_in && self.security.read(cx).dialog_account(chat).is_some() {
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
                } else if self.confirm_delete {
                    self.cancel_delete(cx);
                } else if let Some(id) = self.selected.clone() {
                    self.toggle_selected(id, cx);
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
        // The picked file, or none if the user picked none.
        let picked: std::pin::Pin<
            Box<dyn std::future::Future<Output = anyhow::Result<Option<PathBuf>>>>,
        > = match &self.hooks.pick_file {
            Some(pick) => {
                let picked = pick();
                Box::pin(async move {
                    match picked.recv().await {
                        Ok(Ok(path)) => Ok(Some(path)),
                        Ok(Err(e)) => Err(anyhow::anyhow!(e)),
                        Err(_) => Ok(None),
                    }
                })
            }
            None => {
                let picked = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Send".into()),
                });
                Box::pin(async move {
                    match picked.await {
                        Ok(Ok(Some(mut paths))) if !paths.is_empty() => Ok(Some(paths.remove(0))),
                        Ok(Ok(_)) | Err(_) => Ok(None),
                        Ok(Err(e)) => Err(e),
                    }
                })
            }
        };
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
        for path in paths.iter().filter(|p| conflux_core::fs::is_file(p)) {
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
                    let written = conflux_core::fs::create_dir_all(&dir)
                        .and_then(|()| conflux_core::fs::write(&path, &image.bytes));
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
            if self.selected.as_ref() == Some(&id) {
                self.toggle_selected(id.clone(), cx);
            }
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
        if self.selected.as_ref() == Some(&id) {
            self.toggle_selected(id.clone(), cx);
        }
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
            let _ = conflux_core::fs::remove_file(&path);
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
        let body = message.body.clone();
        self.composer
            .update(cx, |s, cx| s.set_value(body, window, cx));
        self.toggle_selected(message.id.clone(), cx);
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
        if let Some(id) = &self.selected
            && let Some(ix) = self.shown.iter().position(|m| &m.id == id)
        {
            self.timeline.splice(ix..ix + 1, 1);
        }
        cx.notify();
    }

    fn delete(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.chat
            .update(cx, |chat, _| chat.delete_message(id.clone()));
        if self.editing.as_ref() == Some(&id) {
            self.cancel_editing(window, cx);
        }
        if self.selected.as_ref() == Some(&id) {
            self.toggle_selected(id, cx);
        }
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

    /// Shows or hides the actions of a message.
    fn toggle_selected(&mut self, id: String, cx: &mut Context<Self>) {
        let previous = self.selected.take();
        self.confirm_delete = false;
        if previous.as_ref() != Some(&id) {
            self.selected = Some(id);
        }
        for id in previous.iter().chain(self.selected.iter()) {
            if let Some(ix) = self.shown.iter().position(|m| &m.id == id) {
                self.timeline.splice(ix..ix + 1, 1);
            }
        }
        cx.notify();
    }

    fn react(&mut self, id: String, key: String, cx: &mut Context<Self>) {
        self.chat
            .update(cx, |chat, _| chat.toggle_reaction(id.clone(), key));
        if self.selected.as_ref() == Some(&id) {
            self.toggle_selected(id, cx);
        }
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
        self.toggle_selected(message.id.clone(), cx);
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
            let group = {
                let chat = self.chat.read(cx);
                chat.active()
                    .zip(chat.active_conversation.as_ref())
                    .and_then(|(account, id)| account.conversations.get(id))
                    .is_some_and(|c| c.kind == ConversationKind::Group && c.invite.is_none())
            };
            if group {
                self.chat.update(cx, |chat, _| chat.list_members());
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
            let hint = self.address_hint(cx);
            self.rename_input
                .update(cx, |s, cx| s.set_value(name, window, cx));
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

    fn render_rail(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let chat = self.chat.read(cx);
        let active = chat.active_account.clone();
        let mut rail = div()
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .gap_2()
            .py_3()
            .w(px(RAIL_WIDTH))
            .h_full()
            .bg(palette.muted)
            .border_r_1()
            .border_color(palette.border);
        for account in chat.signed_in() {
            let id = account.id.clone();
            let selected = active.as_ref() == Some(&account.id);
            let protocol = account.protocol;
            let unread = !selected && account.conversations.items().iter().any(|c| c.unread > 0);
            let label = format!("{} · {}", protocol.label(), account.user_id);
            // The badges are siblings of the button rather than its children:
            // GPUI paints an element's border after its children, so the
            // selection ring would otherwise draw over them.
            rail = rail.child(
                div()
                    .relative()
                    .child(with_tooltip(
                        Button::new(gpui::ElementId::Name(format!("acct-{}", account.id).into()))
                            .accessibility_label(format!(
                                "{} account {}",
                                protocol.label(),
                                account.user_id
                            ))
                            .p(px(3.))
                            .rounded_full()
                            .border_2()
                            .border_color(if selected {
                                palette.ring
                            } else {
                                gpui::transparent_black()
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.chat.read(cx).active_account.as_ref() == Some(&id) {
                                    return;
                                }
                                this.confirm_sign_out = false;
                                this.clear_conversation_ui();
                                this.chat
                                    .update(cx, |chat, cx| chat.select_account(id.clone(), cx));
                                this.shown.clear();
                                this.timeline.reset(0);
                            }))
                            .child(account_avatar(chat, account, 40., palette)),
                        label,
                    ))
                    .child(protocol_badge(protocol, 18., palette.muted, palette))
                    .when(unread, |d| {
                        d.child(
                            div()
                                .absolute()
                                .top_0()
                                .right_0()
                                .size(px(12.))
                                .rounded_full()
                                .border_2()
                                .border_color(palette.muted)
                                .bg(palette.primary),
                        )
                    }),
            );
        }
        let hover = palette.accent;
        rail.child(
            icon_button_in(
                "add-account",
                Icon::Plus,
                20.,
                palette.muted_foreground,
                "Add account",
                palette,
                cx.listener(|this, _, window, cx| this.start_adding_account(window, cx)),
            )
            .size(px(44.))
            .rounded_full()
            .border_1()
            .border_color(palette.border)
            .colors(gpui::transparent_black(), hover),
        )
    }

    /// The conversations the list shows: the account's or a space's,
    /// requests first, narrowed to what the search field holds.
    fn shown_conversations(&self, cx: &gpui::App) -> Vec<conflux_core::ConversationId> {
        let query = self.list_filter.read(cx).value().trim().to_lowercase();
        self.chat
            .read(cx)
            .listed()
            .filter(|c| {
                query.is_empty()
                    || c.name.to_lowercase().contains(&query)
                    || c.id.0.to_lowercase().contains(&query)
            })
            .map(|c| c.id.clone())
            .collect()
    }

    /// Opens `kind`'s menu where the user clicked, or closes it.
    fn toggle_menu(&mut self, kind: MenuKind, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.menu = match self.menu {
            Some((open, _)) if open == kind => None,
            _ => Some((kind, at)),
        };
        cx.notify();
    }

    fn render_sidebar(
        &self,
        palette: &Palette,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let shown = Rc::new(self.shown_conversations(cx));
        let filtering = !self.list_filter.read(cx).value().trim().is_empty();
        let chat = self.chat.read(cx);
        let Some(account) = chat.active() else {
            return div().into_any_element();
        };
        let status = match &account.connection {
            Connection::Connecting => "Connecting…".to_owned(),
            Connection::Online if account.status.is_empty() => "Online".to_owned(),
            Connection::Online => account.status.clone(),
            Connection::Offline(reason) => format!("Offline: {reason}"),
        };
        let offline = matches!(account.connection, Connection::Offline(_));
        let total = chat.listed().count();
        let filtered = chat.space.is_some();
        let space_filter = self.render_space_filter(account, chat.space.as_ref(), palette, cx);
        let space_rooms = chat
            .space_rooms
            .as_ref()
            .map(|listing| self.render_space_rooms(account, listing, palette, cx))
            .or_else(|| {
                chat.directory
                    .as_ref()
                    .map(|d| self.render_directory(account, d, palette, window, cx))
            });
        let list_filter = space_rooms
            .is_none()
            .then(|| self.render_list_filter(account, &chat.list_filter, palette, cx))
            .flatten();
        let narrowed = chat.list_filter != crate::state::ListFilter::All;
        let sizes = Rc::new(vec![
            size(px(SIDEBAR_WIDTH), px(CONVERSATION_ROW));
            shown.len()
        ]);
        {
            // Filtering, or switching account or space, lists other rows:
            // that is not a reorder.
            use std::hash::{Hash as _, Hasher as _};
            let mut context = std::collections::hash_map::DefaultHasher::new();
            account.id.hash(&mut context);
            chat.space.hash(&mut context);
            self.list_filter.read(cx).value().trim().hash(&mut context);
            let heights: Vec<Pixels> = sizes.iter().map(|s| s.height).collect();
            self.reorder.borrow_mut().update(
                &shown,
                &heights,
                context.finish(),
                cx.background_executor().now(),
            );
        }
        let protocol = account.protocol;
        let user_id = account.user_id.clone();
        // The name people see leads; the address, which identifies the
        // account, follows in the line under it.
        let display_name = account.display_name.clone();
        let detail = match &display_name {
            Some(_) => format!("{user_id} · {status}"),
            None => format!("{} · {status}", protocol.label()),
        };
        let entity = cx.entity();
        let security = SecurityPanel::banner(&self.security, account, palette, cx);
        let account_avatar = account_avatar(chat, account, 36., palette);
        let field_ring = palette.ring;
        let filter_focused = self
            .list_filter
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);

        let header_row =
            div()
                .flex()
                .items_center()
                .gap_2()
                .when(narrow, |d| {
                    d.child(
                        Button::new("account-switch")
                            .accessibility_label(format!("Accounts: {user_id}"))
                            .relative()
                            .rounded_full()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                                this.toggle_menu(MenuKind::Account, event.position(), cx)
                            }))
                            .child(account_avatar)
                            .child(protocol_badge(protocol, 16., palette.surface, palette)),
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            selectable("account-id", display_name.unwrap_or(user_id.clone()))
                                .truncate()
                                .t_name()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.foreground),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .min_w_0()
                                .t_meta()
                                .child(div().flex_none().size(px(8.)).rounded_full().bg(
                                    if offline {
                                        palette.destructive
                                    } else {
                                        palette.protocol(protocol)
                                    },
                                ))
                                .child(
                                    div()
                                        .truncate()
                                        .text_color(if offline {
                                            palette.destructive
                                        } else {
                                            palette.muted_foreground
                                        })
                                        .child(detail),
                                ),
                        ),
                )
                .when(!narrow, |d| {
                    d.child(icon_button(
                        "new-chat",
                        Icon::SquarePen,
                        "New conversation",
                        palette,
                        cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                            this.toggle_menu(MenuKind::NewChat, event.position(), cx)
                        }),
                    ))
                })
                .child(icon_button(
                    "account-menu",
                    Icon::EllipsisVertical,
                    "Account menu",
                    palette,
                    cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                        this.toggle_menu(MenuKind::Account, event.position(), cx)
                    }),
                ));

        let filter = ((total > 0 || narrowed) && space_rooms.is_none()).then(|| {
            InputBase::new("list-filter")
                .accessibility_label("Search chats")
                .focused(filter_focused)
                .flex()
                .items_center()
                .gap_2()
                .h(px(36.))
                .px_3()
                .rounded(px(10.))
                .border_1()
                .border_color(palette.muted)
                .bg(palette.muted)
                .text_color(palette.foreground)
                .t_small()
                .styles(move |s| s.focused(move |f| f.border_color(field_ring)))
                .child(icon(Icon::Search, 15., palette.muted_foreground))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.list_filter)),
                )
                .when(filtering, |d| {
                    d.child(
                        icon_button_in(
                            "list-filter-clear",
                            Icon::X,
                            14.,
                            palette.muted_foreground,
                            "Clear the search",
                            palette,
                            cx.listener(|this, _, window, cx| {
                                this.list_filter
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                            }),
                        )
                        .size(px(24.)),
                    )
                })
        });

        let body = if let Some(space_rooms) = space_rooms {
            space_rooms
        } else if shown.is_empty() && filtering {
            let query = self.list_filter.read(cx).value().trim().to_owned();
            div()
                .flex_1()
                .flex()
                .justify_center()
                .pt_10()
                .child(empty_state(
                    Icon::SearchX,
                    "No matches",
                    format!("No conversation here is called “{query}”."),
                    Vec::new(),
                    palette,
                ))
                .into_any_element()
        } else if total == 0 && narrowed {
            let (glyph, title, text) = match &chat.list_filter {
                crate::state::ListFilter::Unread => (
                    Icon::CheckCheck,
                    "All read".to_owned(),
                    "No conversation here has unread messages.".to_owned(),
                ),
                crate::state::ListFilter::Favourites => (
                    Icon::Star,
                    "No favourites yet".to_owned(),
                    "Add a conversation to your favourites from its menu or its info.".to_owned(),
                ),
                crate::state::ListFilter::LowPriority => (
                    Icon::ChevronsDown,
                    "Nothing in low priority".to_owned(),
                    "Conversations marked low priority show here.".to_owned(),
                ),
                crate::state::ListFilter::Tag(tag) => (
                    Icon::Tag,
                    format!("Nothing in {tag}"),
                    "Put conversations in this group from their info.".to_owned(),
                ),
                crate::state::ListFilter::All => {
                    (Icon::MessageCircle, String::new(), String::new())
                }
            };
            div()
                .flex_1()
                .flex()
                .justify_center()
                .pt_10()
                .child(empty_state(glyph, title, text, Vec::new(), palette))
                .into_any_element()
        } else if total == 0 && filtered {
            div()
                .flex_1()
                .flex()
                .justify_center()
                .pt_10()
                .child(empty_state(
                    Icon::LayoutGrid,
                    "None of this space's rooms yet",
                    "Browse the space's rooms with All rooms, and join the ones you want.",
                    Vec::new(),
                    palette,
                ))
                .into_any_element()
        } else if total == 0 {
            let loading = !matches!(account.connection, Connection::Online);
            let actions = if loading {
                Vec::new()
            } else {
                vec![
                    button(
                        "empty-start",
                        match protocol {
                            Protocol::Matrix => "Start a chat",
                            Protocol::Xmpp => "Add a contact",
                        },
                        ButtonKind::Primary,
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.toggle_add_box(AddBox::Contact, window, cx)
                        }),
                    )
                    .into_any_element(),
                    button(
                        "empty-join",
                        "Join a group chat",
                        ButtonKind::Secondary,
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.toggle_add_box(AddBox::Room, window, cx)
                        }),
                    )
                    .into_any_element(),
                ]
            };
            div()
                .flex_1()
                .flex()
                .justify_center()
                .pt_10()
                .child(if loading {
                    empty_state(
                        Icon::Loader,
                        "Loading conversations",
                        "They show here as the server sends them.",
                        actions,
                        palette,
                    )
                } else {
                    empty_state(
                        Icon::MessageCircle,
                        "No conversations yet",
                        "Start one with someone, or join a group chat by its address.",
                        actions,
                        palette,
                    )
                })
                .into_any_element()
        } else {
            let rows = shown.clone();
            v_virtual_list(
                entity,
                "conversations",
                sizes,
                move |this, range, window, cx| {
                    let palette = Palette::get(cx);
                    let now = cx.background_executor().now();
                    let still = cx.reduce_motion();
                    if !still && this.reorder.borrow().running(now) {
                        window.request_animation_frame();
                    }
                    range
                        .filter_map(|ix| rows.get(ix).cloned())
                        .map(|id| {
                            let motion = (!still)
                                .then(|| this.reorder.borrow().motion(&id, now))
                                .flatten();
                            this.render_conversation_row(&id, motion, &palette, cx)
                        })
                        .collect::<Vec<_>>()
                },
            )
            .flex_1()
            .into_any_element()
        };

        div()
            .relative()
            .flex()
            .flex_col()
            .h_full()
            .when(narrow, |d| d.w_full())
            .when(!narrow, |d| {
                d.w(px(SIDEBAR_WIDTH))
                    .flex_none()
                    .border_r_1()
                    .border_color(palette.border)
            })
            .bg(palette.surface)
            // Header: account, actions and the list's filters.
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_3()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(header_row)
                    .children(filter)
                    .children(space_filter.filter(|_| chat.directory.is_none()))
                    .children(list_filter)
                    .children(security)
                    .when(self.confirm_sign_out, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .p_3()
                                .rounded(px(10.))
                                .bg(palette.destructive.opacity(0.1))
                                .child(div().t_small().text_color(palette.foreground).child(
                                    format!(
                                        "Sign out of {user_id}? This device forgets the \
                                             account and its messages."
                                    ),
                                ))
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(
                                            button(
                                                "sign-out-cancel",
                                                "Cancel",
                                                ButtonKind::Secondary,
                                                palette,
                                                cx.listener(|this, _, _, cx| {
                                                    this.confirm_sign_out = false;
                                                    cx.notify();
                                                }),
                                            )
                                            .flex_1(),
                                        )
                                        .child(
                                            button(
                                                "sign-out-confirm",
                                                "Sign out",
                                                ButtonKind::Danger,
                                                palette,
                                                cx.listener(|this, _, _, cx| {
                                                    this.confirm_sign_out = false;
                                                    this.shown.clear();
                                                    this.timeline.reset(0);
                                                    this.chat
                                                        .update(cx, |chat, cx| chat.sign_out(cx));
                                                }),
                                            )
                                            .flex_1(),
                                        ),
                                ),
                        )
                    })
                    .when_some(self.add_box, |d, kind| {
                        let (label, action) = match (kind, protocol) {
                            (AddBox::Create, _) => {
                                return d
                                    .child(self.render_create_box(protocol, palette, window, cx));
                            }
                            (AddBox::Room, Protocol::Matrix) => ("Room ID or alias", "Join"),
                            (AddBox::Room, Protocol::Xmpp) => ("Room address", "Join"),
                            (AddBox::Contact, Protocol::Matrix) => ("User ID", "Chat"),
                            (AddBox::Contact, Protocol::Xmpp) => ("Contact's address", "Add"),
                        };
                        let matrix = protocol == Protocol::Matrix;
                        let extra = match kind {
                            AddBox::Room if matrix => Some(
                                div()
                                    .flex()
                                    .child(
                                        action_chip(
                                            "add-box-browse".into(),
                                            "Browse public rooms",
                                            Some(icon(Icon::BookOpen, 14., palette.foreground)),
                                            palette,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.open_directory(window, cx)
                                            }),
                                        ),
                                    )
                                    .into_any_element(),
                            ),
                            AddBox::Contact if matrix => self.render_user_matches(
                                &self.contact_input,
                                "contact-match",
                                palette,
                                cx,
                                |this, member, window, cx| {
                                    this.contact_input.update(cx, |input, cx| {
                                        input.set_value(member.id.clone(), window, cx)
                                    });
                                    this.submit_add_box(window, cx);
                                },
                            ),
                            _ => None,
                        };
                        let d = d.child(
                            div()
                                .flex()
                                .items_end()
                                .gap_2()
                                .child(div().flex_1().child(text_field(
                                    "add-box-field",
                                    label,
                                    self.add_box_input(kind),
                                    palette,
                                    window,
                                    cx,
                                )))
                                .child(button(
                                    "add-box-submit",
                                    action,
                                    ButtonKind::Primary,
                                    palette,
                                    cx.listener(|this, _, window, cx| {
                                        this.submit_add_box(window, cx)
                                    }),
                                ))
                                .child(icon_button_in(
                                    "add-box-close",
                                    Icon::X,
                                    16.,
                                    palette.muted_foreground,
                                    "Close",
                                    palette,
                                    cx.listener(|this, _, _, cx| {
                                        this.add_box = None;
                                        cx.notify();
                                    }),
                                )),
                        );
                        d.children(extra)
                    }),
            )
            // Conversation list, or the rooms of a space to join.
            .child(body)
            .when(narrow && !space_rooms_open(chat), |d| {
                d.child(
                    div()
                        .absolute()
                        .right(px(16.))
                        .bottom(px(16.))
                        .child(with_tooltip(
                            Button::new("new-chat-fab")
                                .accessibility_label("New conversation")
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(56.))
                                .rounded(px(18.))
                                .bg(palette.primary)
                                .shadow_lg()
                                .cursor_pointer()
                                .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                                    this.toggle_menu(MenuKind::NewChat, event.position(), cx)
                                }))
                                .child(icon(Icon::SquarePen, 22., palette.primary_foreground)),
                            "New conversation",
                        )),
                )
            })
            .into_any_element()
    }

    fn render_conversation_row(
        &self,
        id: &conflux_core::ConversationId,
        motion: Option<crate::motion::RowMotion>,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chat = self.chat.read(cx);
        let Some(account) = chat.active() else {
            return div().into_any_element();
        };
        let Some(conversation) = account.conversations.get(id) else {
            return div().into_any_element();
        };
        let selected = chat.active_conversation.as_ref() == Some(&conversation.id);
        let id = conversation.id.clone();
        let hover = palette.accent;
        let request = conversation.contact_request || conversation.invite.is_some();
        let muted = conversation.notify == NotifyLevel::Off;
        // Marked unread reads as unread, with a dot where the count goes.
        let unread = conversation.looks_unread();
        let counted = conversation.unread > 0;
        let favourite = conversation.favourite;
        let preview = if let Some(invite) = &conversation.invite {
            match (conversation.kind, &invite.inviter) {
                (ConversationKind::Direct, _) => "Wants to chat with you".to_owned(),
                (ConversationKind::Group, Some(inviter)) => format!("{inviter} invited you"),
                (ConversationKind::Group, None) => "You are invited".to_owned(),
            }
        } else if conversation.contact_request {
            "Wants to add you as a contact".to_owned()
        } else {
            // One line, as the row has room for no more.
            conversation
                .last_message
                .as_ref()
                .map(|m| m.replace('\n', " "))
                .unwrap_or_else(|| {
                    match (&conversation.peer, conversation.kind) {
                        // A Matrix room's own ID would mean nothing here.
                        (Some(peer), _) => peer.user_id.clone(),
                        (None, ConversationKind::Direct) if !conversation.id.0.starts_with('!') => {
                            conversation.id.0.clone()
                        }
                        _ => "No messages yet".into(),
                    }
                })
        };
        let when = conversation.last_activity_ms.map(format_when);
        // Words written here and not sent wait in the composer; the list says
        // so, except for the open conversation, whose composer shows them.
        let draft = (!selected && !request)
            .then(|| {
                chat.draft(&(account.id.clone(), conversation.id.clone(), None))
                    .map(|d| d.trim().replace('\n', " "))
            })
            .flatten()
            .filter(|d| !d.is_empty());
        let mentioned = unread && conversation.mentions > 0;
        // Requests open a review banner with the complete identity and consequences.
        Button::new(gpui::ElementId::Name(
            format!("conv-{}", conversation.id).into(),
        ))
        .accessibility_label(if request {
            format!("Review request from {}. {preview}", conversation.name)
        } else if mentioned {
            format!("{}, mentioned you", conversation.name)
        } else if unread && !counted {
            format!("{}, marked unread", conversation.name)
        } else {
            conversation.name.clone()
        })
        .selected(selected)
        .flex()
        .flex_col()
        .justify_center()
        .gap_2()
        .h(px(CONVERSATION_ROW))
        .px_3()
        .w_full()
        .cursor_pointer()
        .border_l(px(3.))
        .border_color(if selected {
            palette.brand
        } else {
            gpui::transparent_black()
        })
        .hover_fade(
            if selected {
                palette.brand_wash
            } else {
                gpui::transparent_black()
            },
            if selected {
                palette.brand.opacity(0.16)
            } else {
                hover
            },
        )
        .when_some(motion, |d, motion| {
            d.relative().top(motion.offset).opacity(motion.opacity)
        })
        .on_click(cx.listener(move |this, _, _, cx| this.open_conversation(id.clone(), cx)))
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .w_full()
                .child(with_status_dot(
                    avatar_or_image(
                        account.avatar_image(conversation.avatar.as_deref()),
                        &conversation.id.0,
                        &conversation.name,
                        40.,
                        palette,
                    ),
                    40.,
                    conversation.presence.map(|p| palette.presence(p)),
                    palette.surface,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .t_name()
                                        .font_weight(if unread || selected {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(palette.foreground)
                                        .child(conversation.name.clone()),
                                )
                                .when(request, |d| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .px_2()
                                            .py(px(1.))
                                            .rounded_full()
                                            .bg(palette.brand_wash)
                                            .t_meta()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(palette.brand)
                                            .child(if conversation.invite.is_some() {
                                                "Invite"
                                            } else {
                                                "Request"
                                            }),
                                    )
                                })
                                .when_some(when.filter(|_| !request), |d, when| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .t_meta()
                                            .text_color(if unread && !muted {
                                                palette.brand
                                            } else {
                                                palette.muted_foreground
                                            })
                                            .when(unread && !muted, |d| {
                                                d.font_weight(FontWeight::SEMIBOLD)
                                            })
                                            .child(when),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(match draft {
                                    Some(draft) => div()
                                        .flex()
                                        .gap_1()
                                        .flex_1()
                                        .min_w_0()
                                        .t_small()
                                        .child(
                                            div()
                                                .flex_none()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(palette.destructive)
                                                .child("Draft:"),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_color(palette.muted_foreground)
                                                .child(draft),
                                        ),
                                    None => div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .t_small()
                                        .text_color(if unread {
                                            palette.foreground
                                        } else {
                                            palette.muted_foreground
                                        })
                                        .child(preview),
                                })
                                .when(favourite, |d| {
                                    d.child(icon(Icon::Star, 14., palette.muted_foreground))
                                })
                                .when(muted, |d| {
                                    d.child(icon(Icon::BellOff, 14., palette.muted_foreground))
                                })
                                // A mention stands out even in a busy room.
                                .when(mentioned, |d| {
                                    d.child(
                                        div()
                                            .flex()
                                            .flex_none()
                                            .items_center()
                                            .justify_center()
                                            .size(px(20.))
                                            .rounded_full()
                                            .bg(palette.primary)
                                            .child(icon(
                                                Icon::AtSign,
                                                12.,
                                                palette.primary_foreground,
                                            )),
                                    )
                                })
                                .when(unread && !counted, |d| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .size(px(10.))
                                            .mx(px(5.))
                                            .rounded_full()
                                            .bg(if muted {
                                                palette.muted_foreground.opacity(0.35)
                                            } else {
                                                palette.primary
                                            }),
                                    )
                                })
                                .when(counted, |d| {
                                    d.child(badge(
                                        conversation.unread.min(999).to_string(),
                                        if muted {
                                            palette.muted_foreground.opacity(0.35)
                                        } else {
                                            palette.primary
                                        },
                                        if muted {
                                            palette.foreground
                                        } else {
                                            palette.primary_foreground
                                        },
                                    ))
                                }),
                        ),
                ),
        )
        .into_any_element()
    }

    /// Under a one-to-one chat's header: the contact's request to add the
    /// user, or an offer to add them (XMPP).
    /// `own_verified` says whether this device may verify other people.
    fn render_contact_banner(
        &self,
        conversation: &Conversation,
        own_verified: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (tone, mark, text, actions) = if self.confirm_leave {
            let elsewhere =
                if self.chat.read(cx).active().map(|a| a.protocol) == Some(Protocol::Xmpp) {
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
                "You verified {name} ({}). Conflux will warn you if their identity changes.",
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
            .py_3()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.muted.opacity(0.5))
            .child(div().text_sm().text_color(palette.foreground).child(status))
            .when(
                !own_verified && peer.trust != IdentityTrust::Verified,
                |d| {
                    d.child(
                        div()
                            .text_xs()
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
            .gap_3()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .t_small()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.foreground)
                            .child("Notifications"),
                    )
                    .child(
                        icon_button_in(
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
                        )
                        .size(px(28.)),
                    ),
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
                    .colors(palette.primary, palette.primary.opacity(0.88))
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
                    .text_xs()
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
                (protocol == Protocol::Matrix)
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
            .h(px(32.))
        });
        let show_devices = self.show_devices;
        let hover = palette.accent;
        let own_fingerprint = div()
            .flex()
            .flex_col()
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
                    .gap_2()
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
                            .min_h(px(40.))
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
                    .children(turn_on)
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
                    .child(div().t_meta().text_color(muted).child(format!(
                        "Compare these fingerprints with the ones {name}'s devices show, then \
                     verify them. Once a device is verified, new ones aren't encrypted for \
                     until you verify them too."
                    )))
                    .children(turn_off.map(|b| div().flex().child(b)))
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
            .gap_2()
            .p_3()
            .rounded_lg()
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
            ))
            .into_any_element()
    }

    fn render_chat(
        &self,
        palette: &Palette,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let send_hover = palette.primary.opacity(0.85);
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
        let invited = conversation.invite.clone();
        if self.show_details && invited.is_none() {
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
                            .with_easing(gpui::ease_out_quint()),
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
                        .with_easing(gpui::ease_out_quint()),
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
                        .with_easing(gpui::ease_out_quint()),
                    |d, t| d.opacity(0.4 + 0.6 * t).left(px(48. * (1. - t))),
                )
                .into_any_element();
        }
        switch_fade(
            &conversation.id,
            div().flex().flex_1().min_w_0().h_full().child(pane),
        )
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
            return self.render_threads(conversation, list, palette, cx);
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
        let room_banners = if in_thread || conversation.invite.is_some() {
            Vec::new()
        } else {
            self.render_room_banners(details.as_ref().and_then(|d| d.room.as_ref()), palette, cx)
        };
        // Until the user answers an invitation there is nothing to show or
        // send.
        let invited = conversation.invite.clone();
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
                        .hover_fade(gpui::transparent_black(), palette.muted)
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
        let reply_bar = self.replying_to.as_ref().map(|(_, preview)| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .pl_3()
                .border_l_2()
                .border_color(palette.primary)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.foreground)
                                .child(format!("Replying to {}", preview.sender_name)),
                        )
                        .child(
                            selectable("reply-preview", preview.body.clone())
                                .truncate()
                                .text_color(palette.muted_foreground),
                        ),
                )
                .child(icon_button_in(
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
                ))
        });

        let edit_bar = self.editing.as_ref().map(|_| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .pl_3()
                .border_l_2()
                .border_color(palette.primary)
                .child(icon(Icon::Pencil, 14., palette.primary))
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.foreground)
                        .child("Editing message"),
                )
                .child(icon_button_in(
                    "cancel-edit",
                    Icon::X,
                    16.,
                    palette.muted_foreground,
                    "Cancel editing",
                    palette,
                    cx.listener(|this, _, window, cx| this.cancel_editing(window, cx)),
                ))
        });

        let title_hover = palette.accent;
        let changed = conversation
            .peer
            .as_ref()
            .is_some_and(|p| p.trust == IdentityTrust::Changed);
        let header = div()
            .flex()
            .items_center()
            .gap_1()
            .h(px(60.))
            .px_2()
            .flex_none()
            .border_b_1()
            .border_color(palette.border)
            .when(narrow || in_thread, |d| {
                d.child(icon_button(
                    "back",
                    Icon::ArrowLeft,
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
                        if invited.is_none() && !in_thread {
                            title_hover
                        } else {
                            gpui::transparent_black()
                        },
                    )
                    .accessibility_label(format!("{}: details", conversation.name))
                    .flex()
                    .items_center()
                    .gap_3()
                    .flex_1()
                    .min_w_0()
                    .h(px(48.))
                    .px_2()
                    .rounded(px(10.))
                    .when(invited.is_none() && !in_thread, |d| {
                        d.cursor_pointer().on_click(
                            cx.listener(|this, _, window, cx| this.toggle_details(window, cx)),
                        )
                    })
                    .child(with_status_dot(
                        avatar_or_image(
                            header_image,
                            &conversation.id.0,
                            &conversation.name,
                            36.,
                            palette,
                        ),
                        36.,
                        conversation
                            .presence
                            .filter(|_| conversation.kind == ConversationKind::Direct)
                            .map(|p| palette.presence(p)),
                        palette.background,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .t_name()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.foreground)
                                    .child(if in_thread {
                                        "Thread".to_owned()
                                    } else {
                                        conversation.name.clone()
                                    }),
                            )
                            .when(in_thread || !subtitle.is_empty(), |d| {
                                d.child(
                                    div()
                                        .truncate()
                                        .t_meta()
                                        .text_color(palette.muted_foreground)
                                        .child(if in_thread {
                                            conversation.name.clone()
                                        } else {
                                            subtitle.clone()
                                        }),
                                )
                            }),
                    ),
            )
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
            .when(!in_thread && invited.is_none(), |d| {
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
            .when(
                !narrow && protocol.features().threads && !in_thread && invited.is_none(),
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
            .when(invited.is_none() && !in_thread, |d| {
                d.child(icon_button_in(
                    "room-menu",
                    Icon::EllipsisVertical,
                    18.,
                    palette.muted_foreground,
                    "More",
                    palette,
                    cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                        this.toggle_menu(MenuKind::Room, event.position(), cx)
                    }),
                ))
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
                .px_3()
                // Space between the newest message and the composer.
                .pb_4(),
            )
            .when(loading && invited.is_none(), |d| {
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
                                .bg(palette.surface)
                                .border_1()
                                .border_color(palette.border)
                                .shadow_md()
                                .t_meta()
                                .text_color(palette.muted_foreground)
                                .child(icon(Icon::Loader, 12., palette.muted_foreground))
                                .child("Loading history…"),
                        ),
                )
            })
            .when(empty && !loading && invited.is_none(), |d| {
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
                                .size(px(40.))
                                .rounded_full()
                                .colors(palette.surface, palette.accent)
                                .border_1()
                                .border_color(palette.border)
                                .shadow_md(),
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
                let scrim = if palette.dark { 0.4 } else { 0.12 };
                d.child(
                    div()
                        .id("emoji-scrim")
                        .absolute()
                        .inset_0()
                        .bg(gpui::black().opacity(scrim * shown))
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

        let typing_row = typing.map(|typing| {
            centered(
                div()
                    .w_full()
                    .max_w(px(TIMELINE_MAX_WIDTH))
                    .child(self.render_typing(typing, palette, cx)),
            )
        });

        let composer = invited.is_none().then(|| {
            let editable_last = self.last_editable(cx);
            let column = div()
                .flex()
                .flex_col()
                .gap_2()
                .w_full()
                .max_w(px(TIMELINE_MAX_WIDTH))
                .children(mention_list)
                .children(reply_bar)
                .children(edit_bar)
                .child(if self.media.recording() {
                    self.render_recording(palette, cx)
                } else {
                    div()
                        .flex()
                        .items_end()
                        .gap_2()
                        .child(
                            icon_button_in(
                                "attach",
                                Icon::Paperclip,
                                18.,
                                palette.muted_foreground,
                                "Send a file",
                                palette,
                                cx.listener(|this, _, _, cx| this.attach(cx)),
                            )
                            .size(px(40.))
                            .rounded_full(),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .min_w_0()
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
                        .child(
                            icon_button_in(
                                "composer-emoji",
                                Icon::FaceSlightlySmiling,
                                18.,
                                palette.muted_foreground,
                                "Emoji",
                                palette,
                                cx.listener(|this, _, window, cx| {
                                    this.toggle_emoji(emoji::EmojiTarget::Composer, window, cx)
                                }),
                            )
                            .size(px(40.))
                            .rounded_full(),
                        )
                        .child(if voice {
                            icon_button_in(
                                "record",
                                Icon::Mic,
                                18.,
                                palette.primary_foreground,
                                "Record a voice message",
                                palette,
                                cx.listener(|this, _, _, cx| this.start_recording(cx)),
                            )
                            .size(px(40.))
                            .rounded_full()
                            .colors(palette.primary, send_hover)
                        } else if written {
                            icon_button_in(
                                "send",
                                Icon::Send,
                                18.,
                                palette.primary_foreground,
                                "Send",
                                palette,
                                cx.listener(|this, _, window, cx| this.send(window, cx)),
                            )
                            .size(px(40.))
                            .rounded_full()
                            .colors(palette.primary, send_hover)
                        } else {
                            // Nothing to send yet: the button rests.
                            icon_button_in(
                                "send",
                                Icon::Send,
                                18.,
                                palette.muted_foreground,
                                "Write a message to send",
                                palette,
                                |_, _, _| {},
                            )
                            .size(px(40.))
                            .rounded_full()
                            .bg(palette.muted)
                            .cursor_default()
                            .disabled(true)
                        })
                        .into_any_element()
                });
            div()
                .flex()
                .justify_center()
                .p_3()
                .pb(px(12. + keyboard))
                .flex_none()
                .border_t_1()
                .border_color(palette.border)
                .child(column)
        });

        let accepts_files = invited.is_none();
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
            .when(self.show_notify && invited.is_none(), |d| {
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
                .size(px(6.))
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
            .pb_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .px_3()
                    .h(px(26.))
                    .rounded_full()
                    .bg(palette.bubble())
                    .children(dots),
            )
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
                    .p_3()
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
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(entry.sender.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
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
                    .child(div().truncate().w_full().child(entry.body.clone()))
                    .when_some(entry.summary.latest.as_ref(), |d, (sender, body)| {
                        d.child(
                            div()
                                .truncate()
                                .w_full()
                                .text_sm()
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
                    .gap_2()
                    .h(px(56.))
                    .px_3()
                    .flex_none()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(icon_button(
                        "back",
                        Icon::ArrowLeft,
                        "Back to the conversation",
                        palette,
                        cx.listener(|this, _, window, cx| this.back(window, cx)),
                    ))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Threads"))
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .text_color(palette.muted_foreground)
                            .child(conversation.name.clone()),
                    ),
            )
            .child(
                div()
                    .id("thread-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(entries)
                    .when(list.loading, |d| {
                        d.child(div().p_4().child("Loading threads…"))
                    })
                    .when(
                        list.entries.is_empty()
                            && !list.loading
                            && !list.more
                            && list.error.is_none(),
                        |d| {
                            d.child(
                                div().p_4().text_color(palette.muted_foreground).child(
                                    "No threads yet. Choose Thread on a message to start one.",
                                ),
                            )
                        },
                    )
                    .when_some(list.error.as_ref(), |d, _| {
                        d.child(
                            div()
                                .p_4()
                                .text_color(palette.destructive)
                                .child("Couldn’t load threads."),
                        )
                    })
                    .when(list.more && !list.loading, |d| {
                        d.child(div().p_3().child(button(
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
        let previous = ix.checked_sub(1).and_then(|i| self.shown.get(i));
        let continued = previous.is_some_and(|p| {
            p.sender_id == message.sender_id
                && message.timestamp_ms - p.timestamp_ms < GROUP_WINDOW_MS
        });
        let new_day = previous.is_none_or(|p| day(p.timestamp_ms) != day(message.timestamp_ms));
        let own = message.own;
        // A sticker shows on its own, without a bubble.
        let sticker = message.attachment.as_ref().is_some_and(|a| a.sticker);
        let (bubble_bg, bubble_fg) = if sticker {
            (gpui::transparent_black(), palette.foreground)
        } else if own {
            (palette.primary, palette.primary_foreground)
        } else {
            (palette.bubble(), palette.foreground)
        };
        // In group chats, others' messages show who sent them by picture.
        let (group, encrypted_room, own_verified, account_id, sender_image) = {
            let chat = self.chat.read(cx);
            let account = chat.active();
            let conversation = account
                .zip(chat.active_conversation.as_ref())
                .and_then(|(a, id)| a.conversations.get(id));
            let group = conversation.is_some_and(|c| c.kind == ConversationKind::Group);
            let encrypted = conversation.is_some_and(|c| c.encrypted);
            let verified = account
                .and_then(|a| a.encryption)
                .is_none_or(|e| e.device == DeviceTrust::Verified);
            let image = account.and_then(|a| a.avatar_image(message.sender_avatar.as_deref()));
            (
                group,
                encrypted,
                verified,
                account.map(|a| a.id.clone()),
                image,
            )
        };
        let undecryptable = message.kind == MessageKind::Undecryptable;
        let first = !continued || new_day;
        let indent = group && !own;
        let italic = matches!(
            message.kind,
            MessageKind::Undecryptable | MessageKind::Redacted | MessageKind::Unsupported
        );
        let body = match message.kind {
            MessageKind::Emote => format!("* {} {}", message.sender_name, message.body),
            _ => message.body.clone(),
        };
        let rich = self.message_rich(message, cx);
        let mut meta = format_time(message.timestamp_ms);
        if message.edited {
            meta.push_str(" · edited");
        }
        let receipt = match message.state {
            MessageState::Sending => {
                meta.push_str(" · sending");
                None
            }
            MessageState::Failed => {
                meta.push_str(" · failed");
                None
            }
            MessageState::Sent => own.then(|| icon(Icon::Check, 12., bubble_fg)),
            MessageState::Delivered => Some(icon(Icon::CheckCheck, 12., bubble_fg)),
            MessageState::Read => Some(icon(Icon::CheckCheck, 12., palette.read_receipt())),
        };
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
        let selected = actionable && self.selected.as_ref() == Some(&message.id);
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
        let actions = selected.then(|| self.render_actions(message, features, &palette, cx));
        let poll = message
            .poll
            .as_ref()
            .map(|poll| self.render_poll(message, poll, bubble_fg, &palette, cx));
        let link = self.render_link_preview(message, bubble_fg, &palette, cx);
        let reply = message.reply_to.clone().map(|reply| {
            div()
                .flex()
                .flex_col()
                .mb_1()
                .pl_2()
                .border_l_2()
                .border_color(bubble_fg.opacity(0.5))
                .t_meta()
                .opacity(0.85)
                .when(!reply.sender_name.is_empty(), |d| {
                    d.child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(reply.sender_name),
                    )
                })
                .child(selectable("quote", reply.body).line_clamp(2))
        });
        let message_id = message.id.clone();
        let attachment = message
            .attachment
            .as_ref()
            .map(|a| self.render_attachment(message, a, bubble_fg, &palette, cx));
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
                .child(icon(Icon::LockKeyhole, 14., bubble_fg))
                .child(div().min_w_0().t_small().child("Couldn’t decrypt this message."));

            let status = if own_verified {
                let label = if expanded { "Hide decryption help" } else { "Show decryption help" };
                let toggle = Button::new(gpui::ElementId::Name(format!("decrypt-help-{id}").into()))
                    .accessibility_label(format!("Couldn’t decrypt this message. {label}"))
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_h(target_size(36.))
                    .cursor_pointer()
                    .rounded(px(6.))
                    .child(status)
                    .child(icon(if expanded { Icon::ChevronUp } else { Icon::ChevronDown }, 16., bubble_fg))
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
                .gap_2()
                .max_w(px(320.))
                .child(status)
                .when(expanded && own_verified, |d| {
                    d.child(div().t_small().child(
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
            && !matches!(
                message.kind,
                MessageKind::Redacted | MessageKind::Undecryptable
            );
        // Short text puts its time beside the words, as other chat apps do;
        // anything taller puts it below.
        let inline_meta = show_body
            && message.attachment.is_none()
            && link.is_none()
            && reply.is_none()
            && matches!(rich.blocks.as_slice(), [b] if b.kind == conflux_core::markup::BlockKind::Paragraph);
        let on_link: crate::rich::LinkHandler = {
            let app = cx.entity().downgrade();
            Rc::new(move |url: &str, _: &mut Window, cx: &mut gpui::App| {
                let url = url.to_owned();
                app.update(cx, |this, cx| this.hooks.open_url(&url, cx))
                    .ok();
            })
        };
        let avatar_slot = indent.then(|| {
            if first {
                avatar_or_image(
                    sender_image,
                    &message.sender_id,
                    &message.sender_name,
                    28.,
                    &palette,
                )
            } else {
                div().w(px(28.)).flex_none().into_any_element()
            }
        });

        let row = div()
            .flex()
            .flex_col()
            .w_full()
            .pt(px(if continued && !new_day {
                2.
            } else if self.compact {
                5.
            } else {
                10.
            }))
            .when(new_day, |d| {
                d.child(
                    div()
                        .flex()
                        .justify_center()
                        .py_2()
                        .t_meta()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.muted_foreground)
                        .child(format_day(message.timestamp_ms)),
                )
            })
            .when(self.unread_marker.as_ref() == Some(&message.id), |d| {
                let line = || div().flex_1().h(px(1.)).bg(palette.brand.opacity(0.5));
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_2()
                        .child(line())
                        .child(
                            div()
                                .t_meta()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.brand)
                                .child("New messages"),
                        )
                        .child(line()),
                )
            })
            .when(first && !own, |d| {
                d.child(
                    selectable(
                        gpui::ElementId::Name(format!("sender-{}", message.id).into()),
                        message.sender_name.clone(),
                    )
                    .px_1()
                    .pb(px(2.))
                    .when(indent, |d| d.pl(px(40.)))
                    .t_meta()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.sender(&message.sender_id)),
                )
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .w_full()
                    .when(own, |d| d.justify_end())
                    .children(avatar_slot)
                    .child(
                        div()
                            .id(gpui::ElementId::Name(format!("msg-{}", message.id).into()))
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .max_w(relative(0.8))
                            .when(!sticker, |d| d.px(px(if self.compact { 9. } else { 12. })))
                            .py(px(if self.compact {
                                4.
                            } else if message.attachment.is_some() {
                                6.
                            } else {
                                8.
                            }))
                            .rounded(px(14.))
                            .bg(bubble_bg)
                            .text_color(bubble_fg)
                            .when(message.state == MessageState::Failed, |d| {
                                d.border_1().border_color(palette.destructive)
                            })
                            .when(selected, |d| d.border_2().border_color(palette.ring))
                            .when(actionable, |d| {
                                d.cursor_pointer().on_click(on_text_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.toggle_selected(message_id.clone(), cx)
                                    },
                                )))
                            })
                            .children(reply)
                            .children(attachment)
                            .children(poll)
                            .children(unreadable)
                            .map(|d| {
                                let meta_row = div()
                                    .flex()
                                    .flex_none()
                                    .justify_end()
                                    .items_center()
                                    .gap_1()
                                    .ml_auto()
                                    .t_meta()
                                    .opacity(if own && !sticker { 0.94 } else { 0.72 })
                                    .when(in_clear, |d| {
                                        d.child(
                                            div()
                                                .id(gpui::ElementId::Name(
                                                    format!("clear-{}", message.id).into(),
                                                ))
                                                .child(icon(Icon::LockOpen, 11., bubble_fg))
                                                .map(|d| with_tooltip(d, "Not encrypted")),
                                        )
                                    })
                                    .child(meta)
                                    .children(receipt);
                                // Without `min_w_0` a flex item is at least as wide
                                // as its longest line, so the text never wraps and
                                // runs out of the bubble.
                                let colors = crate::rich::RichColors {
                                    text: bubble_fg,
                                    link: if own { bubble_fg } else { palette.brand },
                                    code: bubble_fg.opacity(if own { 0.16 } else { 0.09 }),
                                };
                                // Focus lets Copy reach the selection even when the
                                // composer has its own (see `selectable`).
                                let text = div()
                                    .id("body")
                                    .when(cfg!(not(target_os = "android")), |d| d.focusable())
                                    .min_w_0()
                                    .t_body()
                                    .child(crate::rich::render(
                                        &rich,
                                        colors,
                                        gpui_base::Theme::global(cx).tokens.typography.mono.clone(),
                                        italic,
                                        on_link.clone(),
                                    ))
                                    .when(italic, |d| d.opacity(0.8))
                                    .when(message.kind == MessageKind::Notice, |d| d.opacity(0.85));
                                if inline_meta {
                                    d.child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .items_end()
                                            .gap_x_3()
                                            .child(text)
                                            .child(meta_row.pt(px(4.))),
                                    )
                                } else {
                                    d.when(show_body, |d| d.child(text))
                                        .children(link)
                                        .child(meta_row)
                                }
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .when(indent, |d| d.pl(px(36.)))
                    .children(reactions)
                    .children(thread)
                    .children(actions),
            );
        let row = row.max_w(px(TIMELINE_MAX_WIDTH)).mx_auto();
        let arriving = self.arrived.get(&message.id).is_some_and(|at| {
            cx.background_executor()
                .now()
                .saturating_duration_since(*at)
                < crate::motion::ARRIVE
        });
        let row = if arriving {
            // Rises into place; `top` moves it without changing the list's
            // measured height.
            use gpui::AnimationExt as _;
            row.relative()
                .with_animation(
                    gpui::ElementId::Name(format!("arrive-{}", message.id).into()),
                    gpui::Animation::new(crate::motion::ARRIVE).with_easing(gpui::ease_out_quint()),
                    |d, t| d.opacity(t).top(px(10. * (1. - t))),
                )
                .into_any_element()
        } else {
            row.into_any_element()
        };
        // Auto margins don't centre the list item itself, so it sits in a
        // block that does. A flex wrapper would measure the row at its
        // min-content width, and text keeps that measure's wrapping.
        div().w_full().child(row).into_any_element()
    }

    /// A message's text with its formatting: as the protocol sent it, or
    /// as XMPP marks it up in the text (XEP-0393). Messages that only say
    /// why there is no text are shown as they are.
    fn message_rich(&self, message: &Message, cx: &gpui::App) -> conflux_core::markup::Rich {
        use conflux_core::markup::{Block, BlockKind, Rich};
        let xmpp = self
            .chat
            .read(cx)
            .active()
            .is_some_and(|a| a.protocol == Protocol::Xmpp);
        let mut rich = match message.kind {
            MessageKind::Text | MessageKind::Notice | MessageKind::Emote => {
                match &message.formatted {
                    Some(formatted) => formatted.clone(),
                    None if xmpp => Rich::styled(&message.body),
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
        let hover = palette.accent;
        div()
            .flex()
            .w_full()
            .pt_1()
            .when(message.own, |d| d.justify_end())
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
                .px_3()
                .py_1()
                .rounded_lg()
                .border_1()
                .border_color(palette.border)
                .cursor_pointer()
                .hover_fade(gpui::transparent_black(), hover)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_thread(root.clone(), window, cx);
                }))
                .child(icon(Icon::MessagesSquare, 14., palette.primary))
                .child(
                    div()
                        .flex_none()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.primary)
                        .child(replies),
                )
                .when_some(summary.latest.clone(), |d, (sender, line)| {
                    d.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(palette.muted_foreground)
                            .child(format!("{sender}: {line}")),
                    )
                }),
            )
            .into_any_element()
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
        if attachment.kind == AttachmentKind::Image {
            let preview = self.chat.read(cx).preview(&message.id).cloned();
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
                .mb_1()
                .w(px(w))
                .h(px(h))
                .rounded(px(10.))
                .overflow_hidden()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .bg(palette.muted);
            return match preview {
                Some(Preview::Ready { image, .. }) => frame
                    .id(gpui::ElementId::Name(format!("open-{}", message.id).into()))
                    .cursor_pointer()
                    .on_click({
                        let message = message.clone();
                        cx.listener(move |this, _, _, cx| {
                            this.open_media(&message, cx);
                            cx.stop_propagation();
                        })
                    })
                    .child(
                        img(image)
                            .w(px(w))
                            .h(px(h))
                            .rounded(px(10.))
                            .object_fit(ObjectFit::Cover),
                    )
                    .into_any_element(),
                Some(Preview::Failed(reason)) => {
                    let id = message.id.clone();
                    let hover = palette.accent;
                    frame
                        .p_2()
                        .child(icon(Icon::Image, 22., palette.muted_foreground))
                        .child(
                            div()
                                .text_xs()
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
                            .colors(palette.background, hover)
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
                    .child(div().text_xs().text_color(palette.muted_foreground).child(
                        if message.state == MessageState::Sending {
                            "Uploading…"
                        } else {
                            "Loading image…"
                        },
                    ))
                    .into_any_element(),
            };
        }
        let detail = match (attachment.size, message.state) {
            (_, MessageState::Sending) => "Uploading…".to_owned(),
            (Some(size), _) => format_size(size),
            (None, _) => attachment.kind.label().to_owned(),
        };
        // Videos open in another app; other files only save.
        let openable =
            message.state != MessageState::Sending && media::openable_mime(attachment).is_some();
        let tap = message.clone();
        div()
            .id(gpui::ElementId::Name(format!("open-{}", message.id).into()))
            .mb_1()
            .flex()
            .items_center()
            .gap_2()
            .min_w(px(180.))
            .when(openable, |d| {
                d.cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_media(&tap, cx);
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
                    .bg(fg.opacity(0.15))
                    .child(icon(
                        match attachment.kind {
                            AttachmentKind::Image => Icon::Image,
                            AttachmentKind::Video => Icon::Video,
                            AttachmentKind::Audio => Icon::Music,
                            AttachmentKind::File => Icon::File,
                        },
                        18.,
                        fg,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(attachment.name.clone()),
                    )
                    .child(div().text_xs().opacity(0.75).child(detail)),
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
        let mut row = div()
            .flex()
            .flex_wrap()
            .gap_1()
            .pt_1()
            .w_full()
            .when(message.own, |d| d.justify_end());
        for reaction in &message.reactions {
            let id = message.id.clone();
            let key = reaction.key.clone();
            let hover = palette.accent;
            row = row.child(
                Button::new(gpui::ElementId::Name(
                    format!("reaction-{}-{}", message.id, reaction.key).into(),
                ))
                .accessibility_label(format!("{} {}", reaction.key, reaction.count))
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .h(target_size(26.))
                .rounded_full()
                .border_1()
                .border_color(if reaction.own {
                    palette.primary
                } else {
                    palette.border
                })
                .hover_fade(
                    if reaction.own {
                        palette.accent
                    } else {
                        palette.background
                    },
                    if can_react {
                        hover
                    } else if reaction.own {
                        palette.accent
                    } else {
                        palette.background
                    },
                )
                .text_xs()
                .text_color(palette.foreground)
                .when(can_react, |d| {
                    d.cursor_pointer().on_click(
                        cx.listener(move |this, _, _, cx| this.react(id.clone(), key.clone(), cx)),
                    )
                })
                .child(reaction.key.clone())
                .child(reaction.count.to_string()),
            );
        }
        Some(row.into_any_element())
    }

    /// Quick reactions, Reply, and Edit and Delete on own messages, for the
    /// selected message.
    fn render_actions(
        &self,
        message: &Message,
        features: Features,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hover = palette.accent;
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .pt_1()
            .w_full()
            .when(message.own, |d| d.justify_end());
        if self.confirm_delete {
            let id = message.id.clone();
            let destructive_hover = palette.destructive.opacity(0.85);
            return row
                .child(
                    div()
                        .px_1()
                        .text_sm()
                        .text_color(palette.foreground)
                        .child("Delete for everyone?"),
                )
                .child(
                    action_chip(
                        format!("confirm-delete-{}", message.id),
                        "Delete",
                        Some(icon(Icon::Trash2, 14., palette.destructive_foreground)),
                        palette,
                    )
                    .colors(palette.destructive, destructive_hover)
                    .text_color(palette.destructive_foreground)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.delete(id.clone(), window, cx)),
                    ),
                )
                .child(
                    action_chip(
                        format!("cancel-delete-{}", message.id),
                        "Cancel",
                        None,
                        palette,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_delete(cx))),
                )
                .into_any_element();
        }
        if features.reactions {
            for key in QUICK_REACTIONS {
                let id = message.id.clone();
                row =
                    row.child(
                        Button::new(gpui::ElementId::Name(
                            format!("react-{}-{key}", message.id).into(),
                        ))
                        .accessibility_label(format!("React {key}"))
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(target_size(34.))
                        .rounded_full()
                        .cursor_pointer()
                        .hover_fade(palette.muted, hover)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.react(id.clone(), key.to_owned(), cx)
                        }))
                        .child(key),
                    );
            }
            let id = message.id.clone();
            row = row.child(
                Button::new(gpui::ElementId::Name(
                    format!("react-more-{}", message.id).into(),
                ))
                .accessibility_label("More reactions")
                .flex()
                .items_center()
                .justify_center()
                .size(target_size(34.))
                .rounded_full()
                .cursor_pointer()
                .hover_fade(palette.muted, hover)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.toggle_emoji(emoji::EmojiTarget::Reaction(id.clone()), window, cx)
                }))
                .child(icon(
                    Icon::FaceSlightlySmilingPlus,
                    16.,
                    palette.foreground,
                )),
            );
        }
        if features.replies {
            let message = message.clone();
            row = row.child(
                Button::new(gpui::ElementId::Name(
                    format!("reply-{}", message.id).into(),
                ))
                .accessibility_label("Reply")
                .flex()
                .items_center()
                .gap_1()
                .px_3()
                .h(target_size(34.))
                .rounded_full()
                .text_sm()
                .text_color(palette.foreground)
                .cursor_pointer()
                .hover_fade(palette.muted, hover)
                .on_click(
                    cx.listener(move |this, _, window, cx| this.reply_to(&message, window, cx)),
                )
                .child(icon(Icon::Reply, 14., palette.foreground))
                .child("Reply"),
            );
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
            row = row.child(
                action_chip(
                    format!("reply-in-thread-{}", message.id),
                    "Thread",
                    Some(icon(Icon::MessagesSquare, 14., palette.foreground)),
                    palette,
                )
                .accessibility_label("Reply in a thread")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_thread(root.clone(), window, cx);
                    this.composer
                        .update(cx, |composer, cx| composer.focus(window, cx));
                })),
            );
        }
        // Android has no dialog to ask where; it saves to the downloads.
        let can_save = self.hooks.save_download.is_some() || !cfg!(target_os = "android");
        if message.attachment.is_some() && can_save && message.state != MessageState::Sending {
            let message = message.clone();
            row = row.child(
                action_chip(
                    format!("save-{}", message.id),
                    "Save",
                    Some(icon(Icon::Download, 14., palette.foreground)),
                    palette,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.save(&message, cx))),
            );
        }
        let editable = matches!(message.kind, MessageKind::Text | MessageKind::Emote)
            && message.attachment.is_none()
            && message.poll.is_none()
            && message.state != MessageState::Sending;
        if message.own && features.edits && editable {
            let message = message.clone();
            row =
                row.child(
                    action_chip(
                        format!("edit-{}", message.id),
                        "Edit",
                        Some(icon(Icon::Pencil, 14., palette.foreground)),
                        palette,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.start_editing(&message, window, cx)
                    })),
                );
        }
        // Pinning, for those the room lets, and reporting others' messages
        // (Matrix).
        let (can_pin, pinned, room_id, protocol) = {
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
            )
        };
        if let Some(event_id) = message.event_id.clone().filter(|_| can_pin && sent) {
            row = row.child(
                action_chip(
                    format!("pin-{}", message.id),
                    if pinned { "Unpin" } else { "Pin" },
                    Some(icon(
                        if pinned { Icon::PinOff } else { Icon::Pin },
                        14.,
                        palette.foreground,
                    )),
                    palette,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let event_id = event_id.clone();
                    this.chat.update(cx, |chat, _| {
                        chat.send_open(|conversation| BackendCommand::SetPinned {
                            conversation,
                            event_id,
                            pinned: !pinned,
                        })
                    });
                })),
            );
        }
        if let (Some(event_id), Some(conversation), Some(Protocol::Matrix)) =
            (message.event_id.clone(), room_id, protocol)
            && !message.own
        {
            let sender = message.sender_name.clone();
            row = row.child(
                action_chip(
                    format!("report-{}", message.id),
                    "Report",
                    Some(icon(Icon::Flag, 14., palette.foreground)),
                    palette,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.start_report(
                        ReportTarget::Message {
                            conversation: conversation.clone(),
                            event_id: event_id.clone(),
                        },
                        sender.clone(),
                        window,
                        cx,
                    )
                })),
            );
        }
        if message.own && features.deletes && message.state != MessageState::Sending {
            let id = message.id.clone();
            row = row.child(
                action_chip(
                    format!("delete-{}", message.id),
                    "Delete",
                    Some(icon(Icon::Trash2, 14., palette.destructive)),
                    palette,
                )
                .text_color(palette.destructive)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.confirm_delete = true;
                    if let Some(ix) = this.shown.iter().position(|m| m.id == id) {
                        this.timeline.splice(ix..ix + 1, 1);
                    }
                    cx.notify();
                })),
            );
        }
        row.into_any_element()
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
                        cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                            this.toggle_menu(MenuKind::NewChat, event.position(), cx)
                        }),
                    )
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
                                .flex_none()
                                .p_1()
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

impl Render for ConfluxApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
        let narrow = width < Pixels::from(WIDE_LAYOUT);
        if self.emoji.is_some() {
            let width = f32::from(width) - insets.left - insets.right;
            let pane = if narrow {
                width
            } else {
                width
                    - RAIL_WIDTH
                    - SIDEBAR_WIDTH
                    - if self.show_details {
                        info::INFO_WIDTH
                    } else {
                        0.
                    }
            };
            self.fit_emoji(pane, cx);
        }
        let compact = !narrow && self.chat.read(cx).compact();
        if self.compact != compact {
            self.compact = compact;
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

        let content = if !has_accounts || self.adding_account {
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
                let list = self.render_sidebar(&palette, true, window, cx);
                use gpui::AnimationExt as _;
                div()
                    .relative()
                    .size_full()
                    .child(list)
                    .with_animation(
                        "phone-list",
                        gpui::Animation::new(Duration::from_millis(220))
                            .with_easing(gpui::ease_out_quint()),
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
                .child(self.render_rail(&palette, cx))
                .child(self.render_sidebar(&palette, false, window, cx))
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
        let ui_font = gpui_base::Theme::global(cx).tokens.typography.sans.clone();
        div()
            .id("conflux")
            .key_context("ConfluxApp")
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
                        .is_some_and(|c| c.invite.is_none())
                });
                if open && chat.thread.is_none() {
                    this.open_search(window, cx);
                }
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.background)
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
/// `content` in the middle of the timeline's width, as wide as
/// [`TIMELINE_MAX_WIDTH`] at most.
fn centered(content: impl IntoElement) -> AnyElement {
    div()
        .flex()
        .justify_center()
        .w_full()
        .child(content)
        .into_any_element()
}

fn switch_fade(id: &conflux_core::ConversationId, pane: gpui::Div) -> AnyElement {
    use gpui::AnimationExt as _;
    pane.with_animation(
        gpui::ElementId::Name(format!("chat-switch-{id}").into()),
        gpui::Animation::new(Duration::from_millis(160)).with_easing(gpui::ease_out_quint()),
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

/// The corner mark that tells which network an account is on: its
/// letter, in Matrix green or XMPP blue, ringed in `ring`.
fn protocol_badge(
    protocol: Protocol,
    size: f32,
    ring: Hsla,
    palette: &Palette,
) -> impl IntoElement {
    div()
        .absolute()
        .bottom(px(-2.))
        .right(px(-2.))
        .flex()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded_full()
        .border_2()
        .border_color(ring)
        .bg(palette.protocol(protocol))
        .text_color(gpui::white())
        .text_size(px(size * 0.5))
        .line_height(px(size * 0.5))
        .font_weight(FontWeight::BOLD)
        .child(match protocol {
            Protocol::Matrix => "M",
            Protocol::Xmpp => "X",
        })
}

/// Whether the sidebar shows a space's rooms to join instead of the list.
fn space_rooms_open(chat: &ChatState) -> bool {
    chat.space_rooms.is_some() || chat.directory.is_some()
}

/// When a conversation was last active, short enough for its row: the time
/// today, "Yesterday", the weekday within a week, else the date.
fn format_when(ms: i64) -> String {
    let Some(t) = local(ms) else {
        return String::new();
    };
    let now = Local::now();
    let days = (now.date_naive() - t.date_naive()).num_days();
    match days {
        ..=0 => t.format("%H:%M").to_string(),
        1 => "Yesterday".to_owned(),
        2..=6 => t.format("%a").to_string(),
        _ if t.year() == now.year() => t.format("%b %-d").to_string(),
        _ => t.format("%b %-d, %Y").to_string(),
    }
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

fn action_chip(
    id: String,
    label: impl Into<SharedString>,
    leading: Option<gpui::Svg>,
    palette: &Palette,
) -> crate::motion::HoverFade<gpui_base::Button> {
    let label = label.into();
    Button::new(gpui::ElementId::Name(id.into()))
        .hover_fade(palette.muted, palette.accent)
        .accessibility_label(label.clone())
        .flex()
        .items_center()
        .gap_1()
        .px_3()
        .h(target_size(34.))
        .rounded_full()
        .text_sm()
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
    use conflux_core::{BackendEvent, Storage};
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
            let app = cx.new(|cx| ConfluxApp::new(chat.clone(), hooks, window, cx));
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
                vec![BackendEvent::ConversationUpserted(room)],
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
                cx.new(|cx| ConfluxApp::new(chat.clone(), PlatformHooks::default(), window, cx));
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
                    BackendEvent::ConversationUpserted(ana),
                    BackendEvent::ConversationUpserted(bo),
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
        let open = |cx: &mut VisualTestContext, id: &conflux_core::ConversationId| {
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

    use conflux_core::{BackendCommand, ConversationId};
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

    #[allow(clippy::type_complexity)]
    fn chat_fixture(
        cx: &mut TestAppContext,
    ) -> (
        VisualTestContext,
        Entity<ConfluxApp>,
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
                ConfluxApp::new(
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
                    BackendEvent::ConversationUpserted(Conversation::new(
                        "!a:example.org",
                        "A",
                        ConversationKind::Group,
                    )),
                    BackendEvent::ConversationUpserted(Conversation::new(
                        "!b:example.org",
                        "B",
                        ConversationKind::Group,
                    )),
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
            if let BackendCommand::SaveMedia { path, .. } = cmd {
                assert_eq!(path, p);
                failed = true;
                chat.update(&mut cx, |chat, cx| {
                    chat.apply_test_event(
                        id.clone(),
                        BackendEvent::SaveFailed {
                            path,
                            error: "download failed".into(),
                        },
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
            !std::iter::from_fn(|| rx.try_recv().ok())
                .any(|cmd| matches!(cmd, BackendCommand::SendFile { .. }))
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
                .any(|cmd| matches!(cmd, BackendCommand::SaveMedia { .. }))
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
            !std::iter::from_fn(|| rx.try_recv().ok())
                .any(|cmd| matches!(cmd, BackendCommand::SendVoice { .. }))
        );
    }

    #[gpui::test]
    fn reopening_room_restarts_history_pagination(cx: &mut TestAppContext) {
        let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
        let room = ConversationId("!a:example.org".into());
        let page = |start| BackendEvent::TimelineReset {
            conversation: room.clone(),
            messages: (start..60)
                .map(|n| Message::text(n.to_string(), "@bo:example.org", "text", n))
                .collect(),
        };
        chat.update(&mut cx, |chat, cx| {
            chat.apply_test_event(id.clone(), page(0), cx);
            chat.apply_test_event(id.clone(), BackendEvent::HistoryExhausted(room.clone()), cx);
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
            if matches!(cmd, BackendCommand::LoadOlder(ref r) if r == &room) {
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
            matches!(cmd, BackendCommand::EditMessage { message_id, body, .. }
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
                    BackendEvent::ThreadReset {
                        conversation: ConversationId("!a:example.org".into()),
                        root: root.into(),
                        messages: vec![m.clone()],
                    },
                    cx,
                )
            });
            app.update(&mut cx, |app, cx| app.open_media(&m, cx));
            while let Ok(cmd) = rx.try_recv() {
                if let BackendCommand::SaveMedia { path, .. } = cmd {
                    std::fs::write(&path, bytes).unwrap();
                    chat.update(&mut cx, |chat, cx| {
                        chat.apply_test_event(id.clone(), BackendEvent::Saved(path), cx)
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

    #[gpui::test]
    fn failed_history_request_can_be_retried(cx: &mut TestAppContext) {
        let (mut cx, _app, chat, rx, _dir, id) = chat_fixture(cx);
        let room = ConversationId("!a:example.org".into());
        chat.update(&mut cx, |chat, cx| {
            chat.apply_test_event(
                id.clone(),
                BackendEvent::TimelineReset {
                    conversation: room.clone(),
                    messages: vec![Message::text("42", "@someone:example.org", "Hi", 42)],
                },
                cx,
            );
            chat.load_older(cx);
            assert!(chat.active_timeline().unwrap().loading_older);
            while rx.try_recv().is_ok() {}
            chat.apply_test_event(
                id,
                BackendEvent::HistoryPageFinished {
                    conversation: room.clone(),
                    thread: None,
                    error: Some("Loading history failed: timeout".to_string()),
                },
                cx,
            );
            chat.load_older(cx);
        });
        assert!(
            matches!(rx.try_recv(), Ok(BackendCommand::LoadOlder(_))),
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
                    BackendEvent::HistoryPageFinished {
                        conversation: room.clone(),
                        thread,
                        error: Some("timeout".into()),
                    },
                    cx,
                );
                assert_eq!(chat.active_timeline().unwrap().loading_older, !current);
                chat.load_older(cx);
                if !current {
                    assert!(rx.is_empty());
                }
            }
        });
        assert!(matches!(rx.try_recv(), Ok(BackendCommand::LoadOlderInThread(c)) if c == room));
    }

    #[gpui::test]
    fn reselecting_active_account_preserves_conversation(cx: &mut TestAppContext) {
        let (mut cx, app, chat, _rx, _dir, id) = chat_fixture(cx);
        let room = ConversationId("!a:example.org".into());
        chat.update(&mut cx, |chat, cx| {
            chat.apply_test_event(
                id.clone(),
                BackendEvent::TimelineReset {
                    conversation: room.clone(),
                    messages: vec![Message::text("42", "@someone:example.org", "Hi", 42)],
                },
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
