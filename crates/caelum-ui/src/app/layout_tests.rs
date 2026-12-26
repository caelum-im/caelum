// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Where things stand on whole screens of the demo: what ends a row is in
//! its pane's column, what repeats is evenly far apart and a finger reaches
//! all of it. Buttons are found by their ids, and a few other elements by
//! their `debug_selector`s.

use std::ops::{Deref, DerefMut};

use caelum_core::{BackendEvent, Protocol, Storage};
use gpui::{AppContext as _, Bounds, Pixels, Point, TestAppContext, VisualTestContext, point, px};

use super::*;
use crate::demo;
use crate::layout::simulated;
use crate::theme::space;

const DESKTOP: (f32, f32) = (1100., 900.);
const PHONE: (f32, f32) = (390., 800.);

/// The demo's accounts in a window, with the design review room open.
struct Screen {
    cx: VisualTestContext,
    app: Entity<CaelumApp>,
    chat: Entity<ChatState>,
    size: (f32, f32),
    _dir: tempfile::TempDir,
}

/// Tests may share a thread, which would stay a touch screen.
impl Drop for Screen {
    fn drop(&mut self) {
        simulated::set_touch(false);
    }
}

impl Deref for Screen {
    type Target = VisualTestContext;

    fn deref(&self) -> &Self::Target {
        &self.cx
    }
}

impl DerefMut for Screen {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.cx
    }
}

impl Screen {
    fn new(cx: &mut TestAppContext, size: (f32, f32), touch: bool) -> Self {
        simulated::set_touch(touch);
        cx.update(|cx| {
            gpui_base::init(cx);
            cx.set_reduce_motion(true);
        });
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        let room = cx.update(|cx| demo::populate(&chat, cx));
        let mut view = None;
        let window = cx.add_window(|window, cx| {
            let app =
                cx.new(|cx| CaelumApp::new(chat.clone(), PlatformHooks::default(), window, cx));
            view = Some(app.clone());
            gpui_base::Root::new(app, window, cx)
        });
        let mut screen = Self {
            cx: VisualTestContext::from_window(window.into(), cx),
            app: view.unwrap(),
            chat,
            size,
            _dir: dir,
        };
        screen
            .cx
            .simulate_resize(gpui::size(px(size.0), px(size.1)));
        screen.show(|app, _, cx| app.demo_open(room, cx));
        screen
    }

    /// Changes what is shown and draws it: twice, since lists are measured
    /// by the first frame.
    fn show(&mut self, change: impl FnOnce(&mut CaelumApp, &mut Window, &mut Context<CaelumApp>)) {
        self.app.clone().update_in(&mut self.cx, change);
        for _ in 0..2 {
            self.cx.run_until_parked();
            self.cx.update(|window, cx| {
                window.refresh();
                let _ = window.draw(cx);
            });
        }
    }

    fn event(&mut self, event: BackendEvent) {
        self.chat.clone().update(&mut self.cx, |chat, cx| {
            chat.demo_event(Protocol::Matrix, event, cx)
        });
        self.show(|_, _, _| {});
    }

    fn find(&mut self, id: &str) -> Option<Bounds<Pixels>> {
        // GPUI takes names that live as long as the program.
        self.cx.debug_bounds(id.to_owned().leak())
    }

    fn at(&mut self, id: &str) -> Bounds<Pixels> {
        self.find(id)
            .unwrap_or_else(|| panic!("{id} is not on the screen"))
    }

    /// How far the middle of `id` is from the `right` edge of its pane.
    fn column(&mut self, id: &str, right: Pixels) -> f32 {
        (right - self.at(id).center().x) / px(1.)
    }
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.6
}

#[track_caller]
fn assert_near(a: f32, b: f32, what: &str) {
    assert!(near(a, b), "{what}: {a} is not {b}");
}

/// `each` on a desktop, a phone and a phone's touch screen.
fn on_all(cx: &mut TestAppContext, each: impl Fn(Screen)) {
    for (size, touch) in [(DESKTOP, false), (PHONE, false), (PHONE, true)] {
        each(Screen::new(cx, size, touch));
    }
}

#[gpui::test]
fn the_settings_close_over_the_end_of_their_fields(cx: &mut TestAppContext) {
    on_all(cx, |mut screen| {
        screen.show(|app, window, cx| app.demo_settings(Some("Profile"), window, cx));
        let field = screen.at("settings-name-submit");
        if screen.size == PHONE {
            // There, they fill the screen and are left on the other side.
            let gutter = px(screen.size.0) - field.right();
            assert_near(gutter / px(1.), space::GUTTER, "the field's end");
            let back = screen.at("settings-back").center().x;
            assert_near(back / px(1.), space::ICON_COLUMN, "settings-back");
            return;
        }
        let icon = screen.at("settings-close").center().x + px(space::ICON_COLUMN - space::GUTTER);
        assert_near(icon / px(1.), field.right() / px(1.), "settings-close");
    });
}

/// Whichever page shows, the dialog and what closes it stay where they are.
#[gpui::test]
fn the_settings_stay_as_large_from_page_to_page(cx: &mut TestAppContext) {
    let mut screen = Screen::new(cx, DESKTOP, false);
    let places = ["Profile", "Sessions", "This app"].map(|page| {
        screen.show(|app, window, cx| app.demo_settings(Some(page), window, cx));
        (
            screen.at("settings-close"),
            screen.at("settings-page-Profile"),
        )
    });
    assert!(places.iter().all(|place| *place == places[0]), "{places:?}");
}

#[gpui::test]
fn icons_that_end_a_row_share_a_column(cx: &mut TestAppContext) {
    on_all(cx, |mut screen| {
        let right = px(screen.size.0);
        // The conversation's details fill a phone, and are beside the
        // conversation on a desktop. What they list scrolls into view.
        screen.event(demo::room_settings());
        screen.event(demo::pinned());
        screen.cx.simulate_resize(gpui::size(right, px(4000.)));
        screen.show(|app, window, cx| app.demo_details(window, cx));
        let column = screen.column("unpin-$4", right);
        assert_near(column, space::ICON_COLUMN, "unpin");
        if screen.size == DESKTOP {
            let column = screen.column("info-close", right);
            assert_near(column, space::ICON_COLUMN, "info-close");
        }
        screen.show(|app, window, cx| app.demo_room_settings(Some("Addresses"), window, cx));
        let remove = "alias-remove-#design-review:example.org";
        let right = match screen.size == DESKTOP {
            // The dialog's own edge.
            true => screen.at("room-settings-close").center().x + px(space::ICON_COLUMN),
            false => right,
        };
        let column = screen.column(remove, right);
        assert_near(column, space::ICON_COLUMN, remove);
    });
}

#[gpui::test]
fn a_spaces_buttons_end_in_one_column(cx: &mut TestAppContext) {
    on_all(cx, |mut screen| {
        let chat = screen.chat.clone();
        screen.show(|app, window, cx| app.demo_space(demo::space(), window, cx));
        screen.event(demo::space_rooms());
        let rooms = chat.read_with(&screen.cx, |chat, _| {
            let listing = chat.space_rooms.as_ref().unwrap();
            listing
                .rooms
                .iter()
                .map(|r| r.id.0.clone())
                .collect::<Vec<_>>()
        });
        assert!(!rooms.is_empty());
        // Beside a list as wide as the page, on a desktop.
        if screen.size == DESKTOP {
            screen.cx.simulate_resize(gpui::size(px(1000.), px(900.)));
            screen.show(|_, _, _| {});
        }
        let last = match screen.size == DESKTOP {
            true => "page-close",
            false => "space-settings",
        };
        let settings = screen.at(last).center().x;
        for room in rooms {
            let id = format!("unlist-{room}");
            let x = screen.at(&id).center().x;
            assert_near(x / px(1.), settings / px(1.), &id);
        }
    });
}

#[gpui::test]
fn a_calls_buttons_are_in_its_middle(cx: &mut TestAppContext) {
    for full in [false, true] {
        on_all(cx, |mut screen| {
            // Phones show a small one as a bar.
            if screen.size == PHONE && !full {
                return;
            }
            screen.show(|app, _, cx| {
                app.demo_open(demo::ana().id, cx);
                app.demo_call(true, cx);
                app.call.update(cx, |call, cx| call.set_full(full, cx));
            });
            let stage = screen.at("call-stage");
            let (first, last) = (screen.at("call-sound"), screen.at("call-end"));
            let middle = (first.left() + last.right()) / 2.;
            assert_near(
                middle / px(1.),
                stage.center().x / px(1.),
                "the buttons' middle",
            );
        });
    }
}

#[gpui::test]
fn menus_open_at_their_button(cx: &mut TestAppContext) {
    on_all(cx, |mut screen| {
        let window = Bounds::new(
            Point::default(),
            gpui::size(px(screen.size.0), px(screen.size.1)),
        );
        let button = screen.at("room-menu");
        screen.show(|app, _, cx| app.demo_room_menu(button, cx));
        let menu = screen.at("open-menu");
        assert!(menu.is_contained_within(&window), "{menu:?}");
        assert!(menu.left() < button.right() && menu.right() > button.left());
        let gap = (menu.top() - button.bottom()) / px(1.);
        assert!((0. ..=8.).contains(&gap), "{gap} under the button");

        // One opened where a message was held starts there, or ends at the
        // window's edge when that is too near.
        for x in [60., screen.size.0 - 60.] {
            let at = point(px(x), px(300.));
            screen.show(|app, _, cx| {
                app.open.menu = None;
                app.demo_message_menu("4b", at, cx)
            });
            let menu = screen.at("open-menu");
            assert!(menu.is_contained_within(&window), "{menu:?}");
            let aside = (menu.left() - at.x).max(at.x - menu.right()) / px(1.);
            assert!(aside <= 8., "{aside} beside {at:?}");
        }
    });
}

#[gpui::test]
fn menus_stay_clear_of_the_keyboard_and_bars(cx: &mut TestAppContext) {
    let mut screen = Screen::new(cx, PHONE, true);
    let keyboard = 300.;
    let (top, nav) = (24., 48.);
    let bottom = screen.size.1 - nav - keyboard;
    screen.show(|app, _, _| {
        app.hooks.keyboard_height = Some(std::sync::Arc::new(move || keyboard));
        app.hooks.safe_area = Some(std::sync::Arc::new(move || crate::Insets {
            top,
            bottom: nav,
            ..Default::default()
        }));
    });
    for y in [100., bottom * 0.45, bottom * 0.55, bottom - 40.] {
        let at = point(px(60.), px(y));
        screen.show(|app, _, cx| {
            app.open.menu = None;
            app.demo_message_menu("4b", at, cx)
        });
        let menu = screen.at("open-menu");
        assert!(
            menu.top() >= px(top) && menu.bottom() <= px(bottom),
            "{menu:?}"
        );
        let room = menu.size.height / px(1.);
        assert!(room > bottom * 0.4, "{room} high at {y}");
    }
}

#[gpui::test]
fn the_attach_menu_follows_its_button_as_the_keyboard_closes(cx: &mut TestAppContext) {
    let mut screen = Screen::new(cx, PHONE, true);
    let keyboard = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(300));
    let height = keyboard.clone();
    screen.show(|app, _, _| {
        app.hooks.keyboard_height = Some(std::sync::Arc::new(move || {
            height.load(std::sync::atomic::Ordering::Relaxed) as f32
        }));
    });
    let button = screen.at("attach").center();
    screen.cx.simulate_click(button, gpui::Modifiers::default());
    for open in [300, 0] {
        keyboard.store(open, std::sync::atomic::Ordering::Relaxed);
        screen.show(|_, _, _| {});
        let (button, menu) = (screen.at("attach"), screen.at("open-menu"));
        let gap = (button.top() - menu.bottom()) / px(1.);
        assert!((0. ..=8.).contains(&gap), "{gap} over the button");
    }
}

#[gpui::test]
fn rows_that_repeat_are_as_high(cx: &mut TestAppContext) {
    on_all(cx, |mut screen| {
        screen.show(|app, window, cx| app.demo_mention(window, cx));
        let rows: Vec<_> = (0..3)
            .map(|ix| screen.at(&format!("mention-{ix}")))
            .collect();
        for pair in rows.windows(2) {
            assert_eq!(pair[0].size.height, pair[1].size.height);
            assert_eq!(pair[0].bottom(), pair[1].top());
        }

        let touch = crate::layout::touch_screen();
        screen
            .cx
            .simulate_resize(gpui::size(px(screen.size.0), px(2000.)));
        screen.show(|app, window, cx| app.demo_permissions(window, cx));
        // Four levels to change, one to read and one that is on or off.
        for ix in [0, 1, 2, 3, 4, 8] {
            let id = format!("room-row-{ix}");
            let height = screen.at(&id).size.height / px(1.);
            assert_near(height, if touch { space::TOUCH } else { space::FIELD }, &id);
        }
    });
}

/// A name and one line of text are as tall as the sender's picture.
#[gpui::test]
fn a_picture_is_level_with_the_name_and_first_line(cx: &mut TestAppContext) {
    on_all(cx, |mut screen| {
        let picture = screen.at("msg-picture-5");
        let content = screen.at("msg-content-5");
        assert_near(picture.top() / px(1.), content.top() / px(1.), "the top");
        // The tests' font is wide enough to wrap the text on a phone.
        if screen.size == DESKTOP {
            assert_near(
                picture.bottom() / px(1.),
                content.bottom() / px(1.),
                "the bottom",
            );
        }
    });
}

/// Chips a finger reaches without being drawn as large, nor taking what is
/// around them.
#[gpui::test]
fn a_finger_reaches_each_chip(cx: &mut TestAppContext) {
    // Narrow enough for them to wrap.
    let mut screen = Screen::new(cx, (300., 800.), true);
    screen.show(|app, window, cx| app.demo_space(demo::space(), window, cx));
    screen.event(demo::space_rooms());
    let chips: Vec<_> = ["Invite", "Add rooms", "Arrange"]
        .into_iter()
        .map(|label| (label, screen.at(&format!("space-{label}"))))
        .collect();
    let rows = chips.last().unwrap().1.top() - chips[0].1.top();
    assert!(rows > px(0.), "they wrap");
    for (ix, (label, chip)) in chips.iter().enumerate() {
        assert_near(chip.size.height / px(1.), space::TOUCH, label);
        for (other, beside) in &chips[ix + 1..] {
            let shared = chip.intersect(beside).size;
            assert!(
                shared.width <= px(0.) || shared.height <= px(0.),
                "{label} and {other} overlap"
            );
        }
    }
}

/// What a finger reaches past the chips takes no room of its own.
#[gpui::test]
fn chips_are_as_far_below_the_field_on_touch_screens(cx: &mut TestAppContext) {
    let below = [false, true].map(|touch| {
        let mut screen = Screen::new(cx, PHONE, touch);
        screen.show(|app, _, cx| app.chat.update(cx, |chat, cx| chat.close_conversation(cx)));
        let chip = screen.at("list-filter-chip-0").center().y;
        // The field itself is larger to tap.
        (chip - screen.at("new-chat").center().y - crate::layout::target_size(30.)) / px(1.)
    });
    assert_near(below[0], below[1], "the filters");
}

/// Escape and Back leave one page of the dialog after the other, on a wide
/// window with a conversation under it, too.
#[gpui::test]
fn the_licenses_are_left_step_by_step(cx: &mut TestAppContext) {
    caelum_core::set_licenses(include_str!("../../../../apps/anemo/licenses.json"));
    on_all(cx, |mut screen| {
        screen.show(|app, _, cx| app.demo_licenses(Some("gpui"), cx));
        assert!(screen.find("about-page").is_some());
        let narrow = screen.size == PHONE;
        for shows in ["about-back", "about-components"] {
            screen.show(|app, window, cx| app.dismiss(narrow, window, cx));
            assert!(screen.find("about-page").is_none());
            assert!(screen.find(shows).is_some(), "{shows}");
        }
        screen.show(|app, window, cx| app.dismiss(narrow, window, cx));
        assert!(
            !screen
                .app
                .read_with(&screen.cx, |app, cx| app.about.read(cx).is_open())
        );
        assert!(
            screen
                .chat
                .read_with(&screen.cx, |chat, _| chat.active_conversation.is_some())
        );
    });
}
