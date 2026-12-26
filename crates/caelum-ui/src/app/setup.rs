// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Setting the app up: its fields, and what it listens to.

use std::collections::{HashMap, HashSet};

use caelum_core::AccountId;
use gpui::{
    App, AppContext as _, Context, Entity, FollowMode, ListAlignment, ListState, Subscription,
    Task, Window,
};
use gpui_base::input::{InputEvent, InputState, TextareaState};

use super::emoji::EmojiPicker;
use super::messages::MessageList;
use super::overlays::Switcher;
use super::{CaelumApp, Detail, ENTER_SENDS, media, rooms};
use crate::about::AboutPanel;
use crate::ime::Field;
use crate::login::LoginView;
use crate::security::SecurityPanel;
use crate::settings::{SettingsEvent, SettingsPanel};
use crate::state::{ChatEvent, ChatState};
use crate::zoom::{self, px};
use crate::{NotificationAction, PlatformHooks};

/// The one-line text fields of the main window.
pub(super) struct Fields {
    /// The room to join, and the contact to add.
    pub join: Entity<InputState>,
    pub contact: Entity<InputState>,
    /// The new group chat's name and the people to invite to it.
    pub create_name: Entity<InputState>,
    pub create_invite: Entity<InputState>,
    /// The details panel's: the conversation's name and topic, the user's
    /// nickname in an XMPP room, and who to invite.
    pub rename: Entity<InputState>,
    pub topic: Entity<InputState>,
    pub nick: Entity<InputState>,
    pub invite: Entity<InputState>,
    /// Searches the open conversation.
    pub search: Entity<InputState>,
    /// Narrows the conversation list to names containing its text.
    pub list_filter: Entity<InputState>,
}

impl Fields {
    fn new(hooks: &PlatformHooks, window: &mut Window, cx: &mut Context<CaelumApp>) -> Self {
        let mut field = |placeholder: &'static str, kind: Field| {
            new_field(placeholder, kind, hooks, window, cx)
        };
        Self {
            join: field("#room:server or room@conference.server", Field::Address),
            contact: field("friend@example.org", Field::Address),
            create_name: field("Book club", Field::Prose),
            create_invite: field("friend@example.org", Field::Address),
            rename: field("", Field::Prose),
            topic: field("What it is about", Field::Prose),
            nick: field("", Field::Prose),
            invite: field("friend@example.org", Field::Address),
            search: field("Words to find", Field::Prose),
            list_filter: field("Find a conversation", Field::Prose),
        }
    }

    fn subscriptions(&self, window: &mut Window, cx: &mut Context<CaelumApp>) -> Vec<Subscription> {
        let mut on_enter = |field, submit| on_enter(field, submit, window, cx);
        let mut subscriptions = vec![
            on_enter(&self.join, CaelumApp::submit_add_box),
            on_enter(&self.contact, CaelumApp::submit_add_box),
            on_enter(&self.create_name, CaelumApp::submit_create),
            on_enter(&self.create_invite, CaelumApp::submit_create),
            on_enter(&self.rename, |this, window, cx| {
                this.submit_detail(Detail::Name, window, cx)
            }),
            on_enter(&self.nick, |this, window, cx| {
                this.submit_detail(Detail::Nickname, window, cx)
            }),
            on_enter(&self.topic, |this, window, cx| {
                this.submit_detail(Detail::Topic, window, cx)
            }),
            on_enter(&self.invite, |this, window, cx| {
                this.submit_detail(Detail::Invite, window, cx)
            }),
        ];
        subscriptions.extend([
            cx.subscribe(
                &self.search,
                |this, _, event: &InputEvent, cx| match event {
                    InputEvent::PressEnter { .. } => {
                        this.search_debounce = None;
                        this.submit_search(cx);
                    }
                    InputEvent::Change => this.search_typed(cx),
                    _ => {}
                },
            ),
            cx.subscribe(&self.list_filter, |_, _, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    cx.notify();
                }
            }),
        ]);
        subscriptions
    }
}

/// A text field the platform's keyboard knows.
pub(super) fn new_field(
    placeholder: &'static str,
    kind: Field,
    hooks: &PlatformHooks,
    window: &mut Window,
    cx: &mut Context<CaelumApp>,
) -> Entity<InputState> {
    let field = cx.new(|cx| {
        let field = InputState::new(window, cx);
        if placeholder.is_empty() {
            field
        } else {
            field.placeholder(placeholder)
        }
    });
    hooks.bind_input(&field, kind, window, cx);
    field
}

/// Does `submit` when Enter is pressed in a field.
pub(super) fn on_enter(
    field: &Entity<InputState>,
    submit: fn(&mut CaelumApp, &mut Window, &mut Context<CaelumApp>),
    window: &mut Window,
    cx: &mut Context<CaelumApp>,
) -> Subscription {
    cx.subscribe_in(
        field,
        window,
        move |this, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                submit(this, window, cx);
            }
        },
    )
}

impl CaelumApp {
    pub fn new(
        chat: Entity<ChatState>,
        hooks: PlatformHooks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let about = cx.new(|_| AboutPanel::new(hooks.clone()));
        let login =
            cx.new(|cx| LoginView::new(chat.clone(), about.clone(), hooks.clone(), window, cx));
        let security = cx.new(|cx| SecurityPanel::new(chat.clone(), hooks.clone(), window, cx));
        let settings = cx.new(|cx| SettingsPanel::new(chat.clone(), hooks.clone(), window, cx));
        let rooms = rooms::RoomUi::new(&hooks, window, cx);
        let fields = Fields::new(&hooks, window, cx);
        let picker = EmojiPicker::new(&hooks, window, cx);
        let switcher = Switcher::new(&hooks, window, cx);
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .submit_on_enter(ENTER_SENDS)
                .placeholder("Message")
        });
        hooks.bind_input(&composer, Field::Prose, window, cx);

        // Messages count as read only while the window has focus.
        let active = window.is_window_active();
        chat.update(cx, |chat, cx| chat.set_window_active(active, cx));
        // They stop with this window: another may open after it, which then
        // hears what the platform reports.
        let mut tasks = Self::follow_platform(&hooks, window, cx);
        tasks.extend(Self::follow_camera(&hooks, window, cx));
        tasks.extend(Self::look_for_cameras(&hooks, window, cx));

        let mut subscriptions = rooms.subscriptions(
            [&fields.contact, &fields.invite, &fields.create_invite],
            window,
            cx,
        );
        subscriptions.extend(fields.subscriptions(window, cx));
        subscriptions.push(picker.subscription(cx));
        subscriptions.push(switcher.subscription(window, cx));
        subscriptions.push(Self::follow_composer_input(&composer, window, cx));
        subscriptions.extend(Self::follow_chat(&chat, window, cx));
        subscriptions.extend([
            cx.observe(&security, |_, _, cx| cx.notify()),
            cx.observe(&settings, |_, _, cx| cx.notify()),
            cx.subscribe_in(
                &settings,
                window,
                |this, _, event, window, cx| match event {
                    SettingsEvent::Security(account) => this
                        .security
                        .update(cx, |panel, cx| panel.open(account, window, cx)),
                    SettingsEvent::About => this.about.update(cx, |panel, cx| panel.open(cx)),
                },
            ),
            cx.observe(&about, |_, _, cx| cx.notify()),
            cx.observe(&login, |this, login, cx| {
                if login.read(cx).cancelled {
                    this.adding_account = false;
                }
                cx.notify();
            }),
            cx.observe_window_activation(window, Self::window_activated),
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
            this.follow_composer(window, cx);
            this.sync_timeline(cx);
            this.hooks.update_background(&this.chat, cx);
        });
        cx.on_release(Self::window_closed).detach();

        let messages = MessageList::new(Self::new_message_list(&chat, cx));
        let call = cx.new(|cx| super::call::CallView::new(chat.clone(), cx));
        Self {
            chat,
            panes: super::panes::Panes::new(cx),
            hooks,
            back_enabled: false,
            login,
            security,
            settings,
            about,
            rooms,
            fields,
            picker,
            switcher,
            messages,
            open: Default::default(),
            adding_account: false,
            composer,
            create_private: true,
            create_in_space: true,
            add_box: None,
            confirm_sign_out: false,
            selected: None,
            menu_row: None,
            info_keep: Default::default(),
            members_keep: Default::default(),
            settings_keep: Default::default(),
            editing_draft: None,
            composer_target: None,
            downloads: HashMap::new(),
            media: Default::default(),
            viewer: None,
            call,
            camera: None,
            pushing: HashSet::new(),
            show_members: true,
            kept_alive: None,
            compact: false,
            zoom: zoom::factor(),
            menu_last: None,
            list_returned: None,
            list_covered: false,
            search_debounce: None,
            focus: cx.focus_handle(),
            reorder: Default::default(),
            _subscriptions: subscriptions,
            _tasks: tasks,
        }
    }

    /// Listens to what the platform reports: its Back button, push
    /// endpoints and notifications.
    fn follow_platform(
        hooks: &PlatformHooks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Task<()>> {
        let mut tasks = Vec::new();
        if let Some(back) = &hooks.back {
            let requested = back.requested.clone();
            tasks.push(cx.spawn_in(window, async move |this, cx| {
                while requested.recv().await.is_ok() {
                    if this
                        .update_in(cx, |this, window, cx| this.system_back(window, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
        // Endpoints go to their accounts' servers.
        if let Some(push) = &hooks.push {
            let endpoints = push.endpoints.clone();
            tasks.push(cx.spawn(async move |this, cx| {
                while let Ok((account, endpoint)) = endpoints.recv().await {
                    let alive = this.update(cx, |this, cx| {
                        this.chat.read(cx).set_push(&AccountId(account), endpoint);
                        // The app that gives them may be another now.
                        this.hooks.update_background(&this.chat, cx);
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            }));
        }
        if let Some(actions) = hooks.notification_actions.clone() {
            tasks.push(cx.spawn_in(window, async move |this, cx| {
                while let Ok((tag, action)) = actions.recv().await {
                    let alive = this.update_in(cx, |this, window, cx| {
                        this.notification_action(&tag, action, window, cx)
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            }));
        }
        tasks
    }

    /// Activating a notification opens its conversation; its buttons mark it
    /// read or answer it without opening it.
    fn notification_action(
        &mut self,
        tag: &str,
        action: NotificationAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((account, conversation, thread)) = caelum_core::parse_notification_tag(tag) else {
            return;
        };
        match action {
            NotificationAction::Decline => self
                .chat
                .update(cx, |chat, cx| chat.notification_declined(thread, cx)),
            NotificationAction::Take => self
                .chat
                .update(cx, |chat, cx| chat.notification_taken(thread, cx)),
            NotificationAction::Mute(muted) => self
                .chat
                .update(cx, |chat, cx| chat.notification_muted(thread, muted, cx)),
            NotificationAction::Open | NotificationAction::Compose | NotificationAction::Answer => {
                self.leave_timeline(window, cx);
                self.open = Default::default();
                self.chat.update(cx, |chat, cx| match action {
                    NotificationAction::Answer => {
                        chat.notification_answered(account, conversation, thread, cx)
                    }
                    _ => chat.notification_opened(account, conversation, thread, cx),
                });
                self.sync_timeline(cx);
                window.activate_window();
                if action == NotificationAction::Compose {
                    self.composer.update(cx, |s, cx| s.focus(window, cx));
                }
            }
            NotificationAction::MarkRead => self.chat.update(cx, |chat, cx| {
                chat.notification_mark_read(account, conversation, thread, cx)
            }),
            NotificationAction::Reply(body) => self.chat.update(cx, |chat, cx| {
                chat.notification_reply(account, conversation, thread, body, cx)
            }),
        }
    }

    /// The list that scrolls the messages, which loads older ones near its
    /// top and notes when it leaves its end.
    fn new_message_list(chat: &Entity<ChatState>, cx: &mut Context<Self>) -> ListState {
        let list = ListState::new(0, ListAlignment::Bottom, px(800.));
        list.set_follow_mode(FollowMode::Tail);
        let weak_chat = chat.downgrade();
        let weak_app = cx.weak_entity();
        list.set_scroll_handler(move |event, _window, cx| {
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
                    if this.messages.away_from_end != away {
                        this.messages.away_from_end = away;
                        if !away {
                            this.messages.missed = 0;
                        }
                        cx.notify();
                    }
                })
                .ok();
        });
        list
    }

    fn follow_composer_input(
        composer: &Entity<TextareaState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(
            composer,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                // gpui-base also reports the Enter that inserted a newline.
                InputEvent::PressEnter { shift: false, .. } if ENTER_SENDS => {
                    // With members to mention showing, Enter picks the first.
                    match this.mention_choices(cx).into_iter().next() {
                        Some(member) => this.pick_mention(member, window, cx),
                        None => this.send(window, cx),
                    }
                }
                InputEvent::Change => this.composer_changed(cx),
                _ => {}
            },
        )
    }

    /// The window went, and Caelum may go on without it: nothing is left to
    /// stop what plays, records or films.
    fn window_closed(&mut self, cx: &mut App) {
        if let Some(audio) = &self.hooks.audio {
            self.media.end(&**audio);
        }
        if self.camera.is_some() {
            self.close_camera();
        }
        let draft = self.composer_target.clone().map(|k| (k, self.written(cx)));
        self.chat.update(cx, |chat, cx| {
            if let Some((key, written)) = draft {
                chat.set_draft(key, &written);
            }
            chat.set_window_active(false, cx);
        });
    }

    fn window_activated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = window.is_window_active();
        // The app may be closed while in the background.
        if !active {
            self.save_draft(cx);
            // On a phone, no longer to be seen either.
            if cfg!(target_os = "android") {
                self.pause_film(cx);
            }
        }
        self.chat
            .update(cx, |chat, cx| chat.set_window_active(active, cx));
        if active {
            self.chat.update(cx, |chat, cx| chat.look_for_camera(cx));
            self.hooks.update_background(&self.chat, cx);
        }
    }

    fn follow_chat(
        chat: &Entity<ChatState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> [Subscription; 3] {
        [
            cx.observe(chat, |this, chat, cx| {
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
            cx.observe_in(chat, window, |this, _, window, cx| {
                this.quiet_for_call(cx);
                this.follow_composer(window, cx);
                this.follow_room_form(window, cx);
                this.follow_page(window, cx);
            }),
            cx.subscribe(chat, |this, _, event: &ChatEvent, cx| {
                this.chat_event(event, cx)
            }),
        ]
    }

    fn chat_event(&mut self, event: &ChatEvent, cx: &mut Context<Self>) {
        match event {
            ChatEvent::TimelineChanged(account, conversation) => {
                let chat = self.chat.read(cx);
                if chat.is_open(account, conversation) {
                    let research = self.open.search_reload
                        && chat.search.is_some()
                        && chat.active_timeline().is_some_and(|t| !t.loading_older);
                    self.sync_timeline(cx);
                    self.seek_message(cx);
                    if research {
                        self.open.search_reload = false;
                        self.submit_search(cx);
                    }
                }
            }
            ChatEvent::PreviewChanged(account, conversation, message_id) => {
                if self.chat.read(cx).is_open(account, conversation) {
                    // The row changes height once the image is in.
                    let (message, _) = caelum_core::file_of(message_id);
                    if self.messages.remeasure(|m| m.id == message) {
                        cx.notify();
                    }
                }
            }
            ChatEvent::LinkPreviewChanged(account, conversation, url) => {
                if self.chat.read(cx).is_open(account, conversation) {
                    self.messages
                        .remeasure(|m| crate::state::message_link(m) == Some(url.as_str()));
                    cx.notify();
                }
            }
            ChatEvent::LoginSucceeded(_) => {
                self.adding_account = false;
                self.sync_timeline(cx);
            }
            // The sign-in form follows these.
            ChatEvent::LoginFailed(_)
            | ChatEvent::ContinueInBrowser(_)
            | ChatEvent::SignInCode(_)
            | ChatEvent::SignInQr(_) => {}
            ChatEvent::Notify(..) | ChatEvent::DismissNotification(..) => {
                self.hooks.clone().follow_notifications(event, cx)
            }
            ChatEvent::Arriving(path, file) => self.media_arriving(path, file, cx),
            ChatEvent::Saved(path) => self.saved(path.clone(), cx),
            ChatEvent::SaveFailed(path) => {
                self.downloads.remove(path);
                self.media_save_failed(path, cx);
            }
            ChatEvent::PushKey(account, key) => {
                if let Some(push) = &self.hooks.push {
                    (push.key)(&account.0, key.as_deref());
                }
            }
        }
    }
}
