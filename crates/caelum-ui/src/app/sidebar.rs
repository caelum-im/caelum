// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The left side of the window: the rail of spaces, and beside it the
//! sidebar with the open space's conversations in sections, and the
//! account panel at its foot.

use std::collections::HashSet;
use std::rc::Rc;

use crate::theme::space;
use crate::zoom::px;
use caelum_core::{Conversation, ConversationId, ConversationKind, NotifyLevel, Space};
use gpui::{
    AnyElement, Context, Focusable as _, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, size,
};
use gpui_base::input::Input;
use gpui_base::{InputBase, v_virtual_list};

use super::{AddBox, CaelumApp, MenuKind, RAIL_WIDTH, SIDEBAR_WIDTH, account_avatar};
use crate::icons::{Icon, icon};
use crate::motion::HoverFadeExt as _;
use crate::state::{Account, Connection, ListFilter};
use crate::theme::{Palette, Type as _};
use crate::widgets::{
    Anchor, Button, avatar_or_image, badge, button_inset, icon_button_in, on_long_press,
    selectable, with_status_dot, with_tooltip,
};
use crate::words::words;

/// The rows of the sidebar's list: a room is a single line, a person a
/// line with their picture and the last message under it.
const ROOM_ROW: f32 = 34.;
const PERSON_ROW: f32 = 46.;
const SECTION_ROW: f32 = 36.;
/// The height of the sidebar's and the chat's headers.
const TILE: f32 = 48.;
/// The rounding of the sidebar's corners against the rail's frame.
const SIDEBAR_RADIUS: f32 = 12.;

/// One row of the sidebar's list.
#[derive(Clone)]
pub(super) enum SidebarRow {
    /// A category label, and what its plus button does.
    Section {
        key: ConversationId,
        label: String,
        add: Option<SectionAdd>,
    },
    /// The label over the rooms of a space inside the open one, which opens
    /// that space's page.
    Space {
        key: ConversationId,
        id: ConversationId,
        name: String,
        /// The spaces between the open one and this one, outermost first.
        within: Vec<String>,
    },
    Conversation(ConversationId),
}

impl SidebarRow {
    fn key(&self) -> &ConversationId {
        match self {
            Self::Section { key, .. } | Self::Space { key, .. } | Self::Conversation(key) => key,
        }
    }
}

/// What the plus beside a section's label offers.
#[derive(Clone, Copy)]
pub(super) enum SectionAdd {
    /// Start a chat with someone.
    Person,
    /// Join or create a group chat.
    Room,
}

/// How much is waiting in a space, for its tile on the rail.
#[derive(Default, Clone, Copy)]
struct Activity {
    unread: bool,
    /// Messages for the user: mentions, and everything in direct chats.
    mentions: u64,
}

impl Activity {
    fn add(&mut self, c: &Conversation) {
        if c.notify == NotifyLevel::Off {
            return;
        }
        self.unread |= c.looks_unread() || c.invite.is_some();
        self.mentions += match c.kind {
            ConversationKind::Direct => c.unread,
            ConversationKind::Group => c.mentions,
        };
        if c.invite.is_some() {
            self.mentions += 1;
        }
    }
}

/// The space at the top that `chosen` is, or is in.
fn top_space<'a>(account: &'a Account, chosen: &ConversationId) -> Option<&'a Space> {
    let tops = || account.spaces.iter().filter(|s| s.level == 0);
    tops()
        .find(|s| &s.id == chosen)
        .or_else(|| tops().find(|s| space_rooms(account, s).contains(chosen)))
}

/// A space somewhere inside the open one.
struct Nested<'a> {
    space: &'a Space,
    /// The spaces between the open one and it, outermost first.
    within: Vec<&'a Space>,
    /// The joined rooms in it that no space inside it holds.
    rooms: HashSet<&'a ConversationId>,
}

/// Every joined space inside `top`, at any depth and once each: each is
/// followed by those inside it.
fn nested_spaces<'a>(account: &'a Account, top: &'a Space) -> Vec<Nested<'a>> {
    let below = space_rooms(account, top);
    let mut seen = HashSet::new();
    // With all that is below each.
    let spaces: Vec<(&Space, HashSet<&ConversationId>)> = account
        .spaces
        .iter()
        .filter(|s| s.level > 0 && below.contains(&s.id) && seen.insert(&s.id))
        .map(|s| (s, s.rooms.iter().filter(|id| **id != s.id).collect()))
        .collect();
    let mut found = Vec::new();
    let all = (0..spaces.len()).collect();
    nest(&spaces, all, &[], &mut HashSet::new(), &mut found);
    found
}

/// Adds the spaces `inside` one, by their place in `spaces`, to `found`.
fn nest<'a>(
    spaces: &[(&'a Space, HashSet<&'a ConversationId>)],
    inside: Vec<usize>,
    within: &[&'a Space],
    placed: &mut HashSet<usize>,
    found: &mut Vec<Nested<'a>>,
) {
    let holds = |outer: usize, inner: usize| spaces[outer].1.contains(&spaces[inner].0.id);
    for &ix in &inside {
        // One that another of them holds comes under that one.
        if inside.iter().any(|&other| holds(other, ix)) || !placed.insert(ix) {
            continue;
        }
        let (space, below) = &spaces[ix];
        let deeper: Vec<usize> = (0..spaces.len())
            .filter(|&inner| holds(ix, inner))
            .collect();
        let rooms = below
            .iter()
            .filter(|room| !deeper.iter().any(|&inner| spaces[inner].1.contains(*room)))
            .copied()
            .collect();
        found.push(Nested {
            space,
            within: within.to_vec(),
            rooms,
        });
        let within: Vec<&Space> = within.iter().copied().chain([*space]).collect();
        nest(spaces, deeper, &within, placed, found);
    }
}

/// The spaces directly inside `top`, once each.
fn inner_spaces<'a>(account: &'a Account, top: &Space) -> Vec<&'a Space> {
    let rooms: HashSet<&ConversationId> = top.rooms.iter().collect();
    let mut seen = HashSet::new();
    account
        .spaces
        .iter()
        .filter(|s| s.level > 0 && rooms.contains(&s.id) && seen.insert(&s.id))
        .collect()
}

/// Every joined room in `top`, its inner spaces' included.
fn space_rooms<'a>(account: &'a Account, top: &'a Space) -> HashSet<&'a ConversationId> {
    let mut rooms: HashSet<&ConversationId> = top.rooms.iter().collect();
    for inner in inner_spaces(account, top) {
        rooms.extend(inner.rooms.iter());
    }
    rooms
}

fn section(label: &str, add: Option<SectionAdd>) -> SidebarRow {
    SidebarRow::Section {
        // Not a conversation: no conversation's ID starts with a control
        // character.
        key: ConversationId(format!("\u{1}section:{label}")),
        label: label.to_owned(),
        add,
    }
}

/// Whether to ask about staying connected while the app is closed: once, and
/// only where nothing else would bring messages then.
pub(super) fn asks_to_stay_connected(state: &crate::BackgroundState) -> bool {
    !state.decided && !state.push
}

impl CaelumApp {
    /// The sidebar's rows: the open space's conversations, or all of them
    /// on Home, narrowed by the filter and the search field, in sections.
    pub(super) fn sidebar_rows(&self, cx: &gpui::App) -> Vec<SidebarRow> {
        let chat = self.chat.read(cx);
        let Some(account) = chat.active() else {
            return Vec::new();
        };
        let query = self
            .fields
            .list_filter
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let filter = &chat.list_filter;
        let shown = |c: &Conversation| {
            (query.is_empty()
                || c.name.to_lowercase().contains(&query)
                || c.id.0.to_lowercase().contains(&query))
                && match filter {
                    ListFilter::All => true,
                    ListFilter::Unread => c.looks_unread() || c.invite.is_some(),
                    ListFilter::Tag(tag) => c.tags.contains(tag),
                    ListFilter::LowPriority => c.low_priority,
                }
        };
        let top = chat.space.as_ref().and_then(|id| top_space(account, id));
        let in_view: Option<HashSet<&ConversationId>> = top.map(|top| space_rooms(account, top));
        // The conversation list keeps its order: most recent first.
        let items: Vec<&Conversation> = account
            .conversations
            .items()
            .iter()
            .filter(|c| in_view.as_ref().is_none_or(|v| v.contains(&c.id)))
            .filter(|c| shown(c))
            .collect();
        let request = |c: &&&Conversation| c.invite.is_some() || c.contact_request;
        let mut rows = Vec::new();
        let push = |rows: &mut Vec<SidebarRow>,
                    label: &str,
                    add: Option<SectionAdd>,
                    list: Vec<&&Conversation>| {
            if list.is_empty() && add.is_none() {
                return;
            }
            rows.push(section(label, add));
            rows.extend(
                list.into_iter()
                    .map(|c| SidebarRow::Conversation(c.id.clone())),
            );
        };
        push(
            &mut rows,
            "Requests",
            None,
            items.iter().filter(request).collect(),
        );
        let settled = || items.iter().filter(|c| !request(c));
        push(
            &mut rows,
            "Favourites",
            None,
            settled().filter(|c| c.favourite).collect(),
        );
        let ordinary = || settled().filter(|c| !c.favourite && !c.low_priority);
        // An empty section keeps its plus button only while nothing
        // narrows the list.
        let unfiltered = query.is_empty() && *filter == ListFilter::All;
        match top {
            None => {
                let people: Vec<_> = ordinary()
                    .filter(|c| c.kind == ConversationKind::Direct)
                    .collect();
                let rooms: Vec<_> = ordinary()
                    .filter(|c| c.kind == ConversationKind::Group)
                    .collect();
                let people_add = (unfiltered || !people.is_empty()).then_some(SectionAdd::Person);
                let rooms_add = (unfiltered || !rooms.is_empty()).then_some(SectionAdd::Room);
                push(&mut rows, "Direct messages", people_add, people);
                push(
                    &mut rows,
                    words(account.protocol).capitals,
                    rooms_add,
                    rooms,
                );
            }
            Some(top) => {
                let direct: HashSet<&ConversationId> = top.rooms.iter().collect();
                let nested = nested_spaces(account, top);
                let elsewhere: HashSet<&ConversationId> = nested
                    .iter()
                    .flat_map(|n| n.rooms.iter().copied())
                    .collect();
                push(
                    &mut rows,
                    "Rooms",
                    None,
                    ordinary()
                        .filter(|c| direct.contains(&c.id) && !elsewhere.contains(&c.id))
                        .collect(),
                );
                let mut listed: HashSet<&ConversationId> = HashSet::new();
                for Nested {
                    space,
                    within,
                    rooms,
                } in nested
                {
                    let before = rows.len();
                    rows.push(SidebarRow::Space {
                        key: ConversationId(format!("\u{1}space:{}", space.id)),
                        id: space.id.clone(),
                        name: space.name.clone(),
                        within: within.iter().map(|s| s.name.clone()).collect(),
                    });
                    rows.extend(
                        ordinary()
                            .filter(|c| rooms.contains(&c.id) && listed.insert(&c.id))
                            .map(|c| SidebarRow::Conversation(c.id.clone())),
                    );
                    // One without rooms to show still opens its page, but
                    // is no match for what narrows the list.
                    if !unfiltered && rows.len() == before + 1 {
                        rows.pop();
                    }
                }
            }
        }
        push(
            &mut rows,
            "Low priority",
            None,
            settled()
                .filter(|c| !c.favourite && c.low_priority)
                .collect(),
        );
        rows
    }

    /// The conversations the list shows, in its order.
    pub(super) fn shown_conversations(&self, cx: &gpui::App) -> Vec<ConversationId> {
        self.sidebar_rows(cx)
            .into_iter()
            .filter_map(|row| match row {
                SidebarRow::Conversation(id) => Some(id),
                SidebarRow::Section { .. } | SidebarRow::Space { .. } => None,
            })
            .collect()
    }

    // ── the rail ──────────────────────────────────────────────────────────

    pub(super) fn render_rail(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let chat = self.chat.read(cx);
        let rail = div()
            .id("rail")
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .gap_2()
            .py_3()
            .w(px(RAIL_WIDTH))
            .h_full()
            .overflow_y_scroll()
            .bg(palette.rail);
        let Some(account) = chat.active() else {
            return rail.into_any_element();
        };
        let top = chat.space.as_ref().and_then(|id| top_space(account, id));
        let tops: Vec<&Space> = account.spaces.iter().filter(|s| s.level == 0).collect();
        // Home's activity is what no space holds.
        let space_rooms: Vec<HashSet<&ConversationId>> =
            tops.iter().map(|s| space_rooms(account, s)).collect();
        let in_spaces: HashSet<&ConversationId> = space_rooms.iter().flatten().copied().collect();
        let mut home = Activity::default();
        for c in account.conversations.items() {
            if !in_spaces.contains(&c.id) {
                home.add(c);
            }
        }
        let mut rail = rail.child(rail_tile(
            "rail-home".into(),
            "Home".into(),
            top.is_none(),
            home,
            icon(
                Icon::MessageCircle,
                22.,
                if top.is_none() {
                    palette.foreground
                } else {
                    palette.muted_foreground
                },
            )
            .into_any_element(),
            palette,
            cx.listener(|this, _, _, cx| {
                this.close_page(cx);
                this.chat.update(cx, |chat, cx| chat.select_space(None, cx));
            }),
        ));
        if !tops.is_empty() {
            rail = rail.child(rail_rule(palette));
        }
        for (space, rooms) in tops.into_iter().zip(space_rooms) {
            let mut activity = Activity::default();
            for c in rooms
                .into_iter()
                .filter_map(|id| account.conversations.get(id))
            {
                activity.add(c);
            }
            let image = account.avatar_image(space.avatar.as_deref());
            let face = match image {
                Some(image) => image
                    .cover(TILE, TILE)
                    .id(gpui::ElementId::Name(
                        format!("space-face-{}", space.id).into(),
                    ))
                    .rounded(px(10.))
                    .into_any_element(),
                None => div()
                    .t_name()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.foreground)
                    .child(space_initials(&space.name))
                    .into_any_element(),
            };
            let id = space.id.clone();
            rail = rail.child(rail_tile(
                format!("rail-space-{}", space.id),
                space.name.clone(),
                top.is_some_and(|t| t.id == space.id),
                activity,
                face,
                palette,
                cx.listener(move |this, _, _, cx| {
                    let id = id.clone();
                    this.close_page(cx);
                    this.chat
                        .update(cx, |chat, cx| chat.select_space(Some(id), cx));
                }),
            ));
        }
        if account.protocol.capabilities().spaces {
            rail = rail.child(rail_rule(palette)).child(rail_action(
                "rail-new-space",
                Icon::Plus,
                "New space",
                palette,
                cx.listener(|this, _, window, cx| this.open_add_box(AddBox::Space, window, cx)),
            ));
        }
        rail.into_any_element()
    }

    // ── the sidebar ───────────────────────────────────────────────────────

    pub(super) fn render_sidebar(
        &self,
        palette: &Palette,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rows = Rc::new(self.sidebar_rows(cx));
        let filtering = !self.fields.list_filter.read(cx).value().trim().is_empty();
        let chat = self.chat.read(cx);
        let Some(account) = chat.active() else {
            return div().into_any_element();
        };
        let protocol = account.protocol;
        let top = chat.space.as_ref().and_then(|id| top_space(account, id));
        let total = rows
            .iter()
            .filter(|r| matches!(r, SidebarRow::Conversation(_)))
            .count();
        let list_filter = self.render_list_filter(account, &chat.list_filter, palette, cx);
        let narrowed = chat.list_filter != ListFilter::All;
        let width = if narrow {
            window.viewport_size().width - px(RAIL_WIDTH)
        } else {
            px(SIDEBAR_WIDTH)
        };
        let sizes = Rc::new(
            rows.iter()
                .map(|row| {
                    let height = match row {
                        SidebarRow::Section { .. } | SidebarRow::Space { .. } => SECTION_ROW,
                        SidebarRow::Conversation(id) => {
                            match account.conversations.get(id).map(|c| c.kind) {
                                Some(ConversationKind::Direct) => PERSON_ROW,
                                _ => ROOM_ROW,
                            }
                        }
                    };
                    size(width, px(height))
                })
                .collect::<Vec<_>>(),
        );
        {
            // Filtering, or switching account or space, lists other rows:
            // that is not a reorder.
            use std::hash::{Hash as _, Hasher as _};
            let mut context = std::collections::hash_map::DefaultHasher::new();
            account.id.hash(&mut context);
            chat.space.hash(&mut context);
            self.fields
                .list_filter
                .read(cx)
                .value()
                .trim()
                .hash(&mut context);
            let keys: Vec<ConversationId> = rows.iter().map(|r| r.key().clone()).collect();
            let heights: Vec<Pixels> = sizes.iter().map(|s| s.height).collect();
            self.reorder.borrow_mut().update(
                &keys,
                &heights,
                context.finish(),
                cx.background_executor().now(),
            );
        }
        let entity = cx.entity();
        // One question at a time, this one first: it can be waved away.
        let background = self.render_background_question(palette, cx);
        let security = match background {
            Some(_) => None,
            None => crate::security::SecurityPanel::banner(&self.security, account, palette, cx),
        };
        let field_ring = palette.ring;
        let filter_focused = self
            .fields
            .list_filter
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let title = match top {
            Some(space) => space.name.clone(),
            None => "Home".to_owned(),
        };

        let new_chat = Anchor::default();
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(space::HEADER))
            .pl_4()
            .pr(button_inset())
            .border_b_1()
            .border_color(palette.border)
            .child(
                selectable("sidebar-title", title)
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .t_title()
                    .text_color(palette.foreground),
            )
            .when_some(top.map(|t| t.id.clone()), |d, space| {
                let on = chat.space_rooms.is_some();
                d.child(
                    icon_button_in(
                        "browse-space",
                        Icon::LayoutGrid,
                        18.,
                        match on {
                            true => palette.foreground,
                            false => palette.muted_foreground,
                        },
                        "All the space's rooms",
                        palette,
                        cx.listener(move |this, _, window, cx| match on {
                            true => this.close_page(cx),
                            false => this.open_space_page(space.clone(), window, cx),
                        }),
                    )
                    .selected(on)
                    .when(on, |button| {
                        button.colors(palette.fill_selected, palette.fill_selected)
                    }),
                )
            })
            .child(
                icon_button_in(
                    "new-chat",
                    Icon::SquarePen,
                    18.,
                    palette.muted_foreground,
                    "New conversation",
                    palette,
                    cx.listener({
                        let anchor = new_chat.clone();
                        move |this, _, _, cx| {
                            this.toggle_menu(MenuKind::NewChat, anchor.bounds(), cx)
                        }
                    }),
                )
                .child(new_chat.mark()),
            );

        let search = (total > 0 || narrowed || filtering).then(|| {
            InputBase::new("list-filter")
                .accessibility_label("Find a conversation")
                .focused(filter_focused)
                .flex()
                .items_center()
                .gap_2()
                .h(crate::widgets::target_size(30.))
                .px_2()
                .rounded(px(6.))
                .border_1()
                .border_color(palette.border)
                .bg(palette.field)
                .text_color(palette.foreground)
                .t_small()
                .styles(move |s| s.focused(move |f| f.border_color(field_ring)))
                .child(icon(Icon::Search, 14., palette.faint))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.fields.list_filter))
                        .child(crate::widgets::touch_handles(
                            &self.fields.list_filter,
                            palette,
                        )),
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
                                this.fields
                                    .list_filter
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                            }),
                        )
                        // layout: without a fill, in a field that is as high as a finger
                        .size(crate::widgets::target_size(22.)),
                    )
                })
        });

        let body = if total == 0 && filtering {
            let query = self.fields.list_filter.read(cx).value().trim().to_owned();
            sidebar_empty(
                Icon::SearchX,
                "No matches".into(),
                format!("No conversation here is called “{query}”."),
                Vec::new(),
                palette,
            )
        } else if total == 0 && narrowed {
            let (glyph, title, text) = match &chat.list_filter {
                ListFilter::Unread => (
                    Icon::CheckCheck,
                    "All read".to_owned(),
                    "No conversation here has unread messages.".to_owned(),
                ),
                ListFilter::LowPriority => (
                    Icon::ChevronsDown,
                    "Nothing in low priority".to_owned(),
                    "Give a conversation low priority from its menu to find it here.".to_owned(),
                ),
                ListFilter::Tag(tag) => (
                    Icon::Tag,
                    format!("Nothing in {tag}"),
                    "Put conversations in this group from their info.".to_owned(),
                ),
                ListFilter::All => (Icon::MessageCircle, String::new(), String::new()),
            };
            sidebar_empty(glyph, title, text, Vec::new(), palette)
        } else if rows.is_empty() && top.is_some() {
            sidebar_empty(
                Icon::LayoutGrid,
                "None of this space's rooms yet".into(),
                "Open the space's rooms from the grid above, and join the ones you want.".into(),
                Vec::new(),
                palette,
            )
        } else if total == 0 && top.is_none() {
            let loading = !matches!(account.connection, Connection::Online);
            let actions = if loading {
                Vec::new()
            } else {
                vec![
                    crate::widgets::button(
                        "empty-start",
                        AddBox::Contact.title(protocol),
                        crate::widgets::ButtonKind::Primary,
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.open_add_box(AddBox::Contact, window, cx)
                        }),
                    )
                    .into_any_element(),
                    crate::widgets::button(
                        "empty-join",
                        AddBox::Room.title(protocol),
                        crate::widgets::ButtonKind::Secondary,
                        palette,
                        cx.listener(|this, _, window, cx| {
                            this.open_add_box(AddBox::Room, window, cx)
                        }),
                    )
                    .into_any_element(),
                ]
            };
            if loading {
                sidebar_empty(
                    Icon::Loader,
                    "Loading conversations".into(),
                    "They show here as the server sends them.".into(),
                    actions,
                    palette,
                )
            } else {
                sidebar_empty(
                    Icon::MessageCircle,
                    "No conversations yet".into(),
                    format!(
                        "Start one with someone, or join a {} by its address.",
                        words(protocol).room
                    ),
                    actions,
                    palette,
                )
            }
        } else {
            let rows = rows.clone();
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
                        .map(|row| {
                            let motion = (!still)
                                .then(|| this.reorder.borrow().motion(row.key(), now))
                                .flatten();
                            match row {
                                SidebarRow::Section { label, add, .. } => {
                                    this.render_section(&label, add, motion, &palette, cx)
                                }
                                SidebarRow::Space {
                                    id, name, within, ..
                                } => this
                                    .render_space_section(id, name, within, motion, &palette, cx),
                                SidebarRow::Conversation(id) => {
                                    this.render_conversation_row(&id, motion, &palette, cx)
                                }
                            }
                        })
                        .collect::<Vec<_>>()
                },
            )
            .flex_1()
            .pb_2()
            .into_any_element()
        };

        let user_id = account.user_id.clone();
        // Nothing in it takes no room.
        let any_tools = search.is_some()
            || list_filter.is_some()
            || security.is_some()
            || background.is_some()
            || self.confirm_sign_out;
        let tools = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_2()
            .px_2()
            .when(any_tools, |d| d.pt_2())
            .children(search)
            .children(list_filter)
            .children(security)
            .children(background)
            .when(self.confirm_sign_out, |d| {
                d.child(self.render_sign_out_confirm(&user_id, palette, cx))
            });

        div()
            .relative()
            .flex()
            .flex_col()
            .h_full()
            .min_w_0()
            .when(narrow, |d| d.flex_1())
            .when(!narrow, |d| d.w(px(SIDEBAR_WIDTH)).flex_none())
            .bg(palette.sidebar)
            // An inset card in the rail's darker frame, rounded on the
            // rail's side.
            .rounded_l(px(SIDEBAR_RADIUS))
            .overflow_hidden()
            .child(header)
            .child(tools)
            .child(body)
            .into_any_element()
    }

    /// Asks whether to stay connected while the app is closed.
    fn render_background_question(
        &self,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        self.chat
            .read(cx)
            .background
            .as_ref()
            .filter(|state| asks_to_stay_connected(state))?;
        let answer = |id: &'static str, label: &'static str, kind, on: bool| {
            crate::widgets::button(
                id,
                label,
                kind,
                palette,
                cx.listener(move |this, _, _, cx| this.hooks.stay_connected(on, &this.chat, cx)),
            )
            .h(crate::widgets::target_size(32.))
            .px_3()
        };
        use crate::widgets::ButtonKind;
        Some(
            div()
                .flex()
                .items_start()
                .gap_3()
                .p_3()
                .rounded(px(10.))
                .bg(palette.brand_wash)
                .child(icon(Icon::Bell, 18., palette.brand).flex_none())
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .w_full()
                                .t_small()
                                .text_color(palette.foreground)
                                .child(format!(
                                    "Stay connected when you close {}? Otherwise you miss new \
                                     messages until you open it again.",
                                    crate::app_name()
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(answer(
                                    "background-stay",
                                    "Stay connected",
                                    ButtonKind::Primary,
                                    true,
                                ))
                                .child(answer(
                                    "background-not",
                                    "Not now",
                                    ButtonKind::Outline,
                                    false,
                                )),
                        ),
                )
                .into_any_element(),
        )
    }

    /// The rail and the sidebar beside it, with the account bar across the
    /// foot of both.
    pub(super) fn render_side(
        &self,
        palette: &Palette,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panel = self
            .chat
            .read(cx)
            .active()
            .map(|account| self.render_account_panel(account, palette, cx));
        div()
            .flex()
            .flex_col()
            .h_full()
            .when(narrow, |d| d.flex_1())
            .when(!narrow, |d| d.flex_none())
            .min_w_0()
            .bg(palette.rail)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_rail(palette, cx))
                    .child(self.render_sidebar(palette, narrow, window, cx)),
            )
            .children(panel)
            .into_any_element()
    }

    /// The box under the sidebar's header that signs out.
    fn render_sign_out_confirm(
        &self,
        user_id: &str,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use crate::widgets::{ButtonKind, button};
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .rounded(px(10.))
            .bg(palette.destructive.opacity(0.1))
            .child(
                div()
                    .t_small()
                    .text_color(palette.foreground)
                    .child(format!(
                        "Sign out of {user_id}? This device forgets the account and its messages."
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button(
                            "sign-out-cancel",
                            "Cancel",
                            ButtonKind::Outline,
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
                                this.messages.clear();
                                this.chat.update(cx, |chat, cx| chat.sign_out(cx));
                            }),
                        )
                        .flex_1(),
                    ),
            )
            .into_any_element()
    }

    /// The foot of the sidebar: who is signed in, and how they are
    /// connected. It opens the account menu, which also switches accounts.
    fn render_account_panel(
        &self,
        account: &Account,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let chat = self.chat.read(cx);
        let (status, dot) = match &account.connection {
            Connection::Connecting => ("Connecting…".to_owned(), palette.warning),
            Connection::Online if account.status.is_empty() => {
                ("Online".to_owned(), palette.success)
            }
            Connection::Online => (account.status.clone(), palette.success),
            Connection::Offline(reason) => (format!("Offline: {reason}"), palette.destructive),
        };
        let offline = matches!(account.connection, Connection::Offline(_));
        let name = account
            .display_name
            .clone()
            .unwrap_or_else(|| account.user_id.clone());
        // Something waits in another account.
        let elsewhere = chat.signed_in().any(|other| {
            other.id != account.id && other.conversations.items().iter().any(|c| c.unread > 0)
        });
        let accounts = chat.signed_in().count();
        let panel = Anchor::default();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(56.))
            .pl_2()
            .pr(button_inset())
            .child(
                Button::new("account-panel")
                    .accessibility_label(format!(
                        "{name}. Account menu{}",
                        if accounts > 1 {
                            " and other accounts"
                        } else {
                            ""
                        }
                    ))
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_1()
                    .min_w_0()
                    .h(px(44.))
                    .px_1()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .hover_fade(gpui::transparent_black(), palette.fill_hover)
                    .on_click(cx.listener({
                        let anchor = panel.clone();
                        move |this, _, _, cx| {
                            this.toggle_menu(MenuKind::Account, anchor.bounds(), cx)
                        }
                    }))
                    .child(panel.mark())
                    .child(
                        div()
                            .relative()
                            .child(with_status_dot(
                                account_avatar(chat, account, 32., palette),
                                32.,
                                Some(dot),
                                palette.rail,
                            ))
                            .when(elsewhere, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        // In one column with the status.
                                        .top(px(-1.))
                                        .right(px(-1.))
                                        .size(px(10.))
                                        .rounded_full()
                                        .border_2()
                                        .border_color(palette.rail)
                                        .bg(palette.foreground),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .t_small()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.foreground)
                                    .child(name),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .t_meta()
                                    .text_color(if offline {
                                        palette.destructive
                                    } else {
                                        palette.muted_foreground
                                    })
                                    .child(status),
                            ),
                    ),
            )
            .child(icon_button_in(
                "open-settings",
                Icon::Settings,
                18.,
                palette.muted_foreground,
                "Settings",
                palette,
                cx.listener(|this, _, window, cx| this.open_settings(window, cx)),
            ))
            .into_any_element()
    }

    /// A category label in the list, with its plus button.
    fn render_section(
        &self,
        label: &str,
        add: Option<SectionAdd>,
        motion: Option<crate::motion::RowMotion>,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let touch = cfg!(target_os = "android");
        div()
            .flex()
            .items_end()
            .gap_1()
            .w_full()
            .h(px(SECTION_ROW))
            .pl_4()
            // The plus ends where the badges and the header's icons do; on
            // touch screens its button is wider.
            .pr(px(if touch { 0. } else { 11. }))
            .pb(px(1.))
            .when_some(motion, |d, motion| {
                d.relative().top(motion.offset).opacity(motion.opacity)
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .t_meta()
                    // As tall as the button, so both center on one line.
                    .line_height(px(20.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.muted_foreground)
                    .child(label.to_owned()),
            )
            .when_some(add, |d, add| {
                let matrix = self.chat.read(cx).capabilities().room_settings;
                let (id, label) = match (add, matrix) {
                    (SectionAdd::Person, true) => ("section-add-person", "Start a chat"),
                    (SectionAdd::Person, false) => ("section-add-person", "Add a contact"),
                    (SectionAdd::Room, true) => ("section-add-room", "Join or create a room"),
                    (SectionAdd::Room, false) => {
                        ("section-add-room", "Join or create a group chat")
                    }
                };
                let anchor = Anchor::default();
                d.child(
                    icon_button_in(
                        id,
                        Icon::Plus,
                        14.,
                        palette.muted_foreground,
                        label,
                        palette,
                        cx.listener({
                            let anchor = anchor.clone();
                            move |this, _, window, cx| match add {
                                SectionAdd::Person => {
                                    this.open_add_box(AddBox::Contact, window, cx)
                                }
                                SectionAdd::Room => {
                                    this.toggle_menu(MenuKind::NewRoom, anchor.bounds(), cx)
                                }
                            }
                        }),
                    )
                    .child(anchor.mark())
                    .rounded(px(4.))
                    .map(|d| {
                        if touch {
                            // The whole row's height, with the plus still
                            // on the label's line.
                            d.w(px(44.)).h(px(SECTION_ROW - 1.)).items_end().pb(px(3.))
                        } else {
                            d.size(px(20.))
                        }
                    }),
                )
            })
            .into_any_element()
    }

    /// The label over the rooms of a space inside the open one: opens that
    /// space's page.
    fn render_space_section(
        &self,
        id: ConversationId,
        name: String,
        within: Vec<String>,
        motion: Option<crate::motion::RowMotion>,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let touch = cfg!(target_os = "android");
        let chat = self.chat.read(cx);
        let open = chat.space_rooms.as_ref().is_some_and(|l| l.space == id);
        let ink = match open {
            true => palette.foreground,
            false => palette.muted_foreground,
        };
        let path = (!within.is_empty()).then(|| format!("{} ›", within.join(" › ")));
        let spoken = match within.last() {
            Some(outer) => format!("{name}, a space in {outer}"),
            None => format!("{name}, a space"),
        };
        let label =
            Button::new(gpui::ElementId::Name(format!("section-{id}").into()))
                .hover_fade(gpui::transparent_black(), palette.fill_hover)
                .accessibility_label(spoken)
                .selected(open)
                .flex()
                .gap_1()
                .min_w_0()
                .px_1()
                .rounded(px(4.))
                .cursor_pointer()
                .t_meta()
                .line_height(px(20.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ink)
                // On touch screens the whole row's height, as a section's plus.
                .map(|d| match touch {
                    true => d.h(px(SECTION_ROW - 1.)).items_end(),
                    false => d.h(px(20.)).items_center(),
                })
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(px(20.))
                        .child(icon(Icon::Layers, 12., palette.faint)),
                )
                // Where both do not fit, the space's own name stays.
                .children(path.map(|path| {
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(palette.faint)
                        .child(path)
                }))
                .child(div().flex_none().max_w_full().truncate().child(name))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_space_page(id.clone(), window, cx)
                }));
        div()
            .flex()
            .items_end()
            .w_full()
            .h(px(SECTION_ROW))
            .px_3()
            .pb(px(1.))
            .when_some(motion, |d, motion| {
                d.relative().top(motion.offset).opacity(motion.opacity)
            })
            .child(label)
            .into_any_element()
    }

    pub(super) fn render_conversation_row(
        &self,
        id: &ConversationId,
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
        let menu_open = self.row_menu_open_for(&conversation.id);
        let id = conversation.id.clone();
        let request = conversation.contact_request || conversation.invite.is_some();
        let muted = conversation.notify == NotifyLevel::Off;
        let live = account.live_shares.iter().any(|s| s.conversation == id);
        // Marked unread reads as unread.
        let unread = conversation.looks_unread() && !muted;
        let person = conversation.kind == ConversationKind::Direct;
        // Messages for the user: mentions, and everything in a direct chat.
        let for_you = if person {
            conversation.unread
        } else {
            conversation.mentions
        };
        let for_you = if muted { 0 } else { for_you };
        let preview = if let Some(invite) = &conversation.invite {
            match (conversation.kind, &invite.inviter) {
                (ConversationKind::Direct, _) => "Wants to chat with you".to_owned(),
                (ConversationKind::Group, Some(inviter)) => format!("{inviter} invited you"),
                (ConversationKind::Group, None) => "You are invited".to_owned(),
            }
        } else if conversation.contact_request {
            "Wants to add you as a contact".to_owned()
        } else {
            conversation
                .last_message
                .as_ref()
                .map(|m| m.replace('\n', " "))
                .unwrap_or_else(|| match &conversation.peer {
                    Some(peer) => peer.user_id.clone(),
                    None if !conversation.id.0.starts_with('!') => conversation.id.0.clone(),
                    None => "No messages yet".into(),
                })
        };
        // Words written here and not sent wait in the composer; the list says
        // so, except for the open conversation, whose composer shows them.
        let draft = (!selected && !request)
            .then(|| {
                chat.draft(&(account.id.clone(), conversation.id.clone(), None))
                    .map(|d| d.trim().replace('\n', " "))
            })
            .flatten()
            .filter(|d| !d.is_empty());
        let name_color = if selected || unread || request {
            palette.foreground
        } else if muted {
            palette.faint
        } else {
            palette.muted_foreground
        };
        let lead: AnyElement = if person {
            with_status_dot(
                avatar_or_image(
                    account.avatar_image(conversation.avatar.as_deref()),
                    &conversation.id.0,
                    &conversation.name,
                    32.,
                    palette,
                ),
                32.,
                conversation.presence.map(|p| palette.presence(p)),
                palette.sidebar,
            )
            .into_any_element()
        } else {
            icon(
                if request {
                    Icon::Inbox
                } else if conversation.encrypted {
                    Icon::LockKeyhole
                } else {
                    Icon::Hash
                },
                18.,
                if selected || unread {
                    palette.muted_foreground
                } else {
                    palette.faint
                },
            )
            .into_any_element()
        };
        let name = div()
            .min_w_0()
            .truncate()
            .t_name()
            .when(unread || selected || request, |d| {
                d.font_weight(FontWeight::MEDIUM)
            })
            .text_color(name_color)
            .child(conversation.name.clone());
        let trailing = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .when(draft.is_some() && !person, |d| {
                d.child(icon(Icon::Pencil, 12., palette.faint))
            })
            .when(conversation.favourite && !person, |d| {
                d.child(icon(Icon::Star, 12., palette.faint))
            })
            .when(muted, |d| d.child(icon(Icon::BellOff, 12., palette.faint)))
            .when(live, |d| d.child(icon(Icon::MapPin, 12., palette.brand)))
            .when(for_you > 0, |d| {
                d.child(badge(
                    for_you.min(999).to_string(),
                    palette.primary,
                    palette.primary_foreground,
                ))
            });
        let label = if request {
            format!("Review request from {}. {preview}", conversation.name)
        } else if for_you > 0 && !person {
            format!("{}, mentioned you", conversation.name)
        } else if unread {
            format!("{}, unread", conversation.name)
        } else {
            conversation.name.clone()
        };
        let height = if person { PERSON_ROW } else { ROOM_ROW };
        let row = Button::new(gpui::ElementId::Name(
            format!("conv-{}", conversation.id).into(),
        ))
        .accessibility_label(label)
        .selected(selected)
        .flex()
        .items_center()
        .gap_2()
        .w_full()
        .h(px(height - 2.))
        .px_2()
        .rounded(px(6.))
        .cursor_pointer()
        .hover_fade(
            match (selected, menu_open) {
                (true, _) => palette.fill_selected,
                // It stays marked while the pointer is in its menu.
                (false, true) => palette.fill_hover,
                (false, false) => gpui::transparent_black(),
            },
            if selected {
                palette.fill_selected
            } else {
                palette.fill_hover
            },
        )
        .on_click(cx.listener({
            let id = id.clone();
            move |this, _, _, cx| this.open_conversation(id.clone(), cx)
        }))
        .child(lead);
        let row =
            if person {
                let second = match draft {
                    Some(draft) => div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .min_w_0()
                        .child(icon(Icon::Pencil, 11., palette.faint))
                        .child(div().min_w_0().truncate().child(draft)),
                    None => div().min_w_0().truncate().child(preview),
                };
                row.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(name)
                        // layout: between two styles, for as much of the message as fits
                        .child(second.text_size(px(12.)).line_height(px(16.)).text_color(
                            if unread {
                                palette.muted_foreground
                            } else {
                                palette.faint
                            },
                        )),
                )
                .child(trailing)
            } else {
                row.child(name.flex_1()).child(trailing)
            };
        div()
            .relative()
            .flex()
            .items_center()
            .w_full()
            .h(px(height))
            .px_2()
            .when_some(motion, |d, motion| {
                d.top(motion.offset).opacity(motion.opacity)
            })
            // Unread: a short bar at the sidebar's edge, as on the rail.
            .when(unread && !selected, |d| {
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(height / 2. - 4.))
                        .w(px(4.))
                        .h(px(8.))
                        .rounded_r(px(4.))
                        .bg(palette.foreground),
                )
            })
            .child(div().flex_1().min_w_0().child(row))
            // One that waits for an answer has nothing to choose yet.
            .when(!request, |d| {
                let app = cx.entity().downgrade();
                d.on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener({
                        let id = id.clone();
                        move |this, event: &gpui::MouseDownEvent, _, cx| {
                            this.open_row_menu(id.clone(), event.position, cx);
                            cx.stop_propagation();
                        }
                    }),
                )
                .child(on_long_press(move |at, _, cx| {
                    app.update(cx, |this, cx| this.open_row_menu(id.clone(), at, cx))
                        .ok();
                }))
            })
            .into_any_element()
    }
}

/// One or two letters for a space without a picture.
fn space_initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split_whitespace()
        .filter(|w| w.chars().next().is_some_and(char::is_alphanumeric))
        .collect();
    let initials: String = match words.as_slice() {
        [] => "?".into(),
        [one] => one.chars().take(2).collect(),
        [first, second, ..] => first
            .chars()
            .take(1)
            .chain(second.chars().take(1))
            .collect(),
    };
    let mut chars = initials.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => initials,
    }
}

/// A tile on the rail, with the bar at the rail's edge that marks the open
/// space, or one with unread messages.
fn rail_tile(
    id: String,
    label: String,
    active: bool,
    activity: Activity,
    face: AnyElement,
    palette: &Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let bar = if active {
        Some((32., palette.brand))
    } else if activity.unread {
        Some((8., palette.foreground))
    } else {
        None
    };
    let accessible = match (activity.mentions, activity.unread) {
        (0, false) => label.clone(),
        (0, true) => format!("{label}, unread"),
        (n, _) => format!("{label}, {n} for you"),
    };
    div()
        .relative()
        .flex()
        .justify_center()
        .w_full()
        .h(px(TILE))
        .flex_none()
        .when_some(bar, |d, (height, color)| {
            d.child(
                div()
                    .absolute()
                    .left_0()
                    .top(px((TILE - height) / 2.))
                    .w(px(4.))
                    .h(px(height))
                    .rounded_r(px(4.))
                    .bg(color),
            )
        })
        .child(with_tooltip(
            Button::new(gpui::ElementId::Name(id.into()))
                .accessibility_label(accessible)
                .selected(active)
                .flex()
                .items_center()
                .justify_center()
                .size(px(TILE))
                .rounded(px(10.))
                .overflow_hidden()
                .cursor_pointer()
                .on_click(on_click)
                .child(face)
                // The bar at the edge marks the open space; the tiles
                // themselves stay alike.
                .hover_fade(palette.background, palette.fill_selected),
            label,
        ))
        .when(activity.mentions > 0, |d| {
            d.child(
                div()
                    .absolute()
                    .bottom(px(-4.))
                    .right(px(8.))
                    .rounded(px(10.))
                    .border_2()
                    .border_color(palette.rail)
                    .child(badge(
                        activity.mentions.min(99).to_string(),
                        palette.primary,
                        palette.primary_foreground,
                    )),
            )
        })
        .into_any_element()
}

/// A tile on the rail that acts rather than opens a space.
fn rail_action(
    id: &'static str,
    glyph: Icon,
    label: &'static str,
    palette: &Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> crate::motion::HoverFade<gpui_base::Button> {
    icon_button_in(
        id,
        glyph,
        20.,
        palette.muted_foreground,
        label,
        palette,
        on_click,
    )
    .size(px(TILE))
    .rounded(px(10.))
    .colors(palette.background, palette.fill_selected)
}

fn rail_rule(palette: &Palette) -> AnyElement {
    div()
        .flex_none()
        .w(px(32.))
        .h(px(2.))
        .rounded(px(1.))
        .bg(palette.border)
        .into_any_element()
}

/// What the sidebar says when it lists nothing.
fn sidebar_empty(
    glyph: Icon,
    title: String,
    text: String,
    actions: Vec<AnyElement>,
    palette: &Palette,
) -> AnyElement {
    div()
        .flex_1()
        .flex()
        .justify_center()
        .pt_10()
        .child(crate::widgets::empty_state(
            glyph, title, text, actions, palette,
        ))
        .into_any_element()
}
