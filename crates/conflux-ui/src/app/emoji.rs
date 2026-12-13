//! The emoji picker: every emoji, by group or by name, to react to a
//! message with or to write in the composer.

use std::rc::Rc;

use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    ScrollStrategy, Styled as _, Window, div, px, size,
};
use gpui_base::input::{Input, InputBase};
use gpui_base::v_virtual_list;

use super::ConfluxApp;
use crate::icons::{Icon, icon};
use crate::motion::HoverFadeExt as _;
use crate::theme::{Palette, Type as _};
use crate::widgets::{icon_button_in, with_tooltip};

/// Emojis in a row of the picker.
const PER_ROW: usize = 8;
/// Height of a row of emojis.
const CELL: f32 = 40.;
/// Height of a group's heading.
const HEADING: f32 = 28.;
/// Width the picker's rows are laid out for.
const WIDTH: f32 = PER_ROW as f32 * CELL + 16.;
/// The hands that show each skin tone, from none to the darkest.
const TONES: [&str; 6] = ["👋", "👋🏻", "👋🏼", "👋🏽", "👋🏾", "👋🏿"];

/// What a picked emoji is for.
#[derive(Clone, PartialEq)]
pub(super) enum EmojiTarget {
    /// A reaction to the message with this id.
    Reaction(String),
    /// Text in the composer.
    Composer,
}

/// Where the picker's tabs jump to.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Section {
    Recent,
    Group(emojis::Group),
}

/// A row of the picker.
pub(super) enum EmojiRow {
    Heading(Section),
    Emojis(Vec<&'static str>),
}

/// The emojis offered: those of Emoji 14.0 and before, which the fonts of
/// the platforms Conflux runs on draw.
fn offered() -> impl Iterator<Item = &'static emojis::Emoji> {
    emojis::iter().filter(|e| e.emoji_version() <= emojis::EmojiVersion::new(14, 0))
}

fn section_name(section: Section) -> &'static str {
    use emojis::Group::*;
    match section {
        Section::Recent => "Recently used",
        Section::Group(group) => match group {
            SmileysAndEmotion => "Smileys and emotion",
            PeopleAndBody => "People and body",
            AnimalsAndNature => "Animals and nature",
            FoodAndDrink => "Food and drink",
            TravelAndPlaces => "Travel and places",
            Activities => "Activities",
            Objects => "Objects",
            Symbols => "Symbols",
            Flags => "Flags",
        },
    }
}

/// The emoji on a group's tab.
fn group_glyph(group: emojis::Group) -> &'static str {
    use emojis::Group::*;
    match group {
        SmileysAndEmotion => "😀",
        PeopleAndBody => "👋",
        AnimalsAndNature => "🐻",
        FoodAndDrink => "🍔",
        TravelAndPlaces => "🚗",
        Activities => "⚽",
        Objects => "💡",
        Symbols => "💕",
        Flags => "🏁",
    }
}

/// `emoji` in the skin tone chosen, 1 the lightest to 5 the darkest, when
/// it comes in tones.
fn toned(emoji: &'static emojis::Emoji, tone: Option<u8>) -> &'static str {
    let tone = match tone {
        Some(1) => emojis::SkinTone::Light,
        Some(2) => emojis::SkinTone::MediumLight,
        Some(3) => emojis::SkinTone::Medium,
        Some(4) => emojis::SkinTone::MediumDark,
        Some(5) => emojis::SkinTone::Dark,
        _ => return emoji.as_str(),
    };
    emoji.with_skin_tone(tone).unwrap_or(emoji).as_str()
}

/// The rows for what the user typed: those used lately and every group,
/// or what matches.
pub(super) fn emoji_rows(query: &str, recent: &[String], tone: Option<u8>) -> Vec<EmojiRow> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut rows = Vec::new();
    if words.is_empty() {
        let recent: Vec<&'static str> = recent
            .iter()
            .filter_map(|e| emojis::get(e))
            .map(|e| e.as_str())
            .take(PER_ROW * 2)
            .collect();
        if !recent.is_empty() {
            rows.push(EmojiRow::Heading(Section::Recent));
            rows.extend(recent.chunks(PER_ROW).map(|c| EmojiRow::Emojis(c.to_vec())));
        }
        for group in emojis::Group::iter() {
            let found: Vec<&'static str> = offered()
                .filter(|e| e.group() == group)
                .map(|e| toned(e, tone))
                .collect();
            if found.is_empty() {
                continue;
            }
            rows.push(EmojiRow::Heading(Section::Group(group)));
            rows.extend(found.chunks(PER_ROW).map(|c| EmojiRow::Emojis(c.to_vec())));
        }
        return rows;
    }
    let found: Vec<&'static str> = offered()
        .filter(|e| {
            let name = e.name().to_lowercase();
            words.iter().all(|word| {
                name.contains(word.as_str())
                    || e.shortcodes().any(|code| code.contains(word.as_str()))
            })
        })
        .map(|e| toned(e, tone))
        .collect();
    rows.extend(found.chunks(PER_ROW).map(|c| EmojiRow::Emojis(c.to_vec())));
    rows
}

impl ConfluxApp {
    /// Shows the picker for `target`, or hides it if it shows for that.
    pub(super) fn toggle_emoji(
        &mut self,
        target: EmojiTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.emoji.as_ref() == Some(&target) {
            self.emoji = None;
        } else {
            self.emoji = Some(target);
            self.emoji_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
                // On a phone the keyboard would cover the emojis.
                if !cfg!(target_os = "android") {
                    input.focus(window, cx);
                }
            });
            self.refresh_emoji(cx);
            self.emoji_scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }

    /// Lays the picker's rows out again for what is typed and chosen.
    fn refresh_emoji(&mut self, cx: &mut Context<Self>) {
        let query = self.emoji_input.read(cx).value().to_string();
        let chat = self.chat.read(cx);
        self.emoji_rows = Rc::new(emoji_rows(&query, chat.recent_emoji(), chat.skin_tone()));
    }

    /// The user typed in the picker's search field.
    pub(super) fn emoji_query_changed(&mut self, cx: &mut Context<Self>) {
        self.refresh_emoji(cx);
        self.emoji_scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    /// Moves to the next skin tone, and back to none after the darkest.
    fn cycle_skin_tone(&mut self, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, cx| {
            let next = match chat.skin_tone() {
                None => Some(1),
                Some(t) if t < 5 => Some(t + 1),
                Some(_) => None,
            };
            chat.set_skin_tone(next, cx);
        });
        self.refresh_emoji(cx);
        cx.notify();
    }

    fn pick_emoji(&mut self, emoji: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, _| chat.used_emoji(emoji));
        match self.emoji.take() {
            Some(EmojiTarget::Reaction(id)) => self.react(id, emoji.to_owned(), cx),
            Some(EmojiTarget::Composer) => {
                self.composer.update(cx, |composer, cx| {
                    composer.replace(emoji, window, cx);
                    composer.focus(window, cx);
                });
            }
            None => {}
        }
        cx.notify();
    }

    /// The picker, over the bottom of the timeline.
    /// `shown` runs from 0 to 1 as it opens, and back as it closes.
    pub(super) fn render_emoji_picker(
        &self,
        palette: &Palette,
        shown: f32,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        use gpui::Focusable as _;
        let sizes = Rc::new(
            self.emoji_rows
                .iter()
                .map(|row| match row {
                    EmojiRow::Heading(_) => size(px(WIDTH), px(HEADING)),
                    EmojiRow::Emojis(_) => size(px(WIDTH), px(CELL)),
                })
                .collect::<Vec<_>>(),
        );
        let empty = self.emoji_rows.is_empty();
        let label = match self.emoji {
            Some(EmojiTarget::Reaction(_)) => "Search emoji to react with",
            _ => "Search emoji",
        };
        let focused = self
            .emoji_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let ring = palette.ring;
        let hover = palette.accent;
        let tone = self.chat.read(cx).skin_tone().unwrap_or(0) as usize;
        // Where each section starts, for the tabs.
        let sections: Vec<(Section, usize)> = self
            .emoji_rows
            .iter()
            .enumerate()
            .filter_map(|(ix, row)| match row {
                EmojiRow::Heading(section) => Some((*section, ix)),
                EmojiRow::Emojis(_) => None,
            })
            .collect();
        let tabs = (!sections.is_empty()).then(|| {
            div()
                .flex()
                .justify_between()
                .px_2()
                .pb_1()
                .border_b_1()
                .border_color(palette.border)
                .children(sections.into_iter().map(|(section, ix)| {
                    let name = section_name(section);
                    let tab = gpui_base::Button::new(gpui::ElementId::Name(
                        format!("emoji-tab-{name}").into(),
                    ))
                    .accessibility_label(name)
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(32.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .hover_fade(gpui::transparent_black(), hover)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.emoji_scroll.scroll_to_item(ix, ScrollStrategy::Top);
                        cx.notify();
                    }))
                    .child(match section {
                        Section::Recent => {
                            icon(Icon::Clock, 16., palette.muted_foreground).into_any_element()
                        }
                        Section::Group(group) => div()
                            .text_base()
                            .child(group_glyph(group))
                            .into_any_element(),
                    });
                    with_tooltip(tab, name)
                }))
        });
        let picker = div()
            .id("emoji-picker")
            .flex()
            .flex_col()
            .w_full()
            .max_w(px(WIDTH + 8.))
            .h(px(360.))
            .rounded(px(14.))
            .border_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .shadow_lg()
            .occlude()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .p_2()
                    .child(
                        InputBase::new("emoji-search")
                            .accessibility_label(label)
                            .focused(focused)
                            .flex()
                            .flex_1()
                            .items_center()
                            .gap_2()
                            .h(px(36.))
                            .px_3()
                            .rounded(px(10.))
                            .border_1()
                            .border_color(palette.muted)
                            .bg(palette.muted)
                            .text_color(palette.foreground)
                            .t_small()
                            .styles(move |s| s.focused(move |f| f.border_color(ring)))
                            .child(icon(Icon::Search, 15., palette.muted_foreground))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.emoji_input)),
                            ),
                    )
                    .child(with_tooltip(
                        gpui_base::Button::new("skin-tone")
                            .accessibility_label("Skin tone")
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(36.))
                            .rounded(px(10.))
                            .text_lg()
                            .cursor_pointer()
                            .hover_fade(gpui::transparent_black(), hover)
                            .on_click(cx.listener(|this, _, _, cx| this.cycle_skin_tone(cx)))
                            .child(TONES[tone.min(5)]),
                        "Skin tone",
                    ))
                    .child(icon_button_in(
                        "emoji-close",
                        Icon::X,
                        16.,
                        palette.muted_foreground,
                        "Close",
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.emoji = None;
                            cx.notify();
                        }),
                    )),
            )
            .children(tabs)
            .child(if empty {
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .p_4()
                    .child(icon(Icon::SearchX, 22., palette.muted_foreground))
                    .child(
                        div()
                            .t_small()
                            .text_color(palette.muted_foreground)
                            .child("No emoji has that name."),
                    )
                    .into_any_element()
            } else {
                v_virtual_list(
                    cx.entity(),
                    "emoji-grid",
                    sizes,
                    |this, range, _window, cx| {
                        let palette = Palette::get(cx);
                        range
                            .map(|ix| this.render_emoji_row(ix, &palette, cx))
                            .collect::<Vec<_>>()
                    },
                )
                .track_scroll(&self.emoji_scroll)
                .flex_1()
                .px_2()
                .into_any_element()
            });
        div()
            .absolute()
            .bottom_2()
            .left_2()
            .right_2()
            .flex()
            .justify_center()
            .child(
                div()
                    .relative()
                    .top(px(12. * (1. - shown)))
                    .opacity(shown)
                    .child(picker)
                    .children(crate::motion::inert(self.emoji.is_none())),
            )
            .into_any_element()
    }

    fn render_emoji_row(&self, ix: usize, palette: &Palette, cx: &Context<Self>) -> AnyElement {
        let hover = palette.accent;
        match self.emoji_rows.get(ix) {
            Some(EmojiRow::Heading(section)) => div()
                .h(px(HEADING))
                .flex()
                .items_end()
                .pb_1()
                .px_1()
                .t_meta()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.muted_foreground)
                .child(section_name(*section))
                .into_any_element(),
            Some(EmojiRow::Emojis(emojis)) => div()
                .h(px(CELL))
                .flex()
                .children(emojis.iter().map(|&emoji| {
                    let name = emojis::get(emoji).map_or(emoji, |e| e.name());
                    gpui_base::Button::new(gpui::ElementId::Name(
                        format!("emoji-{ix}-{emoji}").into(),
                    ))
                    .accessibility_label(name.to_owned())
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(CELL))
                    .rounded(px(8.))
                    .text_xl()
                    .cursor_pointer()
                    .hover_fade(gpui::transparent_black(), hover)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.pick_emoji(emoji, window, cx)),
                    )
                    .child(emoji)
                }))
                .into_any_element(),
            None => div().into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emojis_in(rows: Vec<EmojiRow>) -> Vec<&'static str> {
        rows.into_iter()
            .flat_map(|row| match row {
                EmojiRow::Emojis(e) => e,
                EmojiRow::Heading(_) => Vec::new(),
            })
            .collect()
    }

    #[test]
    fn every_group_shows_and_names_find_emojis() {
        let all = emoji_rows("", &[], None);
        let headings = all
            .iter()
            .filter(|r| matches!(r, EmojiRow::Heading(_)))
            .count();
        assert_eq!(headings, emojis::Group::iter().count());
        let found = emojis_in(emoji_rows("thumbs up", &[], None));
        assert!(found.contains(&"👍"), "{found:?}");
        assert!(emoji_rows("no such emoji at all", &[], None).is_empty());
    }

    #[test]
    fn recent_emoji_come_first_and_tones_apply() {
        let rows = emoji_rows("", &["🎉".to_owned()], None);
        assert!(matches!(
            rows.first(),
            Some(EmojiRow::Heading(Section::Recent))
        ));
        assert!(matches!(rows.get(1), Some(EmojiRow::Emojis(e)) if e == &["🎉"]));
        let found = emojis_in(emoji_rows("thumbs up", &[], Some(5)));
        assert!(found.contains(&"👍🏿"), "{found:?}");
    }
}
