//! The emoji picker: every emoji, by group or by name, to react to a
//! message with or to write in the composer.

use std::rc::Rc;

use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, Window, div, px, size,
};
use gpui_base::v_virtual_list;

use super::ConfluxApp;
use crate::icons::Icon;
use crate::theme::Palette;
use crate::widgets::{icon_button_in, text_field};

/// Emojis in a row of the picker.
const PER_ROW: usize = 8;
/// Height of a row of emojis.
const CELL: f32 = 40.;
/// Height of a group's heading.
const HEADING: f32 = 28.;
/// Width the picker's rows are laid out for.
const WIDTH: f32 = PER_ROW as f32 * CELL + 16.;

/// What a picked emoji is for.
#[derive(Clone, PartialEq)]
pub(super) enum EmojiTarget {
    /// A reaction to the message with this id.
    Reaction(String),
    /// Text in the composer.
    Composer,
}

/// A row of the picker.
pub(super) enum EmojiRow {
    Heading(&'static str),
    Emojis(Vec<&'static str>),
}

/// The emojis offered: those of Emoji 14.0 and before, which the fonts of
/// the platforms Conflux runs on draw.
fn offered() -> impl Iterator<Item = &'static emojis::Emoji> {
    emojis::iter().filter(|e| e.emoji_version() <= emojis::EmojiVersion::new(14, 0))
}

fn group_name(group: emojis::Group) -> &'static str {
    use emojis::Group::*;
    match group {
        SmileysAndEmotion => "Smileys and emotion",
        PeopleAndBody => "People and body",
        AnimalsAndNature => "Animals and nature",
        FoodAndDrink => "Food and drink",
        TravelAndPlaces => "Travel and places",
        Activities => "Activities",
        Objects => "Objects",
        Symbols => "Symbols",
        Flags => "Flags",
    }
}

/// The rows for what the user typed: every group, or what matches.
pub(super) fn emoji_rows(query: &str) -> Vec<EmojiRow> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut rows = Vec::new();
    if words.is_empty() {
        for group in emojis::Group::iter() {
            let found: Vec<&'static str> = offered()
                .filter(|e| e.group() == group)
                .map(|e| e.as_str())
                .collect();
            if found.is_empty() {
                continue;
            }
            rows.push(EmojiRow::Heading(group_name(group)));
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
        .map(|e| e.as_str())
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
            });
            self.emoji_rows = Rc::new(emoji_rows(""));
        }
        cx.notify();
    }

    /// The user typed in the picker's search field.
    pub(super) fn emoji_query_changed(&mut self, cx: &mut Context<Self>) {
        let query = self.emoji_input.read(cx).value().to_string();
        self.emoji_rows = Rc::new(emoji_rows(&query));
        cx.notify();
    }

    fn pick_emoji(&mut self, emoji: &'static str, window: &mut Window, cx: &mut Context<Self>) {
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
    pub(super) fn render_emoji_picker(
        &self,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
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
        let title = match self.emoji {
            Some(EmojiTarget::Reaction(_)) => "React",
            _ => "Emoji",
        };
        div()
            .absolute()
            .bottom_2()
            .left_2()
            .right_2()
            .flex()
            .justify_center()
            .child(
                div()
                    .id("emoji-picker")
                    .flex()
                    .flex_col()
                    .w_full()
                    .max_w(px(WIDTH + 8.))
                    .h(px(340.))
                    .rounded(px(12.))
                    .border_1()
                    .border_color(palette.border)
                    .bg(palette.surface)
                    .shadow_lg()
                    .occlude()
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .gap_2()
                            .p_2()
                            .child(div().flex_1().child(text_field(
                                "emoji-search",
                                title,
                                &self.emoji_input,
                                palette,
                                window,
                                cx,
                            )))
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
                    .child(if empty {
                        div()
                            .flex_1()
                            .p_4()
                            .text_sm()
                            .text_color(palette.muted_foreground)
                            .child("No emoji has that name.")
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
                        .flex_1()
                        .px_2()
                        .into_any_element()
                    }),
            )
            .into_any_element()
    }

    fn render_emoji_row(&self, ix: usize, palette: &Palette, cx: &Context<Self>) -> AnyElement {
        let hover = palette.accent;
        match self.emoji_rows.get(ix) {
            Some(EmojiRow::Heading(name)) => div()
                .h(px(HEADING))
                .flex()
                .items_end()
                .pb_1()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.muted_foreground)
                .child(*name)
                .into_any_element(),
            Some(EmojiRow::Emojis(emojis)) => div()
                .h(px(CELL))
                .flex()
                .children(emojis.iter().map(|&emoji| {
                    let name = emojis::get(emoji).map_or(emoji, |e| e.name());
                    gpui_base::Button::new(gpui::ElementId::Name(format!("emoji-{emoji}").into()))
                        .accessibility_label(name.to_owned())
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(CELL))
                        .rounded(px(8.))
                        .text_xl()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.pick_emoji(emoji, window, cx)
                        }))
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

    #[test]
    fn every_group_shows_and_names_find_emojis() {
        let all = emoji_rows("");
        let headings = all
            .iter()
            .filter(|r| matches!(r, EmojiRow::Heading(_)))
            .count();
        assert_eq!(headings, emojis::Group::iter().count());
        let found: Vec<&str> = emoji_rows("thumbs up")
            .into_iter()
            .flat_map(|row| match row {
                EmojiRow::Emojis(e) => e,
                EmojiRow::Heading(_) => Vec::new(),
            })
            .collect();
        assert!(found.contains(&"👍"), "{found:?}");
        assert!(emoji_rows("no such emoji at all").is_empty());
    }
}
