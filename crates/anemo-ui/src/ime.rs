//! Keep Android's EditText in sync with the focused GPUI field. The keyboard
//! needs the text on both sides of the caret, including already committed words.

use std::{cell::RefCell, ops::Range, rc::Rc};

use gpui::{App, Context, Entity, EntityInputHandler, Focusable as _, Task, Window};
use gpui_base::input::{InputBaseState, InputEvent, InputModeKind, RopeExt};

use crate::PlatformHooks;

#[derive(Clone, Copy)]
pub enum Field {
    Prose,
    Address,
    Secret,
}

/// Android offsets are UTF-16 units. The anchor can follow the caret.
#[derive(Clone, PartialEq)]
pub struct Buffer {
    pub text: String,
    pub anchor: usize,
    pub caret: usize,
}

pub struct Edit {
    pub buffer: Buffer,
    pub composing: Option<Range<usize>>,
    pub enter: bool,
}

/// Start a fresh input connection. A previous connection's events must never
/// reach the next field or restore a draft that has already been sent.
pub type Connect = Rc<dyn Fn(&Buffer, Field, bool) -> async_channel::Receiver<Edit>>;

impl PlatformHooks {
    pub(crate) fn bind_input<M: InputModeKind>(
        &self,
        input: &Entity<InputBaseState<M>>,
        kind: Field,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(connect) = self.ime.clone() else {
            return;
        };
        let on_focus = connect.clone();
        let session = Rc::new(RefCell::new(None));
        let active = session.clone();
        window
            .subscribe(
                input,
                cx,
                move |input, event: &InputEvent, window, cx| match event {
                    InputEvent::Focus => {
                        *active.borrow_mut() =
                            Some(Session::new(input, kind, &on_focus, window, cx));
                    }
                    InputEvent::Blur => {
                        active.borrow_mut().take();
                        input.update(cx, |state, cx| state.unmark_text(window, cx));
                    }
                    _ => {}
                },
            )
            .detach();

        // This also sees cursor moves, pastes, edits and set_value after send.
        // Echoing an IME edit back would restart Gboard in the middle of a word.
        window
            .observe(input, cx, move |input, window, cx| {
                let mut active = session.borrow_mut();
                let Some(previous) = active.as_ref() else {
                    return;
                };
                let state = input.read(cx);
                if state.focus_handle(cx).is_focused(window)
                    && !previous.buffer.borrow().matches(state)
                {
                    input.update(cx, |state, cx| state.unmark_text(window, cx));
                    *active = Some(Session::new(input, kind, &connect, window, cx));
                }
            })
            .detach();
    }
}

struct Session {
    buffer: Rc<RefCell<Buffer>>,
    _edits: Task<()>,
}

impl Session {
    fn new<M: InputModeKind>(
        input: Entity<InputBaseState<M>>,
        kind: Field,
        connect: &Connect,
        window: &Window,
        cx: &App,
    ) -> Self {
        let state = input.read(cx);
        let (anchor, caret) = selection(state);
        let initial = Buffer {
            text: state.text().to_string(),
            anchor,
            caret,
        };
        let edits = connect(&initial, kind, state.is_multi_line());
        let buffer = Rc::new(RefCell::new(initial));
        let last = buffer.clone();
        let input = input.downgrade();
        let task = window.spawn(cx, async move |cx| {
            while let Ok(edit) = edits.recv().await {
                let Some(input) = input.upgrade() else { break };
                if cx
                    .update(|window, cx| {
                        let state = input.read(cx);
                        if !state.focus_handle(cx).is_focused(window)
                            || !last.borrow().matches(state)
                        {
                            return;
                        }
                        let submit = edit.enter && state.is_single_line();
                        input.update(cx, |state, cx| {
                            edit.apply(&last.borrow().text, state, window, cx);
                            *last.borrow_mut() = edit.buffer;
                        });
                        if submit {
                            crate::keys::press_enter(false, window, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            buffer,
            _edits: task,
        }
    }
}

fn selection<M: InputModeKind>(state: &InputBaseState<M>) -> (usize, usize) {
    let range = state.selected_range();
    let start = state.text().offset_to_offset_utf16(range.start);
    let end = state.text().offset_to_offset_utf16(range.end);
    if state.is_selection_reversed() {
        (end, start)
    } else {
        (start, end)
    }
}

impl Buffer {
    fn matches<M: InputModeKind>(&self, state: &InputBaseState<M>) -> bool {
        selection(state) == (self.anchor, self.caret) && state.text() == self.text.as_str()
    }
}

impl Edit {
    fn apply<M: InputModeKind>(
        &self,
        old: &str,
        state: &mut InputBaseState<M>,
        window: &mut Window,
        cx: &mut Context<InputBaseState<M>>,
    ) {
        let Buffer {
            text,
            anchor,
            caret,
        } = &self.buffer;
        let mark = self
            .composing
            .as_ref()
            .filter(|m| m.start < m.end && m.end <= text.encode_utf16().count());
        let previous = state.marked_text_range(window, cx);
        if text != old || mark != previous.as_ref() {
            let (range, replacement) = changed_text(old, text);
            if let Some(mark) = mark {
                let units: Vec<_> = text.encode_utf16().collect();
                let inserted = replacement.encode_utf16().count();
                // A batch can change text outside the composing word (commit
                // one word, insert a space and begin the next). Apply those
                // changes first, then mark only the new word.
                let replace = if text == old {
                    mark.clone()
                } else if mark.start <= range.start && range.start + inserted <= mark.end {
                    mark.start..mark.end + range.len() - inserted
                } else {
                    state.replace_text_in_range(Some(range), replacement, window, cx);
                    mark.clone()
                };
                state.replace_and_mark_text_in_range(
                    Some(replace),
                    &String::from_utf16_lossy(&units[mark.clone()]),
                    None,
                    window,
                    cx,
                );
            } else {
                if text != old {
                    state.replace_text_in_range(Some(range), replacement, window, cx);
                }
                state.unmark_text(window, cx);
            }
        }
        if selection(state) != (*anchor, *caret) {
            let start = state.text().offset_utf16_to_offset(*anchor);
            let end = state.text().offset_utf16_to_offset(*caret);
            state.set_selected_range_with_direction(
                start.min(end)..start.max(end),
                start > end,
                cx,
            );
        }
    }
}

/// Preserve undo history and unchanged text, including surrogate pairs.
fn changed_text<'a>(old: &str, new: &'a str) -> (Range<usize>, &'a str) {
    let prefix: usize = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum();
    let suffix: usize = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum();
    let start = old[..prefix].encode_utf16().count();
    let end = start + old[prefix..old.len() - suffix].encode_utf16().count();
    (start..end, &new[prefix..new.len() - suffix])
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, IntoElement, Render, TestAppContext, VisualTestContext};
    use gpui_base::input::{Input, InputState};

    struct View(Entity<InputState>);

    impl Render for View {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            Input::new(&self.0)
        }
    }

    fn edit(text: &str, caret: usize, composing: Option<Range<usize>>) -> Edit {
        Edit {
            buffer: Buffer {
                text: text.to_owned(),
                anchor: caret,
                caret,
            },
            composing,
            enter: false,
        }
    }

    #[gpui::test]
    fn keyboard_keeps_context_until_the_app_changes_the_field(cx: &mut TestAppContext) {
        cx.update(gpui_base::init);
        let (started, sessions) = async_channel::unbounded();
        let hooks = PlatformHooks {
            ime: Some(Rc::new(move |buffer, _, _| {
                let (tx, rx) = async_channel::unbounded();
                started.try_send((buffer.clone(), tx)).unwrap();
                rx
            })),
            ..Default::default()
        };
        let submitted = Rc::new(RefCell::new(String::new()));
        let mut field = None;
        let window = cx.add_window(|window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx));
            hooks.bind_input(&input, Field::Prose, window, cx);
            let result = submitted.clone();
            cx.subscribe(&input, move |_, input, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    *result.borrow_mut() = input.read(cx).value().to_string();
                }
            })
            .detach();
            field = Some(input.clone());
            gpui_base::Root::new(cx.new(|_| View(input)), window, cx)
        });
        let input = field.unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        input.update_in(&mut cx, |input, window, cx| {
            input.set_value("😀 hi!", window, cx);
            input.set_selected_range(5..7, cx);
            input.focus(window, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        cx.run_until_parked();
        let (initial, tx) = sessions.try_recv().unwrap();
        assert_eq!(initial.text, "😀 hi!");
        assert_eq!((initial.anchor, initial.caret), (3, 5));
        for (text, cursor, mark) in [
            ("😀 he!", 5, Some(3..5)),
            ("😀 hello w!", 10, Some(9..10)),
            ("😀 hello world!", 14, None),
            ("😀 hello world!", 5, Some(3..8)),
            ("😀 hey world!", 6, None),
        ] {
            tx.try_send(edit(text, cursor, mark.clone())).unwrap();
            cx.run_until_parked();
            input.update_in(&mut cx, |input, window, cx| {
                assert_eq!(input.value().as_ref(), text);
                assert_eq!(selection(input), (cursor, cursor));
                assert_eq!(input.marked_text_range(window, cx), mark);
            });
            assert!(
                sessions.is_empty(),
                "an IME update must not restart the keyboard"
            );
        }
        tx.try_send(Edit {
            enter: true,
            ..edit("😀 hey world!!", 14, None)
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(&*submitted.borrow(), "😀 hey world!!");
        input.update_in(&mut cx, |input, _, cx| input.set_selected_range(4..4, cx));
        cx.run_until_parked();
        let (moved, after_move) = sessions.try_recv().unwrap();
        assert_eq!((moved.anchor, moved.caret), (2, 2));
        assert!(tx.is_closed());
        input.update_in(&mut cx, |input, window, cx| input.set_value("", window, cx));
        cx.run_until_parked();
        assert!(sessions.try_recv().unwrap().0.text.is_empty());
        assert!(after_move.is_closed());
    }
}
