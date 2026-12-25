//! Writing a poll, or changing one, in place of the composer.

use caelum_core::{Message, NewPoll};
use gpui::{
    Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_base::input::InputState;

use super::setup::{new_field, on_enter};
use super::{CaelumApp, action_chip};
use crate::icons::Icon;
use crate::ime::Field;
use crate::theme::{Palette, Type as _};
use crate::widgets::{ButtonKind, button, icon_button_in, text_field_with};
use crate::zoom::px;

/// How many answers a new poll starts with, the fewest it can have.
const FEWEST_ANSWERS: usize = 2;

/// A poll being written.
pub(super) struct PollDraft {
    pub question: Entity<InputState>,
    pub answers: Vec<Entity<InputState>>,
    /// People may choose several answers.
    several: bool,
    /// The votes show only once the poll ended.
    hidden: bool,
    /// The message with the poll this changes, if it is not a new one.
    changes: Option<String>,
    /// How many answers that one lets people choose, if fewer than all.
    most: Option<u32>,
    subscriptions: Vec<Subscription>,
}

impl PollDraft {
    fn new(app: &CaelumApp, window: &mut Window, cx: &mut Context<CaelumApp>) -> Self {
        let question = new_field("Ask something", Field::Prose, &app.hooks, window, cx);
        let mut draft = Self {
            subscriptions: vec![on_enter(&question, CaelumApp::next_poll_field, window, cx)],
            question,
            answers: Vec::new(),
            several: false,
            hidden: false,
            changes: None,
            most: None,
        };
        for _ in 0..FEWEST_ANSWERS {
            draft.add_answer(app, window, cx);
        }
        draft
    }

    fn add_answer(&mut self, app: &CaelumApp, window: &mut Window, cx: &mut Context<CaelumApp>) {
        let answer = new_field("", Field::Prose, &app.hooks, window, cx);
        self.subscriptions
            .push(on_enter(&answer, CaelumApp::next_poll_field, window, cx));
        self.answers.push(answer);
    }

    /// The poll as written, once it has a question and enough answers.
    fn finished(&self, cx: &gpui::App) -> Option<NewPoll> {
        let text = |field: &Entity<InputState>| field.read(cx).value().trim().to_owned();
        let question = text(&self.question);
        let answers: Vec<String> = self
            .answers
            .iter()
            .map(text)
            .filter(|answer| !answer.is_empty())
            .collect();
        let max_selections = match self.several {
            true => self.most.unwrap_or(u32::try_from(answers.len()).ok()?),
            false => 1,
        };
        (!question.is_empty() && answers.len() >= FEWEST_ANSWERS).then_some(NewPoll {
            question,
            answers,
            max_selections,
            disclosed: !self.hidden,
        })
    }
}

impl CaelumApp {
    /// Opens the editor for a new poll.
    pub(super) fn start_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.editing.is_some() {
            self.cancel_editing(window, cx);
        }
        let draft = PollDraft::new(self, window, cx);
        self.write_poll(draft, window, cx);
    }

    /// Opens the editor to change the poll in a message of the user's.
    pub(super) fn change_poll(
        &mut self,
        message: &Message,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(poll) = &message.poll else {
            return;
        };
        if self.open.editing.is_some() {
            self.cancel_editing(window, cx);
        }
        self.open.replying_to = None;
        self.open.location = None;
        let mut draft = PollDraft::new(self, window, cx);
        while draft.answers.len() < poll.answers.len() {
            draft.add_answer(self, window, cx);
        }
        let texts = std::iter::once(&poll.question).chain(poll.answers.iter().map(|a| &a.text));
        for (field, text) in std::iter::once(&draft.question)
            .chain(&draft.answers)
            .zip(texts)
        {
            field.update(cx, |s, cx| s.set_value(text.clone(), window, cx));
        }
        draft.several = poll.max_selections > 1;
        draft.most = (draft.several && (poll.max_selections as usize) < poll.answers.len())
            .then_some(poll.max_selections);
        draft.hidden = !poll.disclosed;
        draft.changes = Some(message.id.clone());
        self.write_poll(draft, window, cx);
    }

    fn write_poll(&mut self, draft: PollDraft, window: &mut Window, cx: &mut Context<Self>) {
        draft.question.update(cx, |s, cx| s.focus(window, cx));
        self.open.poll = Some(draft);
        cx.notify();
    }

    pub(super) fn submit_poll(&mut self, cx: &mut Context<Self>) {
        let Some(poll) = self.open.poll.as_ref().and_then(|p| p.finished(cx)) else {
            return;
        };
        let changes = self.open.poll.take().and_then(|draft| draft.changes);
        match changes {
            Some(message) => self
                .chat
                .update(cx, |chat, _| chat.edit_poll(message, poll)),
            None => {
                self.chat.update(cx, |chat, _| chat.create_poll(poll));
                self.messages.jump_to_end();
            }
        }
        cx.notify();
    }

    /// Enter goes on to the poll's next field, adding an answer after the
    /// last one unless that is empty.
    fn next_poll_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui::Focusable as _;
        let Some(poll) = &self.open.poll else {
            return;
        };
        let focused = |field: &Entity<InputState>| field.focus_handle(cx).is_focused(window);
        let next = match poll.answers.iter().position(focused) {
            Some(ix) => ix + 1,
            None => 0,
        };
        if let Some(answer) = poll.answers.get(next) {
            let answer = answer.clone();
            answer.update(cx, |s, cx| s.focus(window, cx));
        } else if poll
            .answers
            .last()
            .is_some_and(|last| !last.read(cx).value().trim().is_empty())
        {
            self.add_poll_answer(window, cx);
        }
    }

    fn add_poll_answer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut poll) = self.open.poll.take() else {
            return;
        };
        if poll.answers.len() < NewPoll::MAX_ANSWERS {
            poll.add_answer(self, window, cx);
            if let Some(answer) = poll.answers.last() {
                answer.update(cx, |s, cx| s.focus(window, cx));
            }
        }
        self.open.poll = Some(poll);
        cx.notify();
    }

    /// The editor for a poll: its question, answers and how it is
    /// voted in.
    pub(super) fn render_poll_editor(
        &self,
        poll: &PollDraft,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let removable = poll.answers.len() > FEWEST_ANSWERS;
        let answers = poll.answers.iter().enumerate().map(|(ix, answer)| {
            let remove = removable.then(|| {
                icon_button_in(
                    ("remove-answer", ix),
                    Icon::X,
                    16.,
                    palette.muted_foreground,
                    "Remove answer",
                    palette,
                    cx.listener(move |this, _, _, cx| {
                        if let Some(poll) = &mut this.open.poll
                            && ix < poll.answers.len()
                        {
                            poll.answers.remove(ix);
                        }
                        cx.notify();
                    }),
                )
                .into_any_element()
            });
            text_field_with(
                ("poll-answer", ix),
                format!("Answer {}", ix + 1),
                answer,
                remove,
                false,
                palette,
                window,
                cx,
            )
        });
        let choice = |label: &'static str, chosen: bool, choose: fn(&mut PollDraft)| {
            action_chip(format!("poll-{label}"), label, None, palette)
                .when(chosen, |chip| {
                    chip.colors(palette.primary, palette.primary_hover)
                        .press(palette.primary_pressed)
                        .text_color(palette.primary_foreground)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(poll) = &mut this.open.poll {
                        choose(poll);
                    }
                    cx.notify();
                }))
        };
        let choices = [
            choice("One answer each", !poll.several, |p| p.several = false),
            choice("Several answers", poll.several, |p| p.several = true),
        ];
        let results = [
            choice("Votes show at once", !poll.hidden, |p| p.hidden = false),
            choice("Votes show at the end", poll.hidden, |p| p.hidden = true),
        ];
        let ready = poll.finished(cx).is_some();
        div()
            .id("poll")
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .max_h(px(440.).min(window.viewport_size().height * 0.6))
            .overflow_y_scroll()
            .rounded(px(10.))
            .border_1()
            .border_color(palette.border)
            .bg(palette.elevated)
            .child(
                div()
                    .t_name()
                    .text_color(palette.foreground)
                    .child(match poll.changes {
                        Some(_) => "Change poll",
                        None => "New poll",
                    }),
            )
            .child(text_field_with(
                "poll-question",
                "Question",
                &poll.question,
                None,
                false,
                palette,
                window,
                cx,
            ))
            .children(answers)
            .when(poll.answers.len() < NewPoll::MAX_ANSWERS, |d| {
                d.child(
                    div().flex().child(
                        button(
                            "poll-add",
                            "Add answer",
                            ButtonKind::Outline,
                            palette,
                            cx.listener(|this, _, window, cx| this.add_poll_answer(window, cx)),
                        )
                        .flex_none(),
                    ),
                )
            })
            .child(div().flex().flex_wrap().gap_1().children(choices))
            .child(div().flex().flex_wrap().gap_1().children(results))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(button(
                        "poll-cancel",
                        "Cancel",
                        ButtonKind::Secondary,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.open.poll = None;
                            cx.notify();
                        }),
                    ))
                    .child(
                        button(
                            "poll-send",
                            match poll.changes {
                                Some(_) => "Save",
                                None => "Start poll",
                            },
                            ButtonKind::Primary,
                            palette,
                            cx.listener(|this, _, _, cx| this.submit_poll(cx)),
                        )
                        .disabled(!ready),
                    ),
            )
    }
}
