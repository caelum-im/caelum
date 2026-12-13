//! Searching the open conversation, in place of its timeline.

use conflux_core::{Conversation, Message};
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use gpui_base::Button;

use super::{ConfluxApp, format_day, format_time};
use crate::icons::Icon;
use crate::state::Search;
use crate::theme::Palette;
use crate::widgets::{ButtonKind, button, icon_button, text_field};

impl ConfluxApp {
    /// Shows the search of the open conversation, its field focused.
    pub(super) fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = None;
        self.emoji = None;
        self.chat.update(cx, |chat, cx| chat.open_search(cx));
        self.search_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn close_search(&mut self, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, cx| chat.close_search(cx));
        cx.notify();
    }

    pub(super) fn submit_search(&mut self, cx: &mut Context<Self>) {
        let query = self.search_input.read(cx).value().to_string();
        self.chat.update(cx, |chat, cx| chat.search(query, cx));
    }

    /// Back to the timeline at a message found, if it is loaded.
    fn show_found(&mut self, message: &Message, cx: &mut Context<Self>) {
        self.close_search(cx);
        let ix = self.shown.iter().position(|m| {
            m.id == message.id || (message.event_id.is_some() && m.event_id == message.event_id)
        });
        match ix {
            Some(ix) => {
                let id = self.shown[ix].id.clone();
                self.timeline.scroll_to_reveal_item(ix);
                if self.selected.as_ref() != Some(&id) {
                    self.toggle_selected(id, cx);
                }
            }
            None => self.chat.update(cx, |chat, cx| {
                chat.set_notice(
                    "That message is further back than the loaded history. Scroll up to load more."
                        .to_owned(),
                    cx,
                )
            }),
        }
    }

    pub(super) fn render_search(
        &self,
        conversation: &Conversation,
        search: &Search,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let hover = palette.accent;
        let results = search
            .messages
            .iter()
            .enumerate()
            .map(|(ix, message)| {
                let tap = message.clone();
                Button::new(("search-result", ix))
                    .accessibility_label(format!("{}: {}", message.sender_name, message.body))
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
                    .on_click(cx.listener(move |this, _, _, cx| this.show_found(&tap, cx)))
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.sender(&message.sender_id))
                                    .child(message.sender_name.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(palette.muted_foreground)
                                    .child(format!(
                                        "{}, {}",
                                        format_day(message.timestamp_ms),
                                        format_time(message.timestamp_ms)
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_sm()
                            .line_clamp(3)
                            .child(message.body.clone()),
                    )
            })
            .collect::<Vec<_>>();
        let searched = !search.query.is_empty() && !search.loading;
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.background)
            .text_color(palette.foreground)
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .flex_none()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(icon_button(
                        "close-search",
                        Icon::ArrowLeft,
                        "Back to the conversation",
                        palette,
                        cx.listener(|this, _, _, cx| this.close_search(cx)),
                    ))
                    .child(div().flex_1().min_w_0().child(text_field(
                        "search-field",
                        format!("Search {}", conversation.name),
                        &self.search_input,
                        palette,
                        window,
                        cx,
                    )))
                    .child(button(
                        "search-submit",
                        "Search",
                        ButtonKind::Primary,
                        palette,
                        cx.listener(|this, _, _, cx| this.submit_search(cx)),
                    )),
            )
            .child(
                div()
                    .id("search-results")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when_some(search.note.clone().filter(|_| searched), |d, note| {
                        d.child(
                            div()
                                .px_3()
                                .py_2()
                                .text_xs()
                                .text_color(palette.muted_foreground)
                                .bg(palette.muted)
                                .child(note),
                        )
                    })
                    .children(results)
                    .when(search.loading, |d| {
                        d.child(
                            div()
                                .p_4()
                                .text_color(palette.muted_foreground)
                                .child("Searching…"),
                        )
                    })
                    .when_some(search.error.clone(), |d, error| {
                        d.child(
                            div()
                                .p_4()
                                .text_color(palette.destructive)
                                .child(format!("The search failed: {error}")),
                        )
                    })
                    .when(
                        searched && search.messages.is_empty() && search.error.is_none(),
                        |d| {
                            d.child(
                                div()
                                    .p_4()
                                    .text_color(palette.muted_foreground)
                                    .child("No messages match."),
                            )
                        },
                    )
                    .when(search.query.is_empty() && !search.loading, |d| {
                        d.child(
                            div()
                                .p_4()
                                .text_sm()
                                .text_color(palette.muted_foreground)
                                .child("Find messages in this conversation by their words."),
                        )
                    }),
            )
            .into_any_element()
    }
}
