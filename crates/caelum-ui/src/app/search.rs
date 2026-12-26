// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Searching the open conversation, in place of its timeline.

use std::ops::Range;
use std::time::Duration;

use crate::theme::space;
use crate::widgets::Button;
use crate::zoom::px;
use caelum_core::{Conversation, Message};
use gpui::{
    AnyElement, Context, Focusable as _, FontWeight, HighlightStyle, InteractiveElement as _,
    IntoElement, ParentElement as _, StatefulInteractiveElement as _, Styled as _, StyledText,
    Window, div, prelude::FluentBuilder as _,
};
use gpui_base::InputBase;
use gpui_base::input::Input;

use super::{CaelumApp, format_day, format_time, local};
use crate::icons::{Icon, icon};
use crate::motion::HoverFadeExt as _;
use crate::state::Search;
use crate::theme::{Palette, Type as _};
use crate::widgets::{
    ButtonKind, avatar_or_image, button, button_inset, empty_state, icon_button, icon_button_in,
    target_size,
};

/// How long after the last keystroke the search runs.
const SEARCH_PAUSE: Duration = Duration::from_millis(350);

/// Where the words of `query` occur in `text`, ignoring case, merged and in
/// order.
pub(super) fn match_ranges(text: &str, query: &str) -> Vec<Range<usize>> {
    let lower = text.to_lowercase();
    // Lowercasing can change byte lengths outside ASCII; only highlight when
    // the offsets still line up.
    if lower.len() != text.len() {
        return Vec::new();
    }
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for word in query.split_whitespace().map(str::to_lowercase) {
        if word.is_empty() {
            continue;
        }
        let mut from = 0;
        while let Some(at) = lower[from..].find(&word) {
            let start = from + at;
            let end = start + word.len();
            if text.is_char_boundary(start) && text.is_char_boundary(end) {
                ranges.push(start..end);
            }
            from = end;
        }
    }
    ranges.sort_by_key(|r| r.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        match merged.last_mut() {
            // Words found next to each other read as one phrase.
            Some(last)
                if range.start <= last.end
                    || text[last.end..range.start].chars().all(char::is_whitespace) =>
            {
                last.end = last.end.max(range.end)
            }
            _ => merged.push(range),
        }
    }
    merged
}

/// How many results the first answer has at most.
const FULL: usize = 50;

/// What is said about how far a search went.
fn reach_note(search: &Search) -> Option<String> {
    if search.whole {
        return Some("Searched the whole conversation.".into());
    }
    let Some(ms) = search.back_to_ms else {
        return if search.further {
            Some("Searching older messages…".into())
        } else {
            search.note.clone()
        };
    };
    let day = local(ms)?.format("%B %-d, %Y");
    Some(if search.further {
        format!("Searching older messages, now at {day}…")
    } else {
        format!("Searched back to {day}.")
    })
}

impl CaelumApp {
    /// Shows the search of the open conversation, its field focused.
    pub(super) fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = None;
        self.open.emoji = None;
        self.chat.update(cx, |chat, cx| chat.open_search(cx));
        self.fields.search.update(cx, |input, cx| {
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
        let query = self.fields.search.read(cx).value().to_string();
        self.chat.update(cx, |chat, cx| chat.search(query, cx));
    }

    /// Searches a moment after the user stops typing.
    pub(super) fn search_typed(&mut self, cx: &mut Context<Self>) {
        self.search_debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_PAUSE).await;
            let _ = this.update(cx, |this, cx| {
                this.search_debounce = None;
                this.submit_search(cx);
            });
        }));
    }

    /// Goes on through older messages. Where the backend does not do that
    /// itself, loads a page of them and searches again.
    fn search_further_back(&mut self, cx: &mut Context<Self>) {
        if self.chat.read(cx).capabilities().searches_further {
            self.chat.update(cx, |chat, cx| chat.search_further(cx));
            return;
        }
        self.open.search_reload = true;
        self.chat.update(cx, |chat, cx| chat.load_older(cx));
        cx.notify();
    }

    /// Back to the timeline at a message found.
    fn show_found(&mut self, message: &Message, cx: &mut Context<Self>) {
        self.close_search(cx);
        self.go_to(message, cx);
    }

    /// Scrolls to a message of the open conversation and marks it, loading
    /// the history back to it first where it is older than what is loaded.
    pub(super) fn go_to(&mut self, message: &Message, cx: &mut Context<Self>) {
        let ix = self.messages.shown.iter().position(|m| {
            m.id == message.id || (message.event_id.is_some() && m.event_id == message.event_id)
        });
        self.open.seeking = None;
        if let Some(ix) = ix {
            self.reveal_row(ix);
        } else {
            let id = message.event_id.as_ref().unwrap_or(&message.id);
            self.open.seeking = Some(id.clone());
            self.chat.update(cx, |chat, cx| {
                chat.error = None;
                chat.set_notice("Loading the messages back to that one…".to_owned(), cx);
            });
            self.seek_message(cx);
        }
        cx.notify();
    }

    fn reveal_row(&mut self, ix: usize) {
        self.open.jumped = Some(self.messages.shown[ix].id.clone());
        self.messages.list.scroll_to_reveal_item(ix);
    }

    /// Goes on towards the message sought, if any: to it once it has
    /// loaded, else loads more until the history ends or fails to load.
    pub(super) fn seek_message(&mut self, cx: &mut Context<Self>) {
        let Some(id) = &self.open.seeking else {
            return;
        };
        // What shows until then may be from before the conversation closed,
        // and goes.
        let timeline = self.chat.read(cx).active_timeline();
        if timeline.is_some_and(|t| t.loading_older) {
            return;
        }
        let ix = self
            .messages
            .shown
            .iter()
            .position(|m| m.id == *id || m.event_id.as_ref() == Some(id));
        if let Some(ix) = ix {
            self.open.seeking = None;
            self.reveal_row(ix);
            cx.notify();
            return;
        }
        let chat = self.chat.read(cx);
        let failed = chat.error.is_some();
        let at_start = chat.active_timeline().is_none_or(|t| t.at_start);
        if failed || at_start {
            self.open.seeking = None;
            if at_start {
                self.chat.update(cx, |chat, cx| {
                    chat.set_notice("That message is no longer there.".to_owned(), cx)
                });
            }
            return;
        }
        // Does nothing while a page is loading.
        self.chat.update(cx, |chat, cx| chat.load_older(cx));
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
        let mark = HighlightStyle {
            background_color: Some(
                palette
                    .primary
                    .opacity(if palette.dark { 0.55 } else { 0.18 }),
            ),
            font_weight: Some(FontWeight::MEDIUM),
            ..Default::default()
        };
        let at_start = self
            .chat
            .read(cx)
            .active_timeline()
            .is_none_or(|t| t.at_start);
        let loading_older = self
            .chat
            .read(cx)
            .active_timeline()
            .is_some_and(|t| t.loading_older);
        let focused = self
            .fields
            .search
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let ring = palette.ring;
        let has_query = !self.fields.search.read(cx).value().trim().is_empty();
        let account = self.chat.read(cx).active();
        let results = search
            .messages
            .iter()
            .enumerate()
            .map(|(ix, message)| {
                let tap = message.clone();
                let text = message.open_text();
                let image = account.and_then(|a| a.avatar_image(message.sender_avatar.as_deref()));
                Button::new(("search-result", ix))
                    .accessibility_label(format!(
                        "{}: {}. Show in the conversation",
                        message.sender_name, text
                    ))
                    .w_full()
                    .flex()
                    .items_start()
                    .justify_start()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(palette.border)
                    .cursor_pointer()
                    .hover_fade(gpui::transparent_black(), hover)
                    .on_click(cx.listener(move |this, _, _, cx| this.show_found(&tap, cx)))
                    .child(avatar_or_image(
                        image,
                        &message.sender_id,
                        &message.sender_name,
                        32.,
                        palette,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .items_end()
                                    .w_full()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .truncate()
                                            .t_small()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(palette.sender(&message.sender_id))
                                            .child(message.sender_name.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .t_meta()
                                            // Its baseline on the name's.
                                            .line_height(px(17.))
                                            .text_color(palette.muted_foreground)
                                            .child(format!(
                                                "{}, {}",
                                                format_day(message.timestamp_ms),
                                                format_time(message.timestamp_ms)
                                            )),
                                    ),
                            )
                            .child(
                                div().w_full().t_small().line_clamp(3).child(
                                    StyledText::new(text.clone()).with_highlights(
                                        match_ranges(&text, &search.query)
                                            .into_iter()
                                            .map(|range| (range, mark)),
                                    ),
                                ),
                            ),
                    )
                    // Choosing a result shows it in the conversation.
                    .child(div().flex_none().self_center().child(icon(
                        Icon::ChevronRight,
                        16.,
                        palette.muted_foreground,
                    )))
            })
            .collect::<Vec<_>>();
        let found = search.messages.len();
        let count = (found > 0 && !search.loading).then(|| {
            div()
                .px_4()
                .pt_3()
                .pb_1()
                .t_meta()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.muted_foreground)
                .child(match found {
                    1 => "1 result".to_owned(),
                    n => format!("{n} results"),
                })
        });
        let goes_on = self.chat.read(cx).capabilities().searches_further;
        let fetching_older = if goes_on {
            search.further
        } else {
            loading_older || self.open.search_reload
        };
        let more = if goes_on {
            // All that is loaded may still match more than was listed.
            !search.whole && (search.back_to_ms.is_some() || !at_start || found >= FULL)
        } else {
            !at_start
        };
        let note = reach_note(search);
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
                    .items_center()
                    .gap_1()
                    .h(px(space::HEADER))
                    .pl(button_inset())
                    // The field ends where what is under it does.
                    .pr(px(space::GUTTER))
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
                    .child(
                        InputBase::new("search-field")
                            .accessibility_label(format!("Search {}", conversation.name))
                            .focused(focused)
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .h(target_size(32.))
                            .px_2()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(palette.input)
                            .bg(palette.background)
                            .text_color(palette.foreground)
                            .t_body()
                            .styles(move |s| s.focused(move |f| f.border_color(ring)))
                            .child(icon(Icon::Search, 16., palette.muted_foreground))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.fields.search))
                                    .child(crate::widgets::touch_handles(
                                        &self.fields.search,
                                        palette,
                                    )),
                            )
                            .when(has_query, |d| {
                                d.child(
                                    icon_button_in(
                                        "search-clear",
                                        Icon::X,
                                        14.,
                                        palette.muted_foreground,
                                        "Clear",
                                        palette,
                                        cx.listener(|this, _, window, cx| {
                                            this.fields.search.update(cx, |input, cx| {
                                                input.set_value("", window, cx);
                                                input.focus(window, cx);
                                            });
                                            this.search_debounce = None;
                                            this.submit_search(cx);
                                        }),
                                    )
                                    // layout: without a fill, in a field that is as high as a finger
                                    .size(target_size(24.)),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .id("search-results")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when_some(note.filter(|_| searched), |d, note| {
                        d.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .px_4()
                                .py_2()
                                .bg(palette.muted)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(200.))
                                        .t_meta()
                                        .text_color(palette.muted_foreground)
                                        .child(note),
                                )
                                .when(more || search.further, |d| {
                                    let stops = search.further;
                                    d.child(
                                        button(
                                            "search-older",
                                            if stops {
                                                "Stop"
                                            } else if fetching_older {
                                                "Loading older messages…"
                                            } else {
                                                "Search older messages"
                                            },
                                            ButtonKind::Secondary,
                                            palette,
                                            cx.listener(move |this, _, _, cx| {
                                                if stops {
                                                    this.chat.update(cx, |chat, cx| {
                                                        chat.stop_searching(cx)
                                                    });
                                                } else {
                                                    this.search_further_back(cx)
                                                }
                                            }),
                                        )
                                        .disabled(fetching_older && !stops)
                                        .colors(palette.background, palette.fill_selected)
                                        .h(target_size(32.)),
                                    )
                                }),
                        )
                    })
                    .children(count)
                    .children(results)
                    .when(search.loading, |d| {
                        d.child(
                            div()
                                .p_4()
                                .t_small()
                                .text_color(palette.muted_foreground)
                                .child("Searching…"),
                        )
                    })
                    .when_some(search.error.clone(), |d, error| {
                        d.child(
                            div()
                                .p_4()
                                .t_small()
                                .text_color(palette.destructive)
                                .child(format!("The search failed: {error}")),
                        )
                    })
                    .when(
                        searched && search.messages.is_empty() && search.error.is_none(),
                        |d| {
                            d.child(div().flex().justify_center().pt_10().child(empty_state(
                                if fetching_older {
                                    Icon::Loader
                                } else {
                                    Icon::SearchX
                                },
                                if search.whole || search.note.is_none() {
                                    "No messages match"
                                } else if search.back_to_ms.is_some() {
                                    "No matches so far"
                                } else if search.note.is_some() {
                                    "No matches in loaded messages"
                                } else {
                                    "No messages match"
                                },
                                if search.note.is_some() && !search.whole {
                                    if fetching_older {
                                        "Looking further back. Matches show here as older \
                                         messages load."
                                            .to_owned()
                                    } else if !more {
                                        format!(
                                            "No results for “{}” in the available history.",
                                            search.query
                                        )
                                    } else {
                                        "Choose “Search older messages” to look further back."
                                            .to_owned()
                                    }
                                } else {
                                    format!(
                                        "No results for “{}” in {}.",
                                        search.query, conversation.name
                                    )
                                },
                                Vec::new(),
                                palette,
                            )))
                        },
                    )
                    .when(search.query.is_empty() && !search.loading, |d| {
                        d.child(div().flex().justify_center().pt_10().child(empty_state(
                            Icon::Search,
                            format!("Search {}", conversation.name),
                            "Results show as you type. Choose one to see it in the conversation.",
                            Vec::new(),
                            palette,
                        )))
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Search, match_ranges, reach_note};

    #[test]
    fn the_note_says_how_far_a_search_went() {
        let mut search = Search {
            note: Some("Loaded ones.".into()),
            ..Search::default()
        };
        assert_eq!(reach_note(&search).unwrap(), "Loaded ones.");
        search.further = true;
        assert_eq!(reach_note(&search).unwrap(), "Searching older messages…");
        search.back_to_ms = Some(1_700_000_000_000);
        assert!(reach_note(&search).unwrap().contains("November 1"));
        search.further = false;
        assert!(
            reach_note(&search)
                .unwrap()
                .starts_with("Searched back to November 1")
        );
        search.whole = true;
        assert_eq!(
            reach_note(&search).unwrap(),
            "Searched the whole conversation."
        );
    }

    #[test]
    fn match_ranges_find_every_word_ignoring_case() {
        assert_eq!(
            match_ranges("Text layout fixes for the layout", "LAYOUT text"),
            vec![0..11, 26..32]
        );
        assert!(match_ranges("nothing here", "absent").is_empty());
        assert!(match_ranges("anything", "  ").is_empty());
    }
}
