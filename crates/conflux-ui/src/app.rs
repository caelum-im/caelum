//! The root view: account rail, conversation list, timeline and composer,
//! laid out in three panes on wide windows and as a stack on phones.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use chrono::{Datelike as _, Local, TimeZone as _};
use conflux_core::{
    AccountId, Attachment, AttachmentKind, ContactStatus, Conversation, ConversationDetails,
    ConversationKind, ConversationSecurity, DeviceTrust, Features, IdentityChange, IdentityTrust,
    KeyTrust, Member, Message, MessageKind, MessageState, NotifyLevel, PeerIdentity, Protocol,
    ReplyPreview, ThreadSummary, format_size, group_fingerprint,
};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, FollowMode, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ListAlignment, ListState, ObjectFit, ParentElement as _,
    PathPromptOptions, Pixels, Render, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _, Subscription, Task, Window, div, img, list, prelude::FluentBuilder as _, px,
    relative, size,
};
use gpui_base::input::{InputEvent, InputState, TextareaState};
use gpui_base::{Button, v_virtual_list};

use crate::PlatformHooks;
use crate::icons::{Icon, icon};
use crate::ime::Field;
use crate::login::LoginView;
use crate::mention;
use crate::security::SecurityPanel;
use crate::state::{ChatEvent, ChatState, Connection, Preview};
use crate::theme::Palette;
use crate::widgets::{
    ButtonKind, avatar, avatar_or_image, badge, button, composer_field, icon_button,
    icon_button_in, on_text_click, selectable, text_field, with_status_dot,
};

/// Windows narrower than this use the stacked phone layout.
const WIDE_LAYOUT: f32 = 720.;
const RAIL_WIDTH: f32 = 64.;
const SIDEBAR_WIDTH: f32 = 300.;
const CONVERSATION_ROW: f32 = 64.;
/// Whether Enter sends in the composer. Phones follow the mobile convention:
/// Enter starts a new line and the Send button sends.
const ENTER_SENDS: bool = !cfg!(target_os = "android");
/// Consecutive messages from one sender within this window share a header.
const GROUP_WINDOW_MS: i64 = 5 * 60 * 1000;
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
mod emoji;
mod media;
mod search;
mod spaces;

/// The visible layer that owns the next system Back action.
enum BackTarget {
    Security,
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
    /// Ids of the messages the list currently shows, to compute splices.
    shown: Vec<Message>,
    timeline: ListState,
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
        hooks.bind_input(&composer, Field::Prose, window, cx);
        for input in [
            &create_name_input,
            &rename_input,
            &topic_input,
            &search_input,
            &emoji_input,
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
        // Activating a notification opens its conversation.
        if let Some(opened) = hooks.notification_opened.clone() {
            cx.spawn_in(window, async move |this, cx| {
                while let Ok(tag) = opened.recv().await {
                    let Some((account, conversation, thread)) = crate::parse_notification_tag(&tag)
                    else {
                        continue;
                    };
                    let alive = this.update_in(cx, |this, window, cx| {
                        this.leave_timeline(window, cx);
                        this.clear_conversation_ui();
                        this.chat.update(cx, |chat, cx| {
                            chat.notification_opened(account, conversation, thread, cx)
                        });
                        this.sync_timeline(cx);
                        window.activate_window();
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
        timeline.set_scroll_handler(move |event, _window, cx| {
            // Near the top: fetch older history.
            if event.is_scrolled
                && event.visible_range.start <= 2
                && let Some(chat) = weak_chat.upgrade()
            {
                chat.update(cx, |chat, cx| chat.load_older(cx));
            }
        });

        let subscriptions = vec![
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
                        this.sync_timeline(cx);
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
                    let _ = std::fs::remove_file(path);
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
            cx.subscribe(&search_input, |this, _, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.submit_search(cx);
                }
            }),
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
        ];
        let old_media = {
            let chat = chat.read(cx);
            vec![chat.media_dir(), chat.recordings_dir()]
        };
        cx.background_executor()
            .spawn(async move { media::prune(&old_media) })
            .detach();

        Self {
            chat,
            hooks,
            back_enabled: false,
            login,
            security,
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
            shown: Vec::new(),
            timeline,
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
        self.shown = messages;
        cx.notify();
    }

    /// Opens a conversation as if the user clicked it.
    #[cfg(feature = "demo")]
    pub fn demo_open(&mut self, id: conflux_core::ConversationId, cx: &mut Context<Self>) {
        self.open_conversation(id, cx);
        let image = crate::demo::sample_image();
        self.chat
            .update(cx, |chat, cx| chat.demo_previews(&image, cx));
    }

    /// Opens the demo XMPP chat with its encryption panel showing.
    #[cfg(feature = "demo")]
    pub fn demo_encryption(&mut self, cx: &mut Context<Self>) {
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
            self.open_conversation(
                conflux_core::ConversationId("juliet@example.net".into()),
                cx,
            );
            self.show_security = true;
        }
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

    /// Opens the "verify this device" dialog for the active account.
    #[cfg(feature = "demo")]
    pub fn demo_verify(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.chat.read(cx).active_account.clone() {
            self.security
                .update(cx, |panel, cx| panel.demo_open(id, cx));
        }
    }

    fn open_conversation(&mut self, id: conflux_core::ConversationId, cx: &mut Context<Self>) {
        self.clear_conversation_ui();
        self.shown.clear();
        self.timeline.reset(0);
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
        self.selected = None;
        self.confirm_delete = false;
        self.confirm_leave = false;
        self.replying_to = None;
        self.editing = None;
        self.show_security = false;
        self.show_notify = false;
        self.show_details = false;
        self.confirm_remove = false;
        self.typing_idle = None;
        self.mention_at = None;
        self.mentions.clear();
        self.emoji = None;
    }

    fn back_target(&self, cx: &gpui::App) -> Option<BackTarget> {
        let chat = self.chat.read(cx);
        let signed_in = chat.signed_in().next().is_some();
        if signed_in && self.security.read(cx).dialog_account(chat).is_some() {
            Some(BackTarget::Security)
        } else if !signed_in || self.adding_account {
            if self.login.read(cx).pending {
                Some(BackTarget::SignIn)
            } else {
                signed_in.then_some(BackTarget::AddAccount)
            }
        } else if chat.active_conversation.is_some() {
            Some(BackTarget::Chat)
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
        self.timeline.scroll_to_end();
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
        cx.notify();
    }

    /// Lets the user pick a file and sends it to the open conversation.
    fn attach(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Send".into()),
        });
        cx.spawn(async move |this, cx| {
            let path = match picked.await {
                Ok(Ok(Some(mut paths))) if !paths.is_empty() => paths.remove(0),
                Ok(Ok(_)) | Err(_) => return,
                Ok(Err(e)) => {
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
                this.chat.update(cx, |chat, _| chat.send_file(path));
                this.timeline.scroll_to_end();
            });
        })
        .detach();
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
        let picked = cx.prompt_for_new_path(&directory, Some(&attachment.name));
        let id = message.id.clone();
        if self.selected.as_ref() == Some(&id) {
            self.toggle_selected(id.clone(), cx);
        }
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = picked.await {
                let _ = this.update(cx, |this, cx| {
                    this.chat.update(cx, |chat, _| chat.save_media(id, path));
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
            let _ = std::fs::remove_file(&path);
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

    fn cancel_delete(&mut self, cx: &mut Context<Self>) {
        self.confirm_delete = false;
        if let Some(id) = &self.selected
            && let Some(ix) = self.shown.iter().position(|m| &m.id == id)
        {
            self.timeline.splice(ix..ix + 1, 1);
        }
        cx.notify();
    }

    fn delete(&mut self, id: String, cx: &mut Context<Self>) {
        self.chat
            .update(cx, |chat, _| chat.delete_message(id.clone()));
        if self.editing.as_ref() == Some(&id) {
            self.editing = None;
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
        if self.show_details {
            self.show_security = false;
            self.show_notify = false;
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
            let ring = palette.primary;
            // The status dot is a sibling of the button rather than its child:
            // GPUI paints an element's border after its children, so the
            // selection ring would otherwise draw over the dot.
            rail = rail.child(
                div()
                    .relative()
                    .child(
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
                                ring
                            } else {
                                gpui::transparent_black()
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.confirm_sign_out = false;
                                this.clear_conversation_ui();
                                this.chat
                                    .update(cx, |chat, cx| chat.select_account(id.clone(), cx));
                                this.shown.clear();
                                this.timeline.reset(0);
                            }))
                            .child(avatar_or_image(
                                account.avatar_image(account.avatar.as_deref()),
                                &account.user_id,
                                &account.user_id,
                                40.,
                                palette,
                            )),
                    )
                    .child(
                        div()
                            .absolute()
                            .bottom_0()
                            .right_0()
                            .size(px(14.))
                            .rounded_full()
                            .border_2()
                            .border_color(palette.muted)
                            .bg(palette.protocol(protocol)),
                    ),
            );
        }
        rail.child(
            icon_button_in(
                "add-account",
                Icon::Plus,
                22.,
                palette.foreground,
                "Add account",
                palette,
                cx.listener(|this, _, window, cx| this.start_adding_account(window, cx)),
            )
            .size(px(44.))
            .rounded_full()
            .bg(palette.background),
        )
    }

    fn render_sidebar(
        &self,
        palette: &Palette,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let strip = narrow.then(|| self.render_account_strip(palette, cx).into_any_element());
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
        let count = chat.listed().count();
        let filtered = chat.space.is_some();
        let space_filter = self.render_space_filter(account, chat.space.as_ref(), palette, cx);
        let space_rooms = chat
            .space_rooms
            .as_ref()
            .map(|listing| self.render_space_rooms(account, listing, palette, cx));
        let sizes = Rc::new(vec![size(px(SIDEBAR_WIDTH), px(CONVERSATION_ROW)); count]);
        let protocol = account.protocol;
        let user_id = account.user_id.clone();
        let entity = cx.entity();
        let security = SecurityPanel::banner(&self.security, account, palette, cx);

        div()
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
            // Header: account and actions.
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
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
                                            .child(badge(
                                                protocol.label(),
                                                palette.protocol(protocol),
                                                gpui::white(),
                                            ))
                                            .child(
                                                selectable("account-id", user_id)
                                                    .truncate()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(palette.foreground),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_xs()
                                            .text_color(if offline {
                                                palette.destructive
                                            } else {
                                                palette.muted_foreground
                                            })
                                            .child(status),
                                    ),
                            )
                            .child(icon_button(
                                "add-contact",
                                Icon::UserPlus,
                                match protocol {
                                    Protocol::Matrix => "Start a chat",
                                    Protocol::Xmpp => "Add a contact",
                                },
                                palette,
                                cx.listener(|this, _, window, cx| {
                                    this.toggle_add_box(AddBox::Contact, window, cx)
                                }),
                            ))
                            .child(icon_button(
                                "join",
                                Icon::Hash,
                                "Join or create a group chat",
                                palette,
                                cx.listener(|this, _, window, cx| {
                                    this.toggle_add_box(AddBox::Room, window, cx)
                                }),
                            ))
                            .when(account.encryption.is_some(), |d| {
                                let panel = self.security.clone();
                                let id = account.id.clone();
                                d.child(icon_button(
                                    "encryption",
                                    Icon::KeyRound,
                                    "Encryption",
                                    palette,
                                    move |_, window, cx| {
                                        panel.update(cx, |panel, cx| panel.open(&id, window, cx));
                                    },
                                ))
                            })
                            .child(icon_button(
                                "sign-out",
                                Icon::LogOut,
                                "Sign out",
                                palette,
                                cx.listener(|this, _, _, cx| {
                                    this.confirm_sign_out = !this.confirm_sign_out;
                                    cx.notify();
                                }),
                            )),
                    )
                    .children(strip)
                    .children(space_filter)
                    .children(security)
                    .when(self.confirm_sign_out, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .p_2()
                                .rounded(px(8.))
                                .bg(palette.destructive.opacity(0.1))
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(palette.foreground)
                                        .child("Sign out and delete this account's local data?"),
                                )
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
                        d.child(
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
                                )),
                        )
                        .when(kind == AddBox::Room, |d| {
                            d.child(
                                action_chip(
                                    "new-group".into(),
                                    "New group chat",
                                    Some(icon(Icon::Plus, 14., palette.foreground)),
                                    palette,
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.toggle_add_box(AddBox::Create, window, cx)
                                    },
                                )),
                            )
                        })
                    }),
            )
            // Conversation list, or the rooms of a space to join.
            .child(if let Some(space_rooms) = space_rooms {
                space_rooms
            } else if count == 0 && filtered {
                div()
                    .flex_1()
                    .p_6()
                    .text_sm()
                    .text_color(palette.muted_foreground)
                    .child(div().w_full().text_center().child(
                        "You have joined none of this space's rooms. See them with All rooms.",
                    ))
                    .into_any_element()
            } else if count == 0 {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_6()
                    .text_sm()
                    .text_color(palette.muted_foreground)
                    // The text needs a box of the list's width to wrap in;
                    // on its own it is laid out on one line and centered,
                    // which cuts off both ends on a phone.
                    .child(div().w_full().text_center().child(
                        if !matches!(account.connection, Connection::Online) {
                            "Loading conversations…"
                        } else if protocol == Protocol::Xmpp {
                            "No conversations yet. Add a contact, or join or create a group chat with #."
                        } else {
                            "No conversations yet. Start a chat, or join or create a group chat with #."
                        },
                    ))
                    .into_any_element()
            } else {
                v_virtual_list(
                    entity,
                    "conversations",
                    sizes,
                    |this, range, _window, cx| {
                        let palette = Palette::get(cx);
                        range
                            .map(|ix| this.render_conversation_row(ix, &palette, cx))
                            .collect::<Vec<_>>()
                    },
                )
                .flex_1()
                .into_any_element()
            })
            .into_any_element()
    }

    /// Account switcher for the phone layout, where there is no rail.
    fn render_account_strip(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let chat = self.chat.read(cx);
        let active = chat.active_account.clone();
        let mut strip = div().flex().gap_2().items_center();
        for account in chat.signed_in() {
            let id = account.id.clone();
            let selected = active.as_ref() == Some(&account.id);
            strip = strip.child(
                Button::new(gpui::ElementId::Name(
                    format!("strip-{}", account.id).into(),
                ))
                .accessibility_label(account.user_id.clone())
                .rounded_full()
                .border_2()
                .border_color(if selected {
                    palette.primary
                } else {
                    gpui::transparent_black()
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.chat
                        .update(cx, |chat, cx| chat.select_account(id.clone(), cx));
                }))
                .child(avatar_or_image(
                    account.avatar_image(account.avatar.as_deref()),
                    &account.user_id,
                    &account.user_id,
                    28.,
                    palette,
                )),
            );
        }
        strip.child(
            icon_button_in(
                "strip-add",
                Icon::Plus,
                16.,
                palette.foreground,
                "Add account",
                palette,
                cx.listener(|this, _, window, cx| this.start_adding_account(window, cx)),
            )
            .size(px(32.))
            .rounded_full()
            .bg(palette.muted),
        )
    }

    fn render_conversation_row(
        &self,
        ix: usize,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chat = self.chat.read(cx);
        let Some(account) = chat.active() else {
            return div().into_any_element();
        };
        let Some(conversation) = chat.listed().nth(ix) else {
            return div().into_any_element();
        };
        let selected = chat.active_conversation.as_ref() == Some(&conversation.id);
        let id = conversation.id.clone();
        let hover = palette.accent;
        let request = conversation.contact_request || conversation.invite.is_some();
        let preview = if let Some(invite) = &conversation.invite {
            match (conversation.kind, &invite.inviter) {
                (ConversationKind::Direct, _) => "Wants to chat with you".to_owned(),
                (ConversationKind::Group, Some(inviter)) => format!("Invitation from {inviter}"),
                (ConversationKind::Group, None) => "Invitation".to_owned(),
            }
        } else if conversation.contact_request {
            "Wants to add you as a contact".to_owned()
        } else {
            conversation
                .last_message
                .clone()
                .unwrap_or_else(|| match conversation.kind {
                    ConversationKind::Direct => conversation.id.0.clone(),
                    ConversationKind::Group => "Group".into(),
                })
        };
        Button::new(gpui::ElementId::Name(
            format!("conv-{}", conversation.id).into(),
        ))
        .accessibility_label(conversation.name.clone())
        .flex()
        .items_center()
        .gap_3()
        .h(px(CONVERSATION_ROW))
        .px_3()
        .w_full()
        .cursor_pointer()
        .when(selected, |d| d.bg(palette.accent))
        .hover(move |s| s.bg(hover))
        .on_click(cx.listener(move |this, _, _, cx| this.open_conversation(id.clone(), cx)))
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
            if selected {
                palette.accent
            } else {
                palette.surface
            },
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
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .line_height(px(22.))
                                .font_weight(if conversation.unread > 0 {
                                    FontWeight::BOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(palette.foreground)
                                .child(conversation.name.clone()),
                        )
                        .when(conversation.notify == NotifyLevel::Off, |d| {
                            d.child(icon(Icon::BellOff, 12., palette.muted_foreground))
                        })
                        .when(conversation.encrypted, |d| {
                            d.child(icon(Icon::Lock, 12., palette.muted_foreground))
                        }),
                )
                .child(
                    div()
                        .truncate()
                        .text_sm()
                        .line_height(px(20.))
                        .text_color(if request {
                            palette.primary
                        } else {
                            palette.muted_foreground
                        })
                        .child(preview),
                ),
        )
        .when(conversation.unread > 0, |d| {
            d.child(badge(
                conversation.unread.min(999).to_string(),
                palette.primary,
                palette.primary_foreground,
            ))
        })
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
        let (text, actions) = if self.confirm_leave {
            let elsewhere =
                if self.chat.read(cx).active().map(|a| a.protocol) == Some(Protocol::Xmpp) {
                    " Your other devices leave it too."
                } else {
                    ""
                };
            (
                format!(
                    "Leave {}? You will stop getting its messages.{elsewhere}",
                    conversation.name
                ),
                vec![
                    button(
                        "leave-cancel",
                        "Cancel",
                        ButtonKind::Ghost,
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
                text,
                vec![
                    button(
                        "invite-decline",
                        "Decline",
                        ButtonKind::Secondary,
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
                format!(
                    "{} wants to add you as a contact and see when you are online.",
                    conversation.name
                ),
                vec![
                    button(
                        "contact-decline",
                        "Decline",
                        ButtonKind::Secondary,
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
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_4()
                .py_2()
                .flex_none()
                .border_b_1()
                .border_color(palette.border)
                .bg(palette.muted)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .text_color(palette.foreground)
                        .child(text),
                )
                .children(actions)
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
        let mut banner = div()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .py_2()
            .flex_none()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.destructive.opacity(0.08));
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
                    ButtonKind::Secondary,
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
                    ButtonKind::Secondary,
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        let user = user.clone();
                        this.chat.update(cx, |chat, _| chat.accept_identity(user))
                    }),
                ));
            }
            banner = banner.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(palette.foreground)
                            .child(text),
                    )
                    .children(actions),
            );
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
    ) -> Vec<Button> {
        let mut actions = Vec::new();
        if peer.trust == IdentityTrust::Changed {
            let user = peer.user_id.clone();
            actions.push(button(
                "identity-withdraw",
                "Withdraw verification",
                ButtonKind::Secondary,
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

    /// The open conversation's notification level, to choose from.
    fn render_notify(
        &self,
        conversation: &Conversation,
        protocol: Protocol,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let group = conversation.kind == ConversationKind::Group;
        let explanation = match (conversation.notify, protocol) {
            (NotifyLevel::Default, Protocol::Matrix) => {
                "Follows your account's notification settings."
            }
            (NotifyLevel::Default, Protocol::Xmpp) if group => {
                "Every message in private group chats; in public ones, only messages that \
                 mention you."
            }
            (NotifyLevel::Default, Protocol::Xmpp) | (NotifyLevel::All, _) => {
                "Every new message notifies you."
            }
            (NotifyLevel::Mentions, Protocol::Matrix) => {
                "Only messages that mention you or one of your keywords notify you."
            }
            (NotifyLevel::Mentions, Protocol::Xmpp) => {
                "Only messages that mention your nickname notify you."
            }
            (NotifyLevel::Off, _) => "Nothing here notifies you.",
        };
        let mut choices = div().flex().flex_wrap().gap_2();
        for (level, label) in [
            (NotifyLevel::Default, "Default"),
            (NotifyLevel::All, "All messages"),
            (NotifyLevel::Mentions, "Mentions"),
            (NotifyLevel::Off, "Off"),
        ] {
            let chosen = conversation.notify == level;
            let mut chip = action_chip(format!("notify-{label}"), label, None, palette);
            if chosen {
                chip = chip
                    .bg(palette.primary)
                    .text_color(palette.primary_foreground);
            }
            choices = choices.child(chip.on_click(cx.listener(move |this, _, _, cx| {
                this.chat.update(cx, |chat, _| chat.set_notify(level));
                cx.notify();
            })));
        }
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
            .bg(palette.muted.opacity(0.5))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.foreground)
                    .child("Notifications"),
            )
            .child(choices)
            .child(
                div()
                    .text_xs()
                    .text_color(palette.muted_foreground)
                    .child(explanation),
            )
    }

    /// The details panel under a chat's header: the topic, and what the
    /// user may change: the name and topic, who is invited, or whether
    /// the contact stays.
    fn render_details(
        &self,
        details: &ConversationDetails,
        conversation: &Conversation,
        protocol: Protocol,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let group = conversation.kind == ConversationKind::Group;
        let muted = palette.muted_foreground;
        let row = |id: &'static str,
                   label: &'static str,
                   input: &Entity<InputState>,
                   action: &'static str,
                   detail: Detail| {
            div()
                .flex()
                .items_end()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .child(text_field(id, label, input, palette, window, cx)),
                )
                .child(button(
                    format!("{id}-submit"),
                    action,
                    ButtonKind::Secondary,
                    palette,
                    cx.listener(move |this, _, window, cx| this.submit_detail(detail, window, cx)),
                ))
        };
        let mut panel = div()
            .id("details-panel")
            .flex()
            .flex_col()
            .flex_none()
            .gap_3()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.muted.opacity(0.5))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.foreground)
                    .child("Details"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(conversation.id.0.clone()),
            );
        if !details.can_set_topic
            && let Some(topic) = &details.topic
        {
            panel = panel.child(
                selectable("room-topic", topic.clone())
                    .text_sm()
                    .text_color(palette.foreground),
            );
        }
        if details.can_rename {
            let label = if group {
                "Name"
            } else {
                "Name in your contacts"
            };
            panel = panel.child(row(
                "rename",
                label,
                &self.rename_input,
                "Rename",
                Detail::Name,
            ));
        }
        if details.can_set_topic {
            panel = panel.child(row(
                "topic",
                "Topic",
                &self.topic_input,
                "Set",
                Detail::Topic,
            ));
        }
        if details.can_invite {
            let label = match protocol {
                Protocol::Matrix => "Invite by user ID",
                Protocol::Xmpp => "Invite by address",
            };
            panel = panel.child(row(
                "invite",
                label,
                &self.invite_input,
                "Invite",
                Detail::Invite,
            ));
        }
        if group && !details.can_rename && !details.can_set_topic && !details.can_invite {
            panel = panel.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Only the room's owners and moderators can change it."),
            );
        }
        if details.can_remove {
            panel =
                panel.child(if self.confirm_remove {
                    div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_2()
                    .rounded(px(8.))
                    .bg(palette.destructive.opacity(0.1))
                    .child(div().text_sm().text_color(palette.foreground).child(format!(
                        "Remove {} from your contacts? You will stop seeing each other's \
                         status. The chat history stays.",
                        conversation.name
                    )))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                button(
                                    "remove-cancel",
                                    "Cancel",
                                    ButtonKind::Secondary,
                                    palette,
                                    cx.listener(|this, _, _, cx| {
                                        this.confirm_remove = false;
                                        cx.notify();
                                    }),
                                )
                                .flex_1(),
                            )
                            .child(
                                button(
                                    "remove-confirm",
                                    "Remove",
                                    ButtonKind::Danger,
                                    palette,
                                    cx.listener(|this, _, _, cx| {
                                        this.confirm_remove = false;
                                        this.show_details = false;
                                        this.chat.update(cx, |chat, _| chat.remove_contact());
                                        cx.notify();
                                    }),
                                )
                                .flex_1(),
                            ),
                    )
                } else {
                    div().flex().child(
                        action_chip(
                            "remove-contact".into(),
                            "Remove contact",
                            Some(icon(Icon::UserMinus, 14., palette.destructive)),
                            palette,
                        )
                        .text_color(palette.destructive)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.confirm_remove = true;
                            cx.notify();
                        })),
                    )
                });
        }
        panel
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
                    .bg(palette.primary)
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
        let mut devices = div().flex().flex_col().gap_2();
        if security.devices.is_empty() {
            devices = devices.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("No devices known yet."),
            );
        }
        for device in security.devices {
            let owner = if device.owner == own {
                "Your other device".to_owned()
            } else if group {
                format!("{}'s device", device.owner)
            } else {
                format!("{name}'s device")
            };
            let mut label = format!("{owner} · {}", trust_label(device.trust));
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
                    chips = chips.child(
                        action_chip(format!("trust-{text}-{key}"), text, None, palette).on_click(
                            cx.listener(move |this, _, _, cx| {
                                let (owner, id) = (owner.clone(), id.clone());
                                this.chat
                                    .update(cx, |chat, _| chat.set_key_trust(owner, id, trust));
                            }),
                        ),
                    );
                }
            }
            devices = devices.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_xs().text_color(muted).child(label))
                            .child(
                                selectable(
                                    gpui::ElementId::Name(format!("fingerprint-{key}").into()),
                                    match &device.fingerprint {
                                        Some(f) => group_fingerprint(f),
                                        None => "Key not fetched yet".to_owned(),
                                    },
                                )
                                .text_xs()
                                .text_color(palette.foreground),
                            ),
                    )
                    .child(chips),
            );
        }

        div()
            .id("encryption-panel")
            .flex()
            .flex_col()
            .flex_none()
            .gap_3()
            .px_4()
            .py_3()
            .max_h(px(320.))
            .overflow_y_scroll()
            .border_b_1()
            .border_color(palette.border)
            .bg(palette.muted.opacity(0.5))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(palette.foreground)
                            .child(status),
                    )
                    .child(button(
                        "encryption-toggle",
                        if enabled { "Turn off" } else { "Turn on" },
                        if enabled {
                            ButtonKind::Secondary
                        } else {
                            ButtonKind::Primary
                        },
                        palette,
                        cx.listener(move |this, _, _, cx| {
                            this.chat
                                .update(cx, |chat, _| chat.set_encryption(!enabled));
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("This device ({})", security.own_device)),
                    )
                    .child(
                        selectable(
                            "own-fingerprint",
                            group_fingerprint(&security.own_fingerprint),
                        )
                        .text_xs()
                        .text_color(palette.foreground),
                    ),
            )
            .child(devices)
            .child(div().text_xs().text_color(muted).child(format!(
                "Compare these fingerprints with the ones {name}'s devices show, then verify \
                 them. Once a device is verified, new devices are not encrypted for until you \
                 verify them too."
            )))
    }

    fn render_chat(
        &self,
        palette: &Palette,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let send_hover = palette.primary.opacity(0.85);
        // With nothing typed, the button records a voice message instead.
        let voice = self.hooks.audio.is_some()
            && self.editing.is_none()
            && self.composer.read(cx).value().trim().is_empty();
        let chat = self.chat.read(cx);
        let Some(account) = chat.active() else {
            return self
                .render_placeholder(palette, "Add an account to start chatting.")
                .into_any_element();
        };
        let Some(conversation) = chat
            .active_conversation
            .as_ref()
            .and_then(|id| account.conversations.get(id))
            .cloned()
        else {
            return self
                .render_placeholder(palette, "Select a conversation.")
                .into_any_element();
        };
        if let Some(list) = &chat.thread_list {
            return self.render_threads(&conversation, list, palette, cx);
        }
        if let Some(search) = &chat.search {
            return self.render_search(&conversation, search, palette, window, cx);
        }
        let timeline = chat.active_timeline();
        let loading = timeline.is_some_and(|t| t.loading_older);
        let at_start = timeline.is_some_and(|t| t.at_start);
        let empty = timeline.is_none_or(|t| t.is_empty());
        let typing = timeline.and_then(|t| typing_line(&t.typing));
        let security = chat.open_security().cloned();
        let keyboard = self.hooks.keyboard_height();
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
        let details = account.details.get(&conversation.id).cloned();
        let topic = details.as_ref().and_then(|d| d.topic.clone());
        let subtitle = match (conversation.presence, conversation.contact) {
            _ if conversation.kind == ConversationKind::Group && topic.is_some() => {
                topic.unwrap_or_default()
            }
            (Some(presence), _) if conversation.kind == ConversationKind::Direct => {
                format!("{} · {address}", presence.label())
            }
            (None, Some(ContactStatus::Requested)) => {
                format!("Contact request sent · {address}")
            }
            _ => address.to_owned(),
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
                        .hover(|s| s.bg(palette.muted))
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

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(palette.background)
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
                    .child(with_status_dot(
                        avatar_or_image(
                            header_image,
                            &conversation.id.0,
                            &conversation.name,
                            32.,
                            palette,
                        ),
                        32.,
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
                                selectable(
                                    "chat-title",
                                    if in_thread {
                                        "Thread".to_owned()
                                    } else {
                                        conversation.name.clone()
                                    },
                                )
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.foreground),
                            )
                            .child(
                                selectable(
                                    "chat-subtitle",
                                    if in_thread {
                                        conversation.name.clone()
                                    } else {
                                        subtitle
                                    },
                                )
                                .truncate()
                                .text_xs()
                                .text_color(palette.muted_foreground),
                            ),
                    )
                    .when_some(conversation.peer.as_ref(), |d, peer| {
                        let (glyph, color, label) = match peer.trust {
                            IdentityTrust::Verified => {
                                (Icon::ShieldCheck, palette.foreground, "Verified")
                            }
                            IdentityTrust::Unverified => {
                                (Icon::Shield, palette.muted_foreground, "Not verified")
                            }
                            IdentityTrust::Changed => {
                                (Icon::ShieldAlert, palette.destructive, "Identity changed")
                            }
                        };
                        d.child(icon_button_in(
                            "identity",
                            glyph,
                            18.,
                            color,
                            label,
                            palette,
                            cx.listener(|this, _, _, cx| {
                                this.show_security = !this.show_security;
                                cx.notify();
                            }),
                        ))
                    })
                    .when_some(security.as_ref(), |d, security| {
                        let (glyph, color) = if security.enabled {
                            (Icon::Lock, palette.foreground)
                        } else {
                            (Icon::LockOpen, palette.muted_foreground)
                        };
                        d.child(icon_button_in(
                            "encryption",
                            glyph,
                            18.,
                            color,
                            "Encryption",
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
                            "Search",
                            palette,
                            cx.listener(|this, _, window, cx| this.open_search(window, cx)),
                        ))
                    })
                    .when(
                        protocol.features().threads && !in_thread && invited.is_none(),
                        |d| {
                            d.child(icon_button_in(
                                "threads",
                                Icon::MessagesSquare,
                                18.,
                                if conversation.thread_unread.is_empty() {
                                    palette.muted_foreground
                                } else {
                                    palette.primary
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
                    .when(invited.is_none(), |d| {
                        let glyph = match conversation.notify {
                            NotifyLevel::Off => Icon::BellOff,
                            NotifyLevel::Mentions => Icon::AtSign,
                            NotifyLevel::Default | NotifyLevel::All => Icon::Bell,
                        };
                        d.child(icon_button_in(
                            "notifications",
                            glyph,
                            18.,
                            palette.muted_foreground,
                            "Notifications",
                            palette,
                            cx.listener(|this, _, _, cx| {
                                this.show_notify = !this.show_notify;
                                this.show_security = false;
                                this.show_details = false;
                                cx.notify();
                            }),
                        ))
                    })
                    .when(details.is_some() && invited.is_none(), |d| {
                        d.child(icon_button_in(
                            "details",
                            Icon::Info,
                            18.,
                            palette.muted_foreground,
                            "Details",
                            palette,
                            cx.listener(|this, _, window, cx| this.toggle_details(window, cx)),
                        ))
                    })
                    .when(
                        conversation.kind == ConversationKind::Group && invited.is_none(),
                        |d| {
                            d.child(icon_button_in(
                                "leave",
                                Icon::DoorOpen,
                                18.,
                                palette.muted_foreground,
                                "Leave",
                                palette,
                                cx.listener(|this, _, _, cx| {
                                    this.confirm_leave = true;
                                    cx.notify();
                                }),
                            ))
                        },
                    ),
            )
            .children(contact_banner)
            .children(identity_banner)
            .when(self.show_notify && invited.is_none(), |d| {
                d.child(self.render_notify(&conversation, protocol, palette, cx))
            })
            .when_some(
                details.filter(|_| self.show_details && invited.is_none()),
                |d, details| {
                    d.child(self.render_details(
                        &details,
                        &conversation,
                        protocol,
                        palette,
                        window,
                        cx,
                    ))
                },
            )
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
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        list(
                            self.timeline.clone(),
                            cx.processor(|this, ix: usize, _window, cx| {
                                this.render_message(ix, cx)
                            }),
                        )
                        .size_full()
                        .px_3(),
                    )
                    .when((loading || empty) && invited.is_none(), |d| {
                        let note = if loading {
                            "Loading history…"
                        } else if at_start {
                            "No messages yet."
                        } else {
                            "Loading…"
                        };
                        d.child(
                            div()
                                .absolute()
                                .top_2()
                                .left_0()
                                .right_0()
                                .flex()
                                .justify_center()
                                .child(
                                    div()
                                        .px_3()
                                        .py_1()
                                        .rounded_full()
                                        .bg(palette.muted)
                                        .text_xs()
                                        .text_color(palette.muted_foreground)
                                        .child(note),
                                ),
                        )
                    })
                    .when(self.emoji.is_some(), |d| {
                        d.child(self.render_emoji_picker(palette, window, cx))
                    }),
            )
            .when_some(typing, |d, typing| {
                d.child(
                    div()
                        .flex_none()
                        .px_4()
                        .pb_1()
                        .truncate()
                        .text_xs()
                        .italic()
                        .text_color(palette.muted_foreground)
                        .child(typing),
                )
            })
            .when(invited.is_none(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_3()
                        .pb(px(12. + keyboard))
                        .flex_none()
                        .border_t_1()
                        .border_color(palette.border)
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
                                .child(composer_field(&self.composer, palette, window, cx))
                                .child(
                                    icon_button_in(
                                        "composer-emoji",
                                        Icon::FaceSlightlySmiling,
                                        18.,
                                        palette.muted_foreground,
                                        "Emoji",
                                        palette,
                                        cx.listener(|this, _, window, cx| {
                                            this.toggle_emoji(
                                                emoji::EmojiTarget::Composer,
                                                window,
                                                cx,
                                            )
                                        }),
                                    )
                                    .size(px(40.))
                                    .rounded_full(),
                                )
                                .child(
                                    if voice {
                                        icon_button_in(
                                            "record",
                                            Icon::Mic,
                                            18.,
                                            palette.primary_foreground,
                                            "Record a voice message",
                                            palette,
                                            cx.listener(|this, _, _, cx| this.start_recording(cx)),
                                        )
                                    } else {
                                        icon_button_in(
                                            "send",
                                            Icon::Send,
                                            18.,
                                            palette.primary_foreground,
                                            "Send",
                                            palette,
                                            cx.listener(|this, _, window, cx| {
                                                this.send(window, cx)
                                            }),
                                        )
                                    }
                                    .size(px(40.))
                                    .rounded_full()
                                    .bg(palette.primary)
                                    .hover(move |s| s.bg(send_hover)),
                                )
                                .into_any_element()
                        }),
                )
            })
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
                    .hover(move |s| s.bg(hover))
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
        let (group, sender_image) = {
            let chat = self.chat.read(cx);
            let account = chat.active();
            let group = account
                .zip(chat.active_conversation.as_ref())
                .and_then(|(a, id)| a.conversations.get(id))
                .is_some_and(|c| c.kind == ConversationKind::Group);
            let image = account.and_then(|a| a.avatar_image(message.sender_avatar.as_deref()));
            (group, image)
        };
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
                .text_xs()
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
        let show_body = poll.is_none() && (!body.is_empty() || message.attachment.is_none());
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

        div()
            .flex()
            .flex_col()
            .w_full()
            .pt(px(if continued && !new_day { 2. } else { 10. }))
            .when(new_day, |d| {
                d.child(
                    div()
                        .flex()
                        .justify_center()
                        .py_2()
                        .text_xs()
                        .text_color(palette.muted_foreground)
                        .child(format_day(message.timestamp_ms)),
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
                    .text_xs()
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
                            .max_w(relative(0.8))
                            .when(!sticker, |d| d.px_3())
                            .py_2()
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
                            .when(show_body, |d| {
                                d.child(
                                    selectable("body", body)
                                        .text_sm()
                                        .when(italic, |d| d.italic().opacity(0.8))
                                        .when(message.kind == MessageKind::Notice, |d| {
                                            d.opacity(0.85)
                                        }),
                                )
                            })
                            .children(link)
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .items_center()
                                    .gap_1()
                                    .text_xs()
                                    .opacity(0.7)
                                    .when(message.encrypted, |d| {
                                        d.child(icon(Icon::Lock, 11., bubble_fg))
                                    })
                                    .child(meta)
                                    .children(receipt),
                            ),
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
            )
            .into_any_element()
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
                .hover(move |s| s.bg(hover))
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
                            .h(px(28.))
                            .bg(palette.background)
                            .hover(move |s| s.bg(hover))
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
                .h(px(26.))
                .rounded_full()
                .border_1()
                .border_color(if reaction.own {
                    palette.primary
                } else {
                    palette.border
                })
                .bg(if reaction.own {
                    palette.accent
                } else {
                    palette.background
                })
                .text_xs()
                .text_color(palette.foreground)
                .when(can_react, |d| {
                    d.cursor_pointer().hover(move |s| s.bg(hover)).on_click(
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
                    .bg(palette.destructive)
                    .text_color(palette.destructive_foreground)
                    .hover(move |s| s.bg(destructive_hover))
                    .on_click(cx.listener(move |this, _, _, cx| this.delete(id.clone(), cx))),
                )
                .child(
                    action_chip(
                        format!("cancel-delete-{}", message.id),
                        "Cancel",
                        None,
                        palette,
                    )
                    .hover(move |s| s.bg(hover))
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
                        .size(px(34.))
                        .rounded_full()
                        .bg(palette.muted)
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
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
                .size(px(34.))
                .rounded_full()
                .bg(palette.muted)
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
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
                .h(px(34.))
                .rounded_full()
                .bg(palette.muted)
                .text_sm()
                .text_color(palette.foreground)
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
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
                .hover(move |s| s.bg(hover))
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
                .hover(move |s| s.bg(hover))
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
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.start_editing(&message, window, cx)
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
                .hover(move |s| s.bg(hover))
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

    fn render_placeholder(&self, palette: &Palette, text: &'static str) -> impl IntoElement {
        div()
            .flex_1()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(palette.background)
            .text_color(palette.muted_foreground)
            .child(text)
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
            (Some(error), _) => (error.clone(), true),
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
        let chat = self.chat.read(cx);
        let has_accounts = chat.signed_in().next().is_some();
        let conversation_open = chat.active_conversation.is_some();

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
                self.render_sidebar(&palette, true, window, cx)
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

        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.background)
            .text_color(palette.foreground)
            .pt(px(insets.top))
            .pb(px(insets.bottom))
            .pl(px(insets.left))
            .pr(px(insets.right))
            .child(div().flex_1().min_h_0().child(content))
            .when(has_accounts, |d| d.child(self.security.clone()))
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

/// A rounded text button in a message's action row.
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
    label: &'static str,
    leading: Option<gpui::Svg>,
    palette: &Palette,
) -> Button {
    Button::new(gpui::ElementId::Name(id.into()))
        .accessibility_label(label)
        .flex()
        .items_center()
        .gap_1()
        .px_3()
        .h(px(34.))
        .rounded_full()
        .bg(palette.muted)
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
}
