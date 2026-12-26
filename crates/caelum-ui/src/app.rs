// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The root view: account rail, conversation list, timeline and composer,
//! laid out in three panes on wide windows and as a stack on phones.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use crate::layout::{Edge as _, reach};
use crate::theme::space;
use crate::widgets::Button;
use crate::zoom::{self, px};
use caelum_core::{AccountId, ConversationKind};
use chrono::{Datelike as _, Local, TimeZone as _};
use gpui::{
    AnyElement, Bounds, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    KeyBinding, ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _,
};
use gpui_base::input::TextareaState;

use crate::PlatformHooks;
use crate::about::AboutPanel;
use crate::icons::{Icon, icon};
use crate::login::LoginView;
use crate::motion::HoverFadeExt as _;
use crate::security::SecurityPanel;
use crate::settings::SettingsPanel;
use crate::state::ChatState;
use crate::theme::{Palette, Type as _};
use crate::widgets::{avatar_or_image, selectable, target_size};

gpui::actions!(
    caelum,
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
    let context = Some("CaelumApp");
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
#[derive(Clone, Copy, Debug, PartialEq)]
enum MenuKind {
    /// The accounts, and what is done with the one in use.
    Account,
    /// Ways to start a conversation.
    NewChat,
    /// Ways to get into a group chat.
    NewRoom,
    /// A conversation's actions, for [`CaelumApp::menu_row`].
    Row,
    /// What of that conversation notifies the user.
    RowNotify,
    /// Whether to leave that one.
    RowLeave,
    /// The kinds of call to the open conversation.
    Call,
    /// The open conversation's actions.
    Room,
    /// A message's actions, for [`CaelumApp::selected`].
    Message,
    /// What the composer can send besides text.
    Attach,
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
pub(crate) const WIDE_LAYOUT: f32 = 720.;
const RAIL_WIDTH: f32 = 72.;
const SIDEBAR_WIDTH: f32 = 240.;
/// How wide the panel beside a conversation is, whichever tab it shows.
const SIDE_WIDTH: f32 = 300.;
/// Windows narrower than this leave out the member list beside a room until
/// it is asked for.
const MEMBERS_LAYOUT: f32 = 1100.;
/// Whether Enter sends in the composer. Phones follow the mobile convention:
/// Enter starts a new line and the Send button sends.
const ENTER_SENDS: bool = !cfg!(target_os = "android");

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

/// After this long without a keystroke the user counts as no longer typing.
const TYPING_IDLE: Duration = Duration::from_secs(5);

/// A change made from a conversation's details panel.
#[derive(Clone, Copy, PartialEq)]
enum Detail {
    Name,
    Nickname,
    Topic,
    Invite,
}

mod add;
mod call;
mod camera;
mod composer;
mod content;
mod conversation;
#[cfg(any(test, feature = "demo"))]
mod demo;
mod directory;
mod emoji;
mod encryption;
mod files;
mod header;
mod info;
#[cfg(test)]
mod layout_tests;
mod location;
mod media;
mod message;
mod message_menu;
mod messages;
mod navigation;
mod open;
mod overlays;
mod packs;
mod page;
mod panes;
mod poll;
mod preview;
mod room_form;
mod room_settings;
mod rooms;
mod row_menu;
mod search;
mod setup;
mod sidebar;
mod spaces;
#[cfg(test)]
mod tests;
mod video;
mod viewer;

use add::AddBox;
use open::{OpenConversation, Panel, SideTab};

/// The main window.
pub struct CaelumApp {
    chat: Entity<ChatState>,
    panes: panes::Panes,
    hooks: PlatformHooks,
    back_enabled: bool,
    login: Entity<LoginView>,
    security: Entity<SecurityPanel>,
    /// A Matrix account's settings.
    settings: Entity<SettingsPanel>,
    about: Entity<AboutPanel>,
    /// Managing rooms: their details' fields and dialogs.
    rooms: rooms::RoomUi,
    fields: setup::Fields,
    picker: emoji::EmojiPicker,
    switcher: overlays::Switcher,
    /// The messages being shown.
    messages: messages::MessageList,
    /// What belongs to the conversation being shown.
    open: OpenConversation,
    adding_account: bool,
    composer: Entity<TextareaState>,
    /// The new group chat or space is private: members only, and a group
    /// chat encrypted.
    create_private: bool,
    /// The new group chat goes in the space whose rooms the list shows.
    create_in_space: bool,
    /// The dialog that joins a room, adds a contact or creates either.
    add_box: Option<AddBox>,
    confirm_sign_out: bool,
    /// The message whose menu (react, reply, edit, delete) is open, or was
    /// last open: it stays while the menu fades away.
    selected: Option<String>,
    /// The conversation in the list whose menu is open, or was.
    menu_row: Option<caelum_core::ConversationId>,
    /// Keeps the focused field of the side panel's tabs, and of the room's
    /// settings, above the keyboard.
    info_keep: crate::widgets::KeepInView,
    members_keep: crate::widgets::KeepInView,
    settings_keep: crate::widgets::KeepInView,
    /// What the composer held before the edit began, to bring back after.
    editing_draft: Option<String>,
    /// The conversation or thread the composer's text belongs to.
    composer_target: Option<crate::drafts::DraftKey>,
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
    /// The call the user is in.
    call: Entity<call::CallView>,
    /// The camera while it looks for a QR code.
    camera: Option<camera::CameraLayer>,
    /// The member list beside a group chat is showing, on wide windows.
    show_members: bool,
    /// Whether the platform was last asked to keep the app connected in
    /// the background.
    kept_alive: Option<bool>,
    compact: bool,
    /// The zoom factor the timeline was last measured at.
    zoom: f32,
    /// The menu last open, shown while it fades away.
    menu_last: Option<(MenuKind, Bounds<Pixels>)>,
    /// When the phone list came back from a conversation, to slide it in.
    list_returned: Option<web_time::Instant>,
    /// Whether the last frame showed a conversation or a page over that
    /// list.
    list_covered: bool,
    /// Searches a moment after the user stops typing.
    search_debounce: Option<Task<()>>,
    /// Receives key bindings when nothing inside has focus.
    focus: FocusHandle,
    /// The conversation list's last order, so rows can move to new places.
    reorder: std::cell::RefCell<crate::motion::Reorder<caelum_core::ConversationId>>,
    _subscriptions: Vec<Subscription>,
    _tasks: Vec<Task<()>>,
}

impl CaelumApp {
    /// Shows the messages the active timeline has now.
    fn sync_timeline(&mut self, cx: &mut Context<Self>) {
        let messages = self
            .chat
            .read(cx)
            .active_timeline()
            .map(|t| t.messages().to_vec())
            .unwrap_or_default();
        self.messages.sync(messages, cx.background_executor().now());
        cx.notify();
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

    /// Asks whether to leave the open room: under its header or, where its
    /// details are open, at their foot.
    fn ask_to_leave(&mut self) {
        self.open.confirm_leave = true;
        if self.open.show_details && self.open.tab == SideTab::Info {
            self.info_keep.handle.scroll_to_bottom();
        }
    }

    /// Opens or closes the open conversation's details.
    fn toggle_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.open.show_details && self.open.tab == SideTab::Info {
            true => {
                self.open.show_details = false;
                cx.notify();
            }
            false => self.open_side(SideTab::Info, window, cx),
        }
    }

    /// Shows a tab of the side panel.
    fn open_side(&mut self, tab: SideTab, window: &mut Window, cx: &mut Context<Self>) {
        self.open.show_details = true;
        self.open.tab = tab;
        self.open.confirm_remove = false;
        self.open.confirm_leave = false;
        self.open.confirm = None;
        self.open.member = None;
        self.open.panel = None;
        self.open.emoji = None;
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
        self.fill_details(window, cx);
        cx.notify();
    }

    /// Closes the side panel, with the member list that would take its
    /// place in a window with room for it.
    fn close_side(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.open.show_details = false;
        let width = zoom::viewport_width(window);
        if self.side_shown(width, cx).is_some() {
            self.show_members = false;
        }
        cx.notify();
    }

    /// Which tab of the side panel shows, in a window `width` wide: the one
    /// asked for, else the members of a group chat where there is room.
    fn side_shown(&self, width: f32, cx: &gpui::App) -> Option<SideTab> {
        let chat = self.chat.read(cx);
        let conversation = chat
            .active()
            .zip(chat.active_conversation.as_ref())
            .and_then(|(account, id)| account.conversations.get(id))
            .filter(|c| !c.pending())?;
        let group = conversation.kind == ConversationKind::Group;
        if self.open.show_details {
            return Some(match group {
                true => self.open.tab,
                false => SideTab::Info,
            });
        }
        let room = width >= MEMBERS_LAYOUT && self.show_members;
        (group && room && chat.thread.is_none()).then_some(SideTab::Members)
    }

    /// Fills the fields of the details and the settings with what the open
    /// conversation has now.
    fn fill_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        self.fields
            .rename
            .update(cx, |s, cx| s.set_value(name, window, cx));
        self.fields
            .nick
            .update(cx, |s, cx| s.set_value(nickname, window, cx));
        self.fields
            .topic
            .update(cx, |s, cx| s.set_value(topic, window, cx));
        self.fields.invite.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.set_placeholder(hint, window, cx);
        });
    }

    /// Sends one change from the details panel.
    fn submit_detail(&mut self, detail: Detail, window: &mut Window, cx: &mut Context<Self>) {
        let input = match detail {
            Detail::Name => &self.fields.rename,
            Detail::Nickname => &self.fields.nick,
            Detail::Topic => &self.fields.topic,
            Detail::Invite => &self.fields.invite,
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
        self.open.menu = match self.open.menu {
            Some((open, _)) if open == kind => None,
            _ => Some((kind, at)),
        };
        cx.notify();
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
                        .px(px(space::GUTTER))
                        .py_2()
                        .rounded(px(10.))
                        .bg(background)
                        .text_color(foreground)
                        .t_body()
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
                                // layout: without a fill, and `my` gives the room back
                                .size(target_size(24.))
                                .my(-reach(24.))
                                .icon_flush(target_size(24.), 16.)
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

impl Render for CaelumApp {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.panes.window.clone())
    }
}

impl CaelumApp {
    /// Everything in the window, in the pane that holds the others.
    fn render_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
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
        if self.open.emoji.is_some() {
            let width = zoom::viewport_width(window) - insets.left - insets.right;
            let pane = if narrow {
                width
            } else {
                width
                    - RAIL_WIDTH
                    - SIDEBAR_WIDTH
                    - match self.side_shown(zoom::viewport_width(window), cx) {
                        Some(_) => SIDE_WIDTH,
                        None => 0.,
                    }
            };
            self.fit_emoji(pane, cx);
        }
        let compact = !narrow && self.chat.read(cx).compact();
        if self.compact != compact || self.zoom != zoom::factor() {
            self.compact = compact;
            self.zoom = zoom::factor();
            self.messages.list.remeasure();
        }
        let chat = self.chat.read(cx);
        let has_accounts = chat.signed_in().next().is_some();
        // A conversation, or a page of rooms in its place.
        let pane_open = chat.active_conversation.is_some() || chat.page_open();
        let covered = narrow && pane_open;
        if narrow && !pane_open && self.list_covered {
            self.list_returned = Some(cx.background_executor().now());
        }
        self.list_covered = covered;

        let call = self.place_call(narrow, cx);
        let signing_in = !has_accounts || self.adding_account;
        // On a phone the conversation list runs under the status and
        // navigation bars; there they continue the rail, its darkest part.
        let window_bg = if narrow && !signing_in && !pane_open {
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
            if pane_open {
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
                let list = div().flex().size_full().child(self.panes.side(true));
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
                .child(self.panes.side(false))
                .child(self.render_chat(&palette, false, window, cx))
                .into_any_element()
        };

        let call_bar =
            (call == Some(call::Place::Bar)).then(|| self.render_call_bar().into_any_element());
        let playing = self.render_playing(&palette, cx);
        let content = if call_bar.is_some() || playing.is_some() {
            div()
                .flex()
                .flex_col()
                .size_full()
                .children(call_bar)
                .children(playing)
                .child(div().flex_1().min_h_0().child(content))
                .into_any_element()
        } else {
            content
        };

        let menu_shown = crate::motion::presence(
            "menu",
            self.open.menu.is_some(),
            Duration::from_millis(160),
            window,
            cx,
        );
        if self.open.menu.is_some() {
            self.menu_last = self.open.menu;
        }
        let menu =
            menu_shown.and_then(|shown| self.render_menu(&palette, narrow, shown, window, cx));
        if menu_shown.is_none() {
            self.menu_last = None;
        }
        let switcher_shown = crate::motion::presence(
            "switcher",
            self.switcher.shown,
            Duration::from_millis(180),
            window,
            cx,
        );
        let switcher =
            switcher_shown.and_then(|shown| self.render_switcher(&palette, shown, window, cx));
        let settings_shown = crate::motion::presence(
            "room-settings",
            self.open.show_settings,
            Duration::from_millis(180),
            window,
            cx,
        );
        let room_settings =
            settings_shown.and_then(|shown| self.render_room_settings(shown, &palette, window, cx));
        let viewer = self.render_viewer(&palette, narrow, window, cx);
        let ui_font = gpui_base::Theme::global(cx).tokens.typography.sans.clone();
        div()
            .id("caelum")
            .key_context("CaelumApp")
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
                d.child(self.settings.clone())
                    .child(self.security.clone())
                    .children(room_settings)
                    .children(self.render_report_dialog(&palette, window, cx))
                    .children(self.render_room_form(&palette, window, cx))
                    .children(self.render_room_preview(&palette, cx))
                    .children(self.render_add_box(&palette, window, cx))
            })
            .child(self.about.clone())
            .children(viewer)
            .children(menu)
            .children(switcher)
            .children(self.render_camera(&palette, cx))
            .when(call == Some(call::Place::Full), |d| {
                d.child(self.render_call_full())
            })
            .children(self.render_ringing(&palette, insets, cx))
            .children(self.render_error(&palette, insets, cx))
            .into_any_element()
    }
}

pub(crate) fn action_chip(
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
        .px(px(space::CHIP_PADDING))
        .tap_height(space::CHIP)
        .rounded(px(6.))
        .t_small()
        .text_color(palette.foreground)
        .cursor_pointer()
        .children(leading)
        .child(label)
}

/// An [`action_chip`] that is chosen or not: filled when `on` and outlined
/// when not, so that its edge shows and lines up either way.
pub(crate) fn choice_chip(
    id: String,
    label: impl Into<SharedString>,
    leading: Option<gpui::Svg>,
    on: bool,
    palette: &Palette,
) -> crate::motion::HoverFade<gpui_base::Button> {
    let chip = action_chip(id, label, leading, palette)
        .selected(on)
        .border_1();
    if on {
        chip.border_color(palette.primary)
            .colors(palette.primary, palette.primary_hover)
            .press(palette.primary_pressed)
            .text_color(palette.primary_foreground)
    } else {
        chip.border_color(palette.border)
    }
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
