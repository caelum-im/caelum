// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Keep Android's EditText in sync with the focused GPUI field. The keyboard
//! needs the text on both sides of the caret, including already committed words.

use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
    time::Duration,
};

use gpui::{
    App, Bounds, Context, Entity, EntityInputHandler, Focusable as _, Pixels, Task, Window,
};
use gpui_base::input::{self, InputBaseState, InputEvent, InputModeKind, RopeExt};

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

/// The menu to show beside a selection made by touch.
#[derive(Clone)]
pub struct EditMenu {
    /// Where the selection and its handles are, in the window's physical
    /// pixels.
    pub bounds: Bounds<f32>,
    /// Something is selected that may be cut or copied.
    pub copy: bool,
    /// Something is not selected yet.
    pub select_all: bool,
    /// Hears what the user picked in the menu.
    pub picked: async_channel::Sender<EditMenuAction>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditMenuAction {
    Cut,
    Copy,
    Paste,
    SelectAll,
    /// The system closed the menu.
    Closed,
}

/// Shows the system's menu for selected text, moves the one that shows, or
/// closes it.
pub type ShowEditMenu = Rc<dyn Fn(Option<EditMenu>)>;

/// How often an open menu follows its selection: the field also moves
/// without changing, as when the keyboard opens.
const FOLLOW_SELECTION: Duration = Duration::from_millis(100);

/// The selection a menu is open for: where it is, whether it can be copied
/// and whether there is more to select.
type Selected = (Bounds<Pixels>, bool, bool);

struct MenuOwner {
    show: ShowEditMenu,
    picked: async_channel::Sender<EditMenuAction>,
    shown: RefCell<Option<Selected>>,
    following: Cell<bool>,
}

impl MenuOwner {
    fn bind<M: InputModeKind>(
        show: ShowEditMenu,
        input: &Entity<InputBaseState<M>>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (picked, picks) = async_channel::unbounded();
        let owner = Rc::new(Self {
            show,
            picked,
            shown: RefCell::default(),
            following: Cell::new(false),
        });
        window
            .observe(input, cx, move |input, window, cx| {
                if owner.update(&input, window, cx) && !owner.following.replace(true) {
                    owner.clone().follow(&input, window, cx);
                }
            })
            .detach();
        let input = input.downgrade();
        window
            .spawn(cx, async move |cx| {
                while let Ok(action) = picks.recv().await {
                    let Some(input) = input.upgrade() else { break };
                    if cx
                        .update(|window, cx| pick(&input, action, window, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
    }

    /// Has the menu match the selection, and says whether it is open.
    fn update<M: InputModeKind>(
        &self,
        input: &Entity<InputBaseState<M>>,
        window: &Window,
        cx: &App,
    ) -> bool {
        let now = selected(input.read(cx), window, cx);
        if *self.shown.borrow() != now {
            *self.shown.borrow_mut() = now;
            let scale = window.scale_factor();
            (self.show)(now.map(|(bounds, copy, select_all)| EditMenu {
                bounds: bounds.map(|p| f32::from(p) * scale),
                copy,
                select_all,
                picked: self.picked.clone(),
            }));
        }
        now.is_some()
    }

    fn follow<M: InputModeKind>(
        self: Rc<Self>,
        input: &Entity<InputBaseState<M>>,
        window: &Window,
        cx: &App,
    ) {
        let input = input.downgrade();
        window
            .spawn(cx, async move |cx| {
                loop {
                    cx.background_executor().timer(FOLLOW_SELECTION).await;
                    let open = input.upgrade().is_some_and(|input| {
                        cx.update(|window, cx| self.update(&input, window, cx))
                            .unwrap_or(false)
                    });
                    if !open {
                        break;
                    }
                }
                self.following.set(false);
                if self.shown.borrow_mut().take().is_some() {
                    (self.show)(None);
                }
            })
            .detach();
    }
}

fn selected<M: InputModeKind>(
    state: &InputBaseState<M>,
    window: &Window,
    cx: &App,
) -> Option<Selected> {
    let selection = state
        .touch_selection()
        .filter(|s| s.is_menu_open() && state.focus_handle(cx).is_focused(window))?;
    let mut bounds = selection.bounds()?;
    if !selection.is_empty() {
        let (above, below) = crate::select_handles::extent(window, cx);
        bounds.origin.y -= above;
        bounds.size.height += above + below;
    }
    let all = state.selected_range().len() == state.text().len();
    Some((bounds, state.is_copyable(), !all))
}

/// Does what was picked in the menu to the field it was open for.
fn pick<M: InputModeKind>(
    input: &Entity<InputBaseState<M>>,
    action: EditMenuAction,
    window: &mut Window,
    cx: &mut App,
) {
    if action != EditMenuAction::Closed && !input.read(cx).focus_handle(cx).is_focused(window) {
        return;
    }
    // As key bindings do it, so that a picture is attached on Paste.
    match action {
        EditMenuAction::Cut => window.dispatch_action(Box::new(input::Cut), cx),
        EditMenuAction::Copy => window.dispatch_action(Box::new(input::Copy), cx),
        EditMenuAction::Paste => window.dispatch_action(Box::new(input::Paste), cx),
        EditMenuAction::SelectAll => {
            input.update(cx, |state, cx| state.select_all_from_edit_menu(window, cx));
            return;
        }
        EditMenuAction::Closed => {}
    }
    input.update(cx, |state, cx| state.close_edit_menu(cx));
}

impl PlatformHooks {
    pub(crate) fn bind_input<M: InputModeKind>(
        &self,
        input: &Entity<InputBaseState<M>>,
        kind: Field,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(draw) = &self.select_handles {
            crate::select_handles::use_system(draw, cx);
        }
        if let Some(magnify) = &self.magnify {
            crate::magnifier::use_system(magnify, cx);
        }
        if let Some(show) = self.edit_menu.clone() {
            MenuOwner::bind(show, input, window, cx);
        }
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
                // Restarting the keyboard at every step of a finger that
                // selects would make it stutter: once it lifts will do.
                if state.touch_selection().is_some_and(|s| !s.is_menu_open()) {
                    return;
                }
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
    use gpui::{
        AppContext as _, InteractiveElement as _, IntoElement, ParentElement as _, Render,
        TestAppContext, VisualTestContext,
    };
    use gpui_base::input::{Input, InputState};

    struct View(Entity<InputState>);

    impl Render for View {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            gpui::div()
                .debug_selector(|| "field".into())
                .child(Input::new(&self.0))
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

    #[gpui::test]
    fn selecting_by_touch_opens_the_edit_menu(cx: &mut TestAppContext) {
        cx.update(gpui_base::init);
        let menus = Rc::new(RefCell::new(Vec::<Option<EditMenu>>::new()));
        let seen = menus.clone();
        let hooks = PlatformHooks {
            edit_menu: Some(Rc::new(move |menu| seen.borrow_mut().push(menu))),
            ..Default::default()
        };
        let mut field = None;
        let window = cx.add_window(|window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx));
            hooks.bind_input(&input, Field::Prose, window, cx);
            input.update(cx, |input, cx| input.set_value("hello world", window, cx));
            field = Some(input.clone());
            gpui_base::Root::new(cx.new(|_| View(input)), window, cx)
        });
        let input = field.unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let draw = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.refresh();
                let _ = window.draw(cx);
            });
            cx.run_until_parked();
        };
        cx.update(|window, _| window.activate_window());
        draw(&mut cx);
        let field = cx.debug_bounds("field").unwrap();
        let at = gpui::point(field.left() + gpui::px(8.), field.center().y);
        for phase in [gpui::TouchPhase::Started, gpui::TouchPhase::Ended] {
            assert!(menus.borrow().is_empty(), "not while the finger is down");
            cx.simulate_event(gpui::LongPressEvent {
                phase,
                start_position: at,
                position: at,
            });
            draw(&mut cx);
        }
        let menu = menus.borrow_mut().pop().unwrap().expect("it opened");
        assert!(menu.copy && menu.select_all && menu.bounds.size.width > 0.);

        menu.picked.try_send(EditMenuAction::SelectAll).unwrap();
        draw(&mut cx);
        let all = menus.borrow_mut().pop().unwrap().expect("it stays open");
        assert!(all.copy && !all.select_all);
        assert!(all.bounds.size.width > menu.bounds.size.width);

        menu.picked.try_send(EditMenuAction::Cut).unwrap();
        draw(&mut cx);
        assert!(menus.borrow_mut().pop().unwrap().is_none(), "it closed");
        assert!(input.read_with(&cx, |input, _| input.value().is_empty()));
        let cut = cx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
        assert_eq!(cut.as_deref(), Some("hello world"));
    }
}
