//! Enter from Android keyboards.
//!
//! gpui-mobile hands Enter to GPUI as text: a soft keyboard commits "\n", and
//! a hardware key arrives as a key press that prefers character input because
//! Android maps it to '\n'. Either way GPUI skips the key bindings, so a
//! single-line field drops the newline and never reports Enter. This presses
//! Enter for those fields.

use gpui::{AnyWindowHandle, App, InputPreference, Keystroke, Modifiers, Window};

/// Key context of a field that takes the soft keyboard's newline as typed.
pub(crate) const MULTI_LINE: &str = "MultiLine";

/// Starts routing Enter for `window`.
///
/// `soft_enter` reports Enter from the soft keyboard once its newline has
/// been queued. gpui-mobile applies queued keyboard edits at the start of each
/// frame, so the press waits for the next frame to come after the text typed
/// before it. A [`MULTI_LINE`] field already has its newline by then.
pub(crate) fn install(
    window: AnyWindowHandle,
    soft_enter: Option<async_channel::Receiver<()>>,
    cx: &mut App,
) {
    if let Some(soft_enter) = soft_enter {
        cx.spawn(async move |cx| {
            while soft_enter.recv().await.is_ok() {
                let pressed = window.update(cx, |_, window, _| {
                    window.on_next_frame(|window, cx| {
                        let multi_line = window
                            .context_stack()
                            .iter()
                            .any(|c| c.contains(MULTI_LINE));
                        if !multi_line {
                            press_enter(false, window, cx);
                        }
                    });
                });
                if pressed.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    // Desktop platforms never send Enter as character input, so this only
    // fires for hardware keyboards on Android.
    cx.intercept_keystrokes(|event, window, cx| {
        let keystroke = &event.keystroke;
        if keystroke.key == "enter" && event.input_preference == InputPreference::CharacterInput {
            cx.stop_propagation();
            let shift = keystroke.modifiers.shift;
            window.defer(cx, move |window, cx| press_enter(shift, window, cx));
        }
    })
    .detach();
}

/// Presses Enter in the focused element as a key binding, not as text.
fn press_enter(shift: bool, window: &mut Window, cx: &mut App) {
    let keystroke = Keystroke {
        key: "enter".into(),
        key_char: None,
        modifiers: Modifiers {
            shift,
            ..Modifiers::default()
        },
    };
    window.dispatch_keystroke(keystroke, cx);
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use gpui::{
        AnyWindowHandle, AppContext as _, Context, Entity, Focusable as _, IntoElement,
        KeyDownEvent, Keystroke, Render, TestAppContext, VisualTestContext,
    };
    use gpui_base::input::{Input, InputEvent, InputState};

    struct Field {
        state: Entity<InputState>,
    }

    impl Render for Field {
        fn render(&mut self, _: &mut gpui::Window, _: &mut Context<Self>) -> impl IntoElement {
            Input::new(&self.state)
        }
    }

    /// Enter as gpui-mobile sends it from a hardware keyboard: a key press
    /// that prefers character input.
    fn android_enter() -> KeyDownEvent {
        KeyDownEvent {
            keystroke: Keystroke {
                key: "enter".into(),
                key_char: Some("\n".into()),
                modifiers: Default::default(),
            },
            is_held: false,
            prefer_character_input: true,
        }
    }

    struct Setup {
        input: Entity<InputState>,
        pressed: Rc<RefCell<u32>>,
        window: AnyWindowHandle,
        cx: VisualTestContext,
    }

    /// A window with a focused single-line field that counts Enter presses.
    fn field(cx: &mut TestAppContext) -> Setup {
        cx.update(gpui_base::init);
        let pressed = Rc::new(RefCell::new(0));
        let mut state = None;
        let window = cx.add_window(|window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx));
            let count = pressed.clone();
            cx.subscribe(&input, move |_, _, event: &InputEvent, _| {
                if let InputEvent::PressEnter { .. } = event {
                    *count.borrow_mut() += 1;
                }
            })
            .detach();
            window.focus(&input.focus_handle(cx), cx);
            state = Some(input.clone());
            gpui_base::Root::new(cx.new(|_| Field { state: input }), window, cx)
        });
        Setup {
            input: state.unwrap(),
            pressed,
            window: window.into(),
            cx: VisualTestContext::from_window(window.into(), cx),
        }
    }

    #[gpui::test]
    fn character_input_enter_is_ignored_without_the_router(cx: &mut TestAppContext) {
        let Setup {
            input,
            pressed,
            mut cx,
            ..
        } = field(cx);
        input.update_in(&mut cx, |input, window, cx| {
            input.set_value("hi", window, cx)
        });
        cx.simulate_event(android_enter());
        assert_eq!(*pressed.borrow(), 0, "the bug this module works around");
    }

    #[gpui::test]
    fn character_input_enter_presses_enter(cx: &mut TestAppContext) {
        let Setup {
            input,
            pressed,
            window,
            mut cx,
        } = field(cx);
        cx.update(|_, cx| super::install(window, None, cx));
        input.update_in(&mut cx, |input, window, cx| {
            input.set_value("hi", window, cx)
        });
        cx.simulate_event(android_enter());
        cx.run_until_parked();
        assert_eq!(*pressed.borrow(), 1);
        assert_eq!(
            input.read_with(&cx, |input, _| input.value().to_string()),
            "hi"
        );
    }
}
