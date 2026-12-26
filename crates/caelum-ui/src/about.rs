// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What the app is, under which license it comes, and the licenses of what
//! it is built from, which `scripts/licenses.py` collects.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ListAlignment, ListState,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    UniformListScrollHandle, Window, div, list, prelude::FluentBuilder as _, uniform_list,
};
use serde::Deserialize;

use crate::icons::{Icon, icon};
use crate::layout::{Edge as _, target_size};
use crate::motion::HoverFadeExt as _;
use crate::theme::{Palette, Type as _, space};
use crate::widgets::{Button, ButtonKind, button, icon_button, selectable_in_order};
use crate::zoom::px;
use crate::{PlatformHooks, app_name};

/// Where the source code is.
const SOURCE: &str = "https://github.com/caelum-im/caelum";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const LICENSE: &str = include_str!("../../../LICENSE");
const EXCEPTION: &str = include_str!("../../../LICENSE-EXCEPTION.md");
/// How high the lists and the texts are, where the window has the room.
const TALL: f32 = 640.;

/// The licenses of what an app is built from, as `scripts/licenses.py`
/// writes them.
#[derive(Deserialize)]
struct Licenses {
    components: Vec<Component>,
    texts: Vec<String>,
}

#[derive(Deserialize)]
struct Component {
    name: String,
    /// Empty where there is none.
    version: String,
    license: String,
    /// Its web page, with its source code.
    page: String,
    /// Caelum builds it with changes of its own.
    #[serde(default)]
    changed: bool,
    /// Which of [`Licenses::texts`] are its.
    texts: Vec<usize>,
}

impl Licenses {
    fn read(json: &str) -> Option<Self> {
        serde_json::from_str(json)
            .inspect_err(|e| log::error!("cannot read the licenses: {e}"))
            .ok()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    About,
    License,
    Exception,
    /// What the app is built from.
    Components,
    /// One of those, by its place in the list.
    Component(usize),
}

pub struct AboutPanel {
    hooks: PlatformHooks,
    open: bool,
    /// What shows, or did last: it stays while the panel fades away.
    page: Page,
    /// Read when they are first asked for.
    licenses: Option<Rc<Licenses>>,
    /// Keeps the place in the list while one of it shows.
    place: UniformListScrollHandle,
    /// The text that shows, by paragraph.
    paragraphs: Vec<SharedString>,
    text: ListState,
}

impl AboutPanel {
    pub fn new(hooks: PlatformHooks) -> Self {
        Self {
            hooks,
            open: false,
            page: Page::About,
            licenses: None,
            place: UniformListScrollHandle::new(),
            paragraphs: Vec::new(),
            text: ListState::new(0, ListAlignment::Top, px(400.)),
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn open(&mut self, cx: &mut Context<Self>) {
        self.open = true;
        self.page = Page::About;
        self.place = UniformListScrollHandle::new();
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.open = false;
        cx.notify();
    }

    /// One step back: to the page this one was opened from, else closed.
    pub fn back(&mut self, cx: &mut Context<Self>) {
        match self.page {
            Page::About => self.close(cx),
            Page::Component(_) => self.show(Page::Components, cx),
            Page::License | Page::Exception | Page::Components => self.show(Page::About, cx),
        }
    }

    fn show(&mut self, page: Page, cx: &mut Context<Self>) {
        if page == Page::Components && self.licenses.is_none() {
            self.licenses = caelum_core::licenses()
                .and_then(Licenses::read)
                .map(Rc::new);
        }
        self.page = page;
        self.paragraphs = match page {
            Page::About | Page::Components => Vec::new(),
            Page::License => paragraphs(LICENSE),
            Page::Exception => paragraphs(EXCEPTION),
            Page::Component(ix) => self
                .component(ix)
                .map_or_else(Vec::new, |(all, component)| {
                    let texts = component.texts.iter().filter_map(|&t| all.texts.get(t));
                    texts.flat_map(|text| paragraphs(text)).collect()
                }),
        };
        self.text = ListState::new(self.paragraphs.len(), ListAlignment::Top, px(400.));
        cx.notify();
    }

    fn component(&self, ix: usize) -> Option<(&Licenses, &Component)> {
        let licenses = self.licenses.as_deref()?;
        Some((licenses, licenses.components.get(ix)?))
    }

    fn title(&self) -> SharedString {
        match self.page {
            Page::About => format!("About {}", app_name()).into(),
            Page::License => "License".into(),
            Page::Exception => "App store exception".into(),
            Page::Components => "Third-party licenses".into(),
            Page::Component(ix) => self
                .component(ix)
                .map_or_else(SharedString::default, |(_, c)| c.name.clone().into()),
        }
    }

    /// A row that opens `page`.
    fn link(
        &self,
        id: &'static str,
        label: &'static str,
        page: Page,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        Button::new(id)
            .accessibility_label(label)
            .flex()
            .items_center()
            .gap_2()
            .px(px(space::CHIP_PADDING))
            .h(target_size(space::FIELD))
            .rounded(px(6.))
            .t_body()
            .text_color(palette.foreground)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.show(page, cx)))
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(icon(Icon::ChevronRight, 16., palette.muted_foreground))
            .hover_fade(gpui::transparent_black(), palette.fill_hover)
    }

    fn render_about(&self, palette: &Palette, cx: &Context<Self>) -> AnyElement {
        div()
            .id("about-scroll")
            .flex()
            .flex_col()
            .gap_4()
            .px_5()
            .pb_5()
            .min_h_0()
            .overflow_y_scroll()
            .t_small()
            .text_color(palette.foreground)
            .child(selectable_in_order(
                "about-version",
                format!("Version {VERSION}"),
                0,
            ))
            .child(selectable_in_order(
                "about-license",
                format!(
                    "{} is free software: you can use, study, share and change it under the GNU \
                     Affero General Public License, version 3 or later. An additional permission \
                     allows distributing it through app stores. It comes without any warranty.",
                    app_name()
                ),
                1,
            ))
            .child(div().flex().child(button(
                "about-source",
                "Get the source code",
                ButtonKind::Outline,
                palette,
                cx.listener(|this, _, _, cx| this.hooks.open_url(SOURCE, cx)),
            )))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .fill_past_edges()
                    .child(self.link("about-agpl", "License", Page::License, palette, cx))
                    .child(self.link(
                        "about-exception",
                        "App store exception",
                        Page::Exception,
                        palette,
                        cx,
                    ))
                    .when(caelum_core::licenses().is_some(), |d| {
                        d.child(self.link(
                            "about-components",
                            "Third-party licenses",
                            Page::Components,
                            palette,
                            cx,
                        ))
                    }),
            )
            .into_any_element()
    }

    fn render_components(&self, palette: &Palette, cx: &Context<Self>) -> AnyElement {
        let Some(licenses) = self.licenses.clone() else {
            return div()
                .px_5()
                .pb_5()
                .t_small()
                .text_color(palette.muted_foreground)
                .child("The licenses could not be read.")
                .into_any_element();
        };
        let (foreground, muted, hover) = (
            palette.foreground,
            palette.muted_foreground,
            palette.fill_hover,
        );
        let count = licenses.components.len();
        let panel = cx.entity();
        uniform_list("about-list", count, move |range, _, _| {
            range
                .map(|ix| {
                    let component = &licenses.components[ix];
                    let panel = panel.clone();
                    let label = format!("{} {}", component.name, component.version);
                    // The list lays out only its rows, so the gutter is
                    // theirs.
                    div().px_3().child(
                        Button::new(("about-component", ix))
                            .accessibility_label(label.trim_end().to_owned())
                            .flex()
                            .items_center()
                            .gap_2()
                            .px(px(space::CHIP_PADDING))
                            .h(target_size(space::FIELD))
                            .rounded(px(6.))
                            .t_small()
                            .text_color(foreground)
                            .cursor_pointer()
                            .on_click(move |_, _, cx| {
                                panel.update(cx, |panel, cx| panel.show(Page::Component(ix), cx))
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_2()
                                    .child(div().min_w_0().truncate().child(component.name.clone()))
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_color(muted)
                                            .child(component.version.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .max_w(gpui::relative(0.5))
                                    .truncate()
                                    .text_color(muted)
                                    .child(component.license.clone()),
                            )
                            .hover_fade(gpui::transparent_black(), hover),
                    )
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(&self.place)
        .flex_1()
        .min_h_0()
        .pb_3()
        .into_any_element()
    }

    /// What a component is, over its license's text.
    fn render_component_facts(
        &self,
        ix: usize,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> Option<gpui::Div> {
        let (_, component) = self.component(ix)?;
        let page = component.page.clone();
        let mut facts = component.license.clone();
        if !component.version.is_empty() {
            facts = format!("Version {} · {facts}", component.version);
        }
        if component.changed {
            facts.push_str(" · changed by Caelum");
        }
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_3()
                .px_5()
                .pb_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .t_small()
                        .text_color(palette.muted_foreground)
                        .child(facts),
                )
                .child(button(
                    "about-page",
                    "Source",
                    ButtonKind::Outline,
                    palette,
                    cx.listener(move |this, _, _, cx| this.hooks.open_url(&page, cx)),
                )),
        )
    }

    fn render_text(&self, palette: &Palette, cx: &Context<Self>) -> AnyElement {
        list(
            self.text.clone(),
            cx.processor(|this, ix: usize, _, _| {
                let Some(paragraph) = this.paragraphs.get(ix) else {
                    return div().into_any_element();
                };
                selectable_in_order(("about-paragraph", ix), paragraph.clone(), ix as u64)
                    .px_5()
                    .pb_3()
                    .t_small()
                    .into_any_element()
            }),
        )
        .flex_1()
        .min_h_0()
        .text_color(palette.foreground)
        .into_any_element()
    }
}

impl Render for AboutPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let open = self.open;
        let Some(shown) =
            crate::motion::presence("about-dialog", open, Duration::from_millis(200), window, cx)
        else {
            return div().into_any_element();
        };
        let facts = match self.page {
            Page::Component(ix) => self.render_component_facts(ix, &palette, cx),
            _ => None,
        };
        let content = match self.page {
            Page::About => self.render_about(&palette, cx),
            Page::Components => self.render_components(&palette, cx),
            Page::License | Page::Exception | Page::Component(_) => self.render_text(&palette, cx),
        };
        let deeper = self.page != Page::About;
        let overlay = div()
            .id("about-overlay")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center();
        self.hooks
            .pad_dialog(overlay, 16.)
            .bg(gpui::black().opacity(0.5 * shown))
            .when(open, |d| {
                d.occlude().on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.close(cx)),
                )
            })
            .child(
                div()
                    .id("about-card")
                    .relative()
                    .top(px(8. * (1. - shown)))
                    .opacity(shown)
                    .flex()
                    .flex_col()
                    .w_full()
                    .max_w(px(520.))
                    .max_h_full()
                    .when(deeper, |d| d.h(px(TALL)))
                    .rounded(px(12.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .shadow_lg()
                    // Clicks inside the card stay in it.
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_3()
                            .px_5()
                            .py_3()
                            .when(deeper, |d| {
                                d.child(
                                    icon_button(
                                        "about-back",
                                        Icon::ArrowLeft,
                                        "Back",
                                        &palette,
                                        cx.listener(|this, _, _, cx| this.back(cx)),
                                    )
                                    .icon_flush(target_size(space::ICON_BUTTON), 18.),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .t_title()
                                    .text_color(palette.foreground)
                                    .child(self.title()),
                            )
                            .child(
                                icon_button(
                                    "about-close",
                                    Icon::X,
                                    "Close",
                                    &palette,
                                    cx.listener(|this, _, _, cx| this.close(cx)),
                                )
                                .icon_at_end(),
                            ),
                    )
                    .children(facts)
                    .child(content)
                    .children(crate::motion::inert(!open)),
            )
            .into_any_element()
    }
}

#[cfg(any(test, feature = "demo"))]
impl AboutPanel {
    /// Shows the third-party licenses, or that of the component `name`.
    pub fn demo_licenses(&mut self, name: Option<&str>, cx: &mut Context<Self>) {
        self.open(cx);
        self.show(Page::Components, cx);
        let found = name.and_then(|name| {
            let licenses = self.licenses.as_ref()?;
            licenses.components.iter().position(|c| c.name == name)
        });
        if let Some(ix) = found {
            self.show(Page::Component(ix), cx);
        }
    }
}

/// Splits a license into paragraphs that wrap at any width: the lines that
/// were broken to fit a terminal are joined again.
fn paragraphs(text: &str) -> Vec<SharedString> {
    /// A line shorter than this ends where it does on purpose.
    const FULL: usize = 50;
    let mut all = Vec::new();
    let mut paragraph = String::new();
    let mut last = 0;
    for line in text.lines().chain([""]) {
        let line = line.trim();
        // Rules drawn with characters are breaks, too.
        if line.chars().all(|c| "=-*_`".contains(c)) {
            if !paragraph.is_empty() {
                all.push(std::mem::take(&mut paragraph).into());
            }
            continue;
        }
        if !paragraph.is_empty() {
            paragraph.push(if last >= FULL && !starts_item(line) {
                ' '
            } else {
                '\n'
            });
        }
        paragraph.push_str(line);
        last = line.chars().count();
    }
    all
}

/// Whether a line starts an item of a list, such as "a)", "2." or "-", or a
/// copyright notice.
fn starts_item(line: &str) -> bool {
    let first = line.split_whitespace().next().unwrap_or_default();
    let mark = first.trim_start_matches('(');
    let numbered = mark
        .strip_suffix([')', '.'])
        .is_some_and(|m| (1..=2).contains(&m.len()) && m.chars().all(char::is_alphanumeric));
    numbered || matches!(first, "-" | "*" | "•" | "o") || first.eq_ignore_ascii_case("copyright")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_apps_licenses_can_be_read() {
        for json in [
            include_str!("../../../apps/anemo/licenses.json"),
            include_str!("../../../apps/vireo/licenses.json"),
        ] {
            let licenses = Licenses::read(json).unwrap();
            assert!(licenses.components.iter().any(|c| c.name == "gpui"));
            for component in &licenses.components {
                assert!(!component.texts.is_empty(), "{}", component.name);
                for &text in &component.texts {
                    assert!(!paragraphs(&licenses.texts[text]).is_empty());
                }
            }
        }
    }

    #[test]
    fn a_text_is_wrapped_anew() {
        let text = "Title\n=====\n\n\
                    This line was broken here to fit in a terminal of eighty\n\
                    columns and goes on.\n\n  \
                    a. this is an item that takes up most of its own line, and\n  \
                    b. this is another.\n";
        assert_eq!(
            paragraphs(text),
            [
                "Title",
                "This line was broken here to fit in a terminal of eighty columns and goes on.",
                "a. this is an item that takes up most of its own line, and\nb. this is another.",
            ]
        );
    }
}
