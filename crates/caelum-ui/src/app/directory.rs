//! A server's public rooms in the sidebar: a Matrix homeserver's room
//! directory or an XMPP group chat service's rooms, to find by name or
//! topic, on the account's server or another, and join.

use crate::zoom::px;
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};

use super::CaelumApp;
use crate::icons::{Icon, icon};
use crate::motion::HoverFadeExt as _;
use crate::state::{Account, Directory};
use crate::theme::{Palette, Type as _};
use crate::widgets::{
    ButtonKind, avatar_or_image, button, button_inset, icon_button, target_size, text_field,
};

impl CaelumApp {
    /// Opens the directory of the account's own server.
    pub(super) fn open_directory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_box = None;
        let server = self
            .chat
            .read(cx)
            .active()
            .map(|a| a.server().to_owned())
            .unwrap_or_default();
        for input in [&self.rooms.directory_query, &self.rooms.directory_server] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.rooms.directory_server.update(cx, |input, cx| {
            input.set_placeholder(server.clone(), window, cx);
        });
        self.rooms
            .directory_query
            .update(cx, |input, cx| input.focus(window, cx));
        self.chat.update(cx, |chat, cx| {
            chat.browse_directory(None, String::new(), cx)
        });
    }

    pub(super) fn render_directory(
        &self,
        account: &Account,
        directory: &Directory,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let hover = palette.accent;
        let previews = account.protocol.capabilities().room_previews;
        let rows = directory
            .rooms
            .iter()
            .enumerate()
            .map(|(ix, room)| {
                let id = room.id.clone();
                // Its address joins through any server that knows it; its
                // ID through the directory's server.
                let target = room.alias.clone().unwrap_or_else(|| room.id.0.clone());
                // Joined since the directory was listed counts too.
                let joined = room.joined
                    || account
                        .conversations
                        .get(&room.id)
                        .is_some_and(|c| c.invite.is_none());
                let members = match room.members {
                    1 => "1 member".to_owned(),
                    n => format!("{n} members"),
                };
                let detail = [room.alias.clone(), Some(members), room.topic.clone()]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" · ");
                div()
                    .id(("directory-room", ix))
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_2()
                    // One height, with a button to join or without.
                    .min_h(target_size(36.) + px(17.))
                    .border_b_1()
                    .border_color(palette.border)
                    .hover_fade(
                        gpui::transparent_black(),
                        if joined || previews {
                            hover
                        } else {
                            gpui::transparent_black()
                        },
                    )
                    .when(joined, |d| {
                        let id = id.clone();
                        d.cursor_pointer().on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.open_conversation(id.clone(), cx)
                            }),
                        )
                    })
                    .when(!joined && previews, |d| {
                        let target = target.clone();
                        d.cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let target = target.clone();
                                this.chat.update(cx, |chat, cx| chat.look_at(target, cx));
                            }))
                    })
                    .child(avatar_or_image(
                        account.avatar_image(room.avatar.as_deref()),
                        &room.id.0,
                        &room.name,
                        36.,
                        palette,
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
                                            .truncate()
                                            .t_name()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(room.name.clone()),
                                    )
                                    .when(room.space, |d| {
                                        d.child(icon(Icon::Layers, 12., palette.muted_foreground))
                                    }),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .text_color(palette.muted_foreground)
                                    .child(detail),
                            ),
                    )
                    .child(if joined {
                        div()
                            .flex_none()
                            .t_meta()
                            .text_color(palette.muted_foreground)
                            .child("Joined")
                            .into_any_element()
                    } else {
                        button(
                            gpui::ElementId::Name(format!("directory-join-{}", room.id).into()),
                            "Join",
                            ButtonKind::Secondary,
                            palette,
                            cx.listener(move |this, _, _, cx| {
                                let target = target.clone();
                                this.chat.update(cx, |chat, _| chat.join(target));
                            }),
                        )
                        .flex_none()
                        .into_any_element()
                    })
            })
            .collect::<Vec<_>>();
        let whose = directory
            .server
            .clone()
            .unwrap_or_else(|| account.server().to_owned());
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .pl(button_inset(8.))
                    .pr_4()
                    .py_1()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(icon_button(
                        "close-directory",
                        Icon::ArrowLeft,
                        "Back to the conversations",
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.chat.update(cx, |chat, cx| chat.close_directory(cx));
                        }),
                    ))
                    .child(
                        div()
                            .flex_1()
                            // Over the rooms' names, past their pictures.
                            .pl(px(64.) - button_inset(8.) - target_size(32.))
                            .truncate()
                            .t_name()
                            .font_weight(FontWeight::MEDIUM)
                            .child(format!("Public rooms on {whose}")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(text_field(
                        "directory-query",
                        "Name or topic",
                        &self.rooms.directory_query,
                        palette,
                        window,
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(text_field(
                                "directory-server",
                                "Server",
                                &self.rooms.directory_server,
                                palette,
                                window,
                                cx,
                            )))
                            .child(button(
                                "directory-search",
                                "Search",
                                ButtonKind::Primary,
                                palette,
                                cx.listener(|this, _, _, cx| this.search_directory(cx)),
                            )),
                    ),
            )
            .child(
                div()
                    .id("directory-rooms")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows)
                    .when(directory.loading, |d| {
                        d.child(
                            div()
                                .p_4()
                                .t_small()
                                .text_color(palette.muted_foreground)
                                .child("Loading rooms…"),
                        )
                    })
                    .when_some(directory.error.clone(), |d, error| {
                        d.child(
                            div()
                                .p_4()
                                .t_small()
                                .text_color(palette.destructive)
                                .child(format!("Couldn’t load the rooms: {error}")),
                        )
                    })
                    .when(
                        directory.rooms.is_empty()
                            && !directory.loading
                            && directory.error.is_none(),
                        |d| {
                            d.child(
                                div()
                                    .p_4()
                                    .t_small()
                                    .text_color(palette.muted_foreground)
                                    .child(if directory.query.is_empty() {
                                        "This server lists no public rooms."
                                    } else {
                                        "No public room matches."
                                    }),
                            )
                        },
                    )
                    .when(directory.more && !directory.loading, |d| {
                        d.child(div().px_4().py_3().child(button(
                            "more-directory",
                            "Load more rooms",
                            ButtonKind::Secondary,
                            palette,
                            cx.listener(|this, _, _, cx| {
                                this.chat.update(cx, |chat, cx| chat.more_directory(cx));
                            }),
                        )))
                    }),
            )
            .into_any_element()
    }
}
