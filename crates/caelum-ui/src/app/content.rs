//! What a message shows beyond its text: a poll to vote in, and what its
//! link points at.

use crate::widgets::Button;
use crate::zoom::px;
use caelum_core::{Message, Poll};
use gpui::{
    AnyElement, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, div,
    prelude::FluentBuilder as _, relative,
};

use super::{CaelumApp, action_chip};
use crate::icons::{Icon, icon};
use crate::motion::HoverFadeExt as _;
use crate::state::{LinkPreview, message_link};
use crate::theme::{Palette, Type as _};

/// The answers a vote for `answer` leaves chosen: only it in a poll of one
/// choice; otherwise the user's choices with it added or taken away, up
/// to as many as the poll allows.
pub(super) fn vote_for(poll: &Poll, answer: &str) -> Vec<String> {
    if poll.max_selections <= 1 {
        return vec![answer.to_owned()];
    }
    let mut chosen: Vec<String> = poll
        .answers
        .iter()
        .filter(|a| a.own)
        .map(|a| a.id.clone())
        .collect();
    match chosen.iter().position(|id| id == answer) {
        Some(ix) => {
            chosen.remove(ix);
        }
        None if chosen.len() < poll.max_selections as usize => chosen.push(answer.to_owned()),
        None => {}
    }
    chosen
}

impl CaelumApp {
    /// A poll in its bubble: the question, the answers to tap, and how the
    /// votes stand once they may show.
    pub(super) fn render_poll(
        &self,
        message: &Message,
        poll: &Poll,
        fg: Hsla,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let results = poll.shows_results();
        let total: usize = poll.answers.iter().map(|a| a.votes).sum::<usize>().max(1);
        let answers =
            poll.answers.iter().enumerate().map(|(ix, answer)| {
                let chosen = answer.own;
                let winner = poll.is_winner(answer);
                let share = answer.votes as f32 / total as f32;
                let id = message.id.clone();
                let votes = vote_for(poll, &answer.id);
                Button::new(gpui::ElementId::Name(
                    format!("poll-{}-{ix}", message.id).into(),
                ))
                .accessibility_label(answer.text.clone())
                .flex()
                .flex_col()
                .items_start()
                .justify_center()
                .min_h(crate::widgets::target_size(30.))
                .text_left()
                .gap_1()
                .w_full()
                .px_3()
                .py_2()
                .rounded(px(8.))
                .border_1()
                .border_color(if chosen {
                    palette.brand
                } else {
                    palette.border
                })
                .hover_fade(
                    if chosen {
                        palette.accent_subtle
                    } else {
                        palette.field
                    },
                    match (poll.ended, chosen) {
                        (true, true) => palette.accent_subtle,
                        (true, false) => palette.field,
                        (false, true) => palette.accent_subtle,
                        (false, false) => palette.fill_selected,
                    },
                )
                .when(!poll.ended, |d| {
                    d.cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.chat
                                .update(cx, |chat, _| chat.vote(id.clone(), votes.clone()));
                            cx.stop_propagation();
                        }))
                })
                .child(
                    div()
                        .flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .child(icon(
                            if chosen {
                                Icon::CircleCheck
                            } else {
                                Icon::Circle
                            },
                            14.,
                            if chosen { palette.brand } else { palette.faint },
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .t_small()
                                .when(winner, |d| d.font_weight(FontWeight::MEDIUM))
                                .child(answer.text.clone()),
                        )
                        .when(results, |d| {
                            d.child(
                                div()
                                    .t_meta()
                                    .text_color(palette.muted_foreground)
                                    .child(answer.votes.to_string()),
                            )
                        }),
                )
                .when(results, |d| {
                    d.child(
                        div()
                            .h(px(4.))
                            .w_full()
                            .rounded_full()
                            .bg(palette.muted)
                            .child(div().h_full().w(relative(share)).rounded_full().bg(
                                if winner {
                                    palette.muted_foreground
                                } else {
                                    palette.border_strong
                                },
                            )),
                    )
                })
            });
        let mut footer = match poll.voters {
            1 => "1 vote".to_owned(),
            n => format!("{n} votes"),
        };
        if poll.ended {
            footer.push_str(" · Ended");
        } else if !results && poll.disclosed {
            footer.push_str(" · Vote to see the results");
        } else if !poll.disclosed {
            footer.push_str(" · Results show when it ends");
        }
        if poll.max_selections > 1 {
            footer = format!("Choose up to {} · {footer}", poll.max_selections);
        }
        let id = message.id.clone();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .min_w(px(220.))
            .w_full()
            .max_w(px(420.))
            .my_1()
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .w_full()
                    .child(div().pt(px(3.)).child(icon(Icon::ChartBar, 14., fg)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .t_body()
                            .font_weight(FontWeight::MEDIUM)
                            .child(poll.question.clone()),
                    ),
            )
            .children(answers)
            .child(
                div()
                    .t_meta()
                    .opacity(if message.own { 0.94 } else { 0.75 })
                    .child(footer),
            )
            .when(message.own && !poll.ended, |d| {
                let change =
                    poll.can_change() && message.state != caelum_core::MessageState::Sending;
                let changed = message.clone();
                d.child(
                    // The label under the votes, not the chip's edge.
                    div()
                        .flex()
                        .ml(px(-8.))
                        .when(change, |d| {
                            d.child(
                                action_chip(
                                    format!("change-poll-{}", message.id),
                                    "Change",
                                    None,
                                    palette,
                                )
                                .h(crate::widgets::target_size(28.))
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.change_poll(&changed, window, cx);
                                        cx.stop_propagation();
                                    },
                                )),
                            )
                        })
                        .child(
                            action_chip(
                                format!("end-poll-{}", message.id),
                                "End poll",
                                None,
                                palette,
                            )
                            .h(crate::widgets::target_size(28.))
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.chat.update(cx, |chat, _| chat.end_poll(id.clone()));
                                    cx.stop_propagation();
                                },
                            )),
                        ),
                )
            })
            .into_any_element()
    }

    /// What the message's link points at, under its text: a card once
    /// loaded, or an offer to load it where that is the user's choice.
    pub(super) fn render_link_preview(
        &self,
        message: &Message,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let url = message_link(message)?.to_owned();
        let preview = self.chat.read(cx).link_preview(&url)?.clone();
        match preview {
            LinkPreview::Ready {
                url,
                title,
                description,
                site,
                image,
            } => {
                let open = url.clone();
                let has_text = title.is_some() || description.is_some();
                let text = div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .flex_1()
                    .min_w_0()
                    .when_some(site, |d, site| {
                        d.child(div().t_meta().opacity(0.75).truncate().child(site))
                    })
                    .when_some(title, |d, title| {
                        d.child(
                            div()
                                .t_name()
                                .font_weight(FontWeight::MEDIUM)
                                .line_clamp(2)
                                .child(title),
                        )
                    })
                    .when_some(description, |d, description| {
                        d.child(
                            div()
                                .t_small()
                                .opacity(0.85)
                                .line_clamp(3)
                                .child(description),
                        )
                    });
                // With words to read, the picture is a thumbnail beside them,
                // so a one-line message does not grow a poster; alone, it is
                // the preview and shows larger.
                let picture = image.map(|image| {
                    let (w, h) = if has_text { (72., 72.) } else { (240., 126.) };
                    image
                        .cover(w, h)
                        .id("link-image")
                        .flex_none()
                        .rounded(px(8.))
                });
                Some(
                    div()
                        .id(gpui::ElementId::Name(format!("link-{}", message.id).into()))
                        .flex()
                        .gap_3()
                        .my_1()
                        .max_w(px(420.))
                        .p_3()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.field)
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.hooks.open_url(&open, cx);
                            cx.stop_propagation();
                        }))
                        .when(has_text, |d| d.child(text))
                        .children(picture)
                        .into_any_element(),
                )
            }
            LinkPreview::AskFirst => {
                let host = url
                    .split_once("://")
                    .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(rest))
                    .unwrap_or(&url)
                    .to_owned();
                Some(
                    div()
                        .flex()
                        .my_1()
                        .child(
                            Button::new(gpui::ElementId::Name(
                                format!("ask-link-{}", message.id).into(),
                            ))
                            .accessibility_label(format!("Show a preview of {host}"))
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .h(crate::widgets::target_size(26.))
                            .rounded(px(6.))
                            .t_small()
                            .text_color(palette.foreground)
                            .cursor_pointer()
                            .hover_fade(palette.muted, palette.fill_selected)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.chat
                                    .update(cx, |chat, _| chat.show_link_preview(url.clone()));
                                cx.stop_propagation();
                            }))
                            .child(icon(Icon::Link, 12., palette.foreground))
                            .child(format!("Preview {host}")),
                        )
                        .into_any_element(),
                )
            }
            LinkPreview::Loading | LinkPreview::None => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use caelum_core::PollAnswer;

    use super::*;

    fn poll(max: u32, own: &[&str]) -> Poll {
        Poll {
            question: "Lunch?".into(),
            answers: ["a", "b", "c"]
                .into_iter()
                .map(|id| PollAnswer {
                    id: id.into(),
                    text: id.into(),
                    votes: 0,
                    own: own.contains(&id),
                })
                .collect(),
            max_selections: max,
            disclosed: true,
            ended: false,
            voters: 0,
        }
    }

    #[test]
    fn votes_replace_or_toggle_choices() {
        assert_eq!(vote_for(&poll(1, &["a"]), "b"), ["b"]);
        assert_eq!(vote_for(&poll(2, &["a"]), "b"), ["a", "b"]);
        assert_eq!(vote_for(&poll(2, &["a", "b"]), "a"), ["b"]);
        // No more than the poll allows.
        assert_eq!(vote_for(&poll(2, &["a", "b"]), "c"), ["a", "b"]);
    }
}
