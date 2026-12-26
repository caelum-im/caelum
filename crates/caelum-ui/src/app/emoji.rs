// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The emoji picker: every emoji, by group or by name, to react to a
//!message with or to write in the composer, and the custom emoji and
//! stickers of the conversation's image packs (Matrix) or the account's
//! own sticker packs (XMPP).

use std::rc::Rc;

use crate::layout::target_size;
use crate::theme::space;
use crate::zoom::px;
use caelum_core::{ImagePack, PackChange, PackImage};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, ScrollStrategy, SharedString, Styled as _, Subscription, Window, div, size,
};
use gpui_base::input::{Input, InputBase, InputEvent, InputState};
use gpui_base::{VirtualListScrollHandle, v_virtual_list};

use super::CaelumApp;
use super::packs::PackEditor;
use super::setup::new_field;
use crate::PlatformHooks;
use crate::icons::{Icon, icon};
use crate::ime::Field;
use crate::motion::HoverFadeExt as _;
use crate::theme::{Palette, Type as _};
use crate::widgets::{icon_button_in, with_tooltip};

/// Emojis in a row of the picker.
pub(super) const MAX_COLUMNS: usize = 8;
/// Height of a row of emojis.
const CELL: f32 = 44.;
/// Side of a custom emoji in its cell.
const CUSTOM: f32 = 28.;
/// Height of a row of stickers, which take two emojis' room.
const STICKER_CELL: f32 = 2. * CELL;
/// Side of a sticker in its cell.
const STICKER: f32 = 76.;
/// Height of a group's heading.
const HEADING: f32 = 28.;
/// Height of the heading of a pack with buttons to change it.
const OWN_HEADING: f32 = 36.;
/// Side of those buttons.
const PACK_BUTTON: f32 = OWN_HEADING - 4.;
/// From the edge that the field and the cells share to what is in them,
/// where the headings start too.
const CONTENT: f32 = 12.;
// Two 8px gutters outside, then 8px of padding and a 1px border per side.
const GRID_INSET: f32 = 18.;
fn columns_for(pane: f32) -> usize {
    (((pane - 16. - GRID_INSET) / CELL) as usize).clamp(1, MAX_COLUMNS)
}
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
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Section {
    Recent,
    /// The pack at this place in the conversation's packs.
    Pack(usize),
    Group(emojis::Group),
}

/// A custom emoji or sticker: its pack's place among the conversation's,
/// and its own in the pack.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Custom {
    pack: usize,
    image: usize,
}

/// A row of the picker.
pub(super) enum EmojiRow {
    Heading(Section),
    Emojis(Vec<&'static str>),
    /// Custom emoji, as large as emojis.
    Custom(Vec<Custom>),
    /// Stickers, larger.
    Stickers(Vec<Custom>),
}

/// The emojis offered: those of Emoji 14.0 and before, which the fonts of
/// the platforms Caelum runs on draw.
fn offered() -> impl Iterator<Item = &'static emojis::Emoji> {
    emojis::iter().filter(|e| e.emoji_version() <= emojis::EmojiVersion::new(14, 0))
}

fn section_name(section: Section, packs: &[ImagePack]) -> SharedString {
    use emojis::Group::*;
    match section {
        Section::Recent => "Recently used".into(),
        Section::Pack(ix) => packs
            .get(ix)
            .map_or_else(|| "Custom emoji".into(), |pack| pack.name.clone().into()),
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
        }
        .into(),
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

/// The rows for what the user typed: those used lately, the custom emoji
/// of each pack and every group, or what matches. With `stickers`, the
/// stickers of each pack instead.
pub(super) fn emoji_rows(
    query: &str,
    recent: &[String],
    tone: Option<u8>,
    columns: usize,
    packs: &[ImagePack],
    stickers: bool,
) -> Vec<EmojiRow> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut rows = Vec::new();
    // The custom emoji or stickers of each pack that match.
    let custom = packs.iter().enumerate().map(|(pack, found)| {
        let images = found
            .images
            .iter()
            .enumerate()
            .filter(|(_, image)| {
                (if stickers {
                    image.sticker
                } else {
                    image.emoticon
                }) && matches(image, &words)
            })
            .map(|(image, _)| Custom { pack, image })
            .collect::<Vec<_>>();
        (pack, images)
    });
    if stickers {
        let columns = (columns / 2).max(1);
        for (pack, found) in custom.filter(|(_, found)| !found.is_empty()) {
            if words.is_empty() {
                rows.push(EmojiRow::Heading(Section::Pack(pack)));
            }
            rows.extend(
                found
                    .chunks(columns)
                    .map(|c| EmojiRow::Stickers(c.to_vec())),
            );
        }
        return rows;
    }
    if words.is_empty() {
        let recent: Vec<&'static str> = recent
            .iter()
            .filter_map(|e| emojis::get(e))
            .map(|e| e.as_str())
            .take(columns * 2)
            .collect();
        if !recent.is_empty() {
            rows.push(EmojiRow::Heading(Section::Recent));
            rows.extend(recent.chunks(columns).map(|c| EmojiRow::Emojis(c.to_vec())));
        }
        for (pack, found) in custom.filter(|(_, found)| !found.is_empty()) {
            rows.push(EmojiRow::Heading(Section::Pack(pack)));
            rows.extend(found.chunks(columns).map(|c| EmojiRow::Custom(c.to_vec())));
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
            rows.extend(found.chunks(columns).map(|c| EmojiRow::Emojis(c.to_vec())));
        }
        return rows;
    }
    let found: Vec<Custom> = custom.flat_map(|(_, found)| found).collect();
    rows.extend(found.chunks(columns).map(|c| EmojiRow::Custom(c.to_vec())));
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
    rows.extend(found.chunks(columns).map(|c| EmojiRow::Emojis(c.to_vec())));
    rows
}

/// Whether a custom emoji or sticker has every word in its shortcode or
/// in what it shows.
fn matches(image: &PackImage, words: &[String]) -> bool {
    let (shortcode, body) = (image.shortcode.to_lowercase(), image.body.to_lowercase());
    words
        .iter()
        .all(|word| shortcode.contains(word.as_str()) || body.contains(word.as_str()))
}

/// The picker's search field and what it lists.
pub(super) struct EmojiPicker {
    pub input: Entity<InputState>,
    pub rows: Rc<Vec<EmojiRow>>,
    /// The conversation's custom emoji and stickers, as the rows were laid
    /// out from them.
    pub packs: Rc<Vec<ImagePack>>,
    /// It shows stickers rather than emoji.
    pub stickers: bool,
    /// The pack being made or changed, in place of the list.
    pub editor: Option<PackEditor>,
    pub columns: usize,
    /// The list, to jump to a group.
    pub scroll: VirtualListScrollHandle,
}

impl EmojiPicker {
    pub fn new(hooks: &PlatformHooks, window: &mut Window, cx: &mut Context<CaelumApp>) -> Self {
        Self {
            input: new_field("Search emoji", Field::Prose, hooks, window, cx),
            rows: Default::default(),
            packs: Default::default(),
            stickers: false,
            editor: None,
            columns: MAX_COLUMNS,
            scroll: VirtualListScrollHandle::new(),
        }
    }

    pub fn subscription(&self, cx: &mut Context<CaelumApp>) -> Subscription {
        cx.subscribe(&self.input, |this, _, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                this.emoji_query_changed(cx);
            }
        })
    }
}

impl CaelumApp {
    /// Shows the picker for `target`, or hides it if it shows for that.
    pub(super) fn toggle_emoji(
        &mut self,
        target: EmojiTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open.emoji.as_ref() == Some(&target) {
            self.open.emoji = None;
        } else {
            self.open.emoji = Some(target);
            self.picker.stickers = false;
            self.picker.editor = None;
            self.chat.update(cx, |chat, _| chat.list_image_packs());
            self.picker.input.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.set_placeholder("Search emoji", window, cx);
                // On a phone the keyboard would cover the emojis.
                if !cfg!(target_os = "android") {
                    input.focus(window, cx);
                }
            });
            self.refresh_emoji(cx);
            self.picker.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }

    pub(super) fn fit_emoji(&mut self, pane: f32, cx: &mut Context<Self>) {
        let columns = columns_for(pane);
        if columns != self.picker.columns {
            self.picker.columns = columns;
            self.refresh_emoji(cx);
        }
    }

    /// Lays the picker's rows out again for what is typed and chosen.
    fn refresh_emoji(&mut self, cx: &mut Context<Self>) {
        let query = self.picker.input.read(cx).value().to_string();
        let chat = self.chat.read(cx);
        self.picker.packs = Rc::new(chat.image_packs().to_vec());
        self.picker.rows = Rc::new(emoji_rows(
            &query,
            chat.recent_emoji(),
            chat.skin_tone(),
            self.picker.columns,
            &self.picker.packs,
            self.picker.stickers,
        ));
    }

    /// Takes in the conversation's packs, when they arrive or change while
    /// the picker shows.
    pub(super) fn follow_image_packs(&mut self, cx: &mut Context<Self>) {
        if self.open.emoji.is_some()
            && self.chat.read(cx).image_packs() != self.picker.packs.as_slice()
        {
            self.refresh_emoji(cx);
            self.follow_edited_pack(cx);
        }
    }

    /// Whether the picker can switch to stickers: it writes in the composer,
    /// and a pack of the conversation has some or the user can add some.
    fn offers_stickers(&self, cx: &Context<Self>) -> bool {
        self.open.emoji == Some(EmojiTarget::Composer)
            && (self.chat.read(cx).can_create_packs()
                || self
                    .picker
                    .packs
                    .iter()
                    .any(|pack| pack.images.iter().any(|image| image.sticker)))
    }

    /// Switches between emoji and stickers.
    pub(super) fn toggle_stickers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker.stickers = !self.picker.stickers;
        self.picker.editor = None;
        let placeholder = if self.picker.stickers {
            "Search stickers"
        } else {
            "Search emoji"
        };
        self.picker.input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx)
        });
        self.refresh_emoji(cx);
        self.picker.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    /// The user typed in the picker's search field.
    pub(super) fn emoji_query_changed(&mut self, cx: &mut Context<Self>) {
        self.refresh_emoji(cx);
        self.picker.scroll.scroll_to_item(0, ScrollStrategy::Top);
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
        match self.open.emoji.take() {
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

    /// Writes a custom emoji in the composer as its `:shortcode:`, reacts
    /// with it, or sends a sticker.
    fn pick_custom(&mut self, custom: Custom, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pack) = self.picker.packs.get(custom.pack) else {
            return;
        };
        let Some(image) = pack.images.get(custom.image) else {
            return;
        };
        let (pack, image) = (pack.id.clone(), image.clone());
        let target = self.open.emoji.take();
        if self.picker.stickers {
            self.chat
                .update(cx, |chat, _| chat.send_sticker(pack, image.shortcode));
        } else {
            match target {
                Some(EmojiTarget::Reaction(id)) => self.react(id, image.key, cx),
                Some(EmojiTarget::Composer) => {
                    let text = format!(":{}:", image.shortcode);
                    self.composer.update(cx, |composer, cx| {
                        composer.replace(&text, window, cx);
                        composer.focus(window, cx);
                    });
                }
                None => {}
            }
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
        let grid_width = self.picker.columns as f32 * CELL;
        let chat = self.chat.read(cx);
        let can_create = chat.can_create_packs();
        let own_stickers = chat.capabilities().own_stickers;
        let sizes = Rc::new(
            self.picker
                .rows
                .iter()
                .map(|row| match row {
                    EmojiRow::Heading(section) => {
                        let height = match self.pack_with_buttons(*section) {
                            Some(_) => OWN_HEADING,
                            None => HEADING,
                        };
                        size(px(grid_width), px(height))
                    }
                    EmojiRow::Emojis(_) | EmojiRow::Custom(_) => size(px(grid_width), px(CELL)),
                    EmojiRow::Stickers(_) => size(px(grid_width), px(STICKER_CELL)),
                })
                .collect::<Vec<_>>(),
        );
        let empty = self.picker.rows.is_empty();
        let listed = self.chat.read(cx).image_packs_listed();
        let no_stickers = self.picker.stickers
            && can_create
            && self.picker.input.read(cx).value().trim().is_empty();
        let label = match self.open.emoji {
            _ if self.picker.stickers => "Search stickers",
            Some(EmojiTarget::Reaction(_)) => "Search emoji to react with",
            _ => "Search emoji",
        };
        let focused = self
            .picker
            .input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let ring = palette.ring;
        let hover = palette.accent;
        let tone = self.chat.read(cx).skin_tone().unwrap_or(0) as usize;
        // Where each section starts, for the tabs.
        let sections: Vec<(Section, usize)> = self
            .picker
            .rows
            .iter()
            .enumerate()
            .filter_map(|(ix, row)| match row {
                EmojiRow::Heading(section) => Some((*section, ix)),
                _ => None,
            })
            .collect();
        let pictures = self.chat.read(cx).active();
        let tabs = (!sections.is_empty() && self.picker.editor.is_none()).then(|| {
            // Balance two rows on small phones instead of orphaning the last tab.
            let count = sections.len();
            let per_row = if grid_width >= 34. * count as f32 {
                count
            } else {
                count.div_ceil(2)
            };
            let tab_width = (grid_width / per_row as f32).floor();
            div()
                .flex()
                .justify_center()
                .flex_wrap()
                .px_2()
                .pb_1()
                .border_b_1()
                .border_color(palette.border)
                .children(sections.into_iter().map(|(section, ix)| {
                    let name = section_name(section, &self.picker.packs);
                    let tab = crate::widgets::Button::new(gpui::ElementId::Name(
                        format!("emoji-tab-{ix}").into(),
                    ))
                    .accessibility_label(name.clone())
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(tab_width))
                    .h(crate::widgets::target_size(40.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .hover_fade(gpui::transparent_black(), hover)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.picker.scroll.scroll_to_item(ix, ScrollStrategy::Top);
                        cx.notify();
                    }))
                    .child(match section {
                        Section::Recent => {
                            icon(Icon::Clock, 16., palette.muted_foreground).into_any_element()
                        }
                        Section::Group(group) => div()
                            // layout: the emoji is a picture
                            .text_base()
                            .child(group_glyph(group))
                            .into_any_element(),
                        // The pack's picture, or its first image's.
                        Section::Pack(pack) => self
                            .picker
                            .packs
                            .get(pack)
                            .and_then(|pack| {
                                pack.avatar
                                    .as_deref()
                                    .or(pack.images.first().map(|image| image.key.as_str()))
                            })
                            .and_then(|key| pictures?.avatar_image(Some(key)))
                            .map_or_else(
                                || {
                                    icon(Icon::FaceSlightlySmiling, 16., palette.muted_foreground)
                                        .into_any_element()
                                },
                                |picture| picture.contain(20., 20.).into_any_element(),
                            ),
                    });
                    with_tooltip(tab, name)
                }))
        });
        // The editor of a pack has its own.
        let bar = self.picker.editor.is_none().then(|| {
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
                        .h(crate::widgets::target_size(36.))
                        .px_3()
                        .rounded(px(10.))
                        .border_1()
                        .border_color(palette.muted)
                        .bg(palette.muted)
                        .text_color(palette.foreground)
                        .t_body()
                        .styles(move |s| s.focused(move |f| f.border_color(ring)))
                        .child(icon(Icon::Search, 16., palette.muted_foreground))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.picker.input))
                                .child(crate::widgets::touch_handles(&self.picker.input, palette)),
                        ),
                )
                .when(can_create, |d| {
                    d.child(
                        icon_button_in(
                            "pack-new",
                            Icon::Plus,
                            18.,
                            palette.muted_foreground,
                            "New pack",
                            palette,
                            cx.listener(|this, _, window, cx| this.edit_pack(None, window, cx)),
                        )
                        .size(crate::widgets::target_size(36.))
                        .rounded(px(10.)),
                    )
                })
                .when(self.offers_stickers(cx), |d| {
                    let (glyph, tip) = if self.picker.stickers {
                        (Icon::FaceSlightlySmiling, "Emoji")
                    } else {
                        (Icon::Sticker, "Stickers")
                    };
                    d.child(
                        icon_button_in(
                            "emoji-stickers",
                            glyph,
                            18.,
                            palette.muted_foreground,
                            tip,
                            palette,
                            cx.listener(|this, _, window, cx| this.toggle_stickers(window, cx)),
                        )
                        .size(crate::widgets::target_size(36.))
                        .rounded(px(10.)),
                    )
                })
                .when(!self.picker.stickers, |d| {
                    d.child(with_tooltip(
                        crate::widgets::Button::new("skin-tone")
                            .accessibility_label("Skin tone")
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(crate::widgets::target_size(36.))
                            .rounded(px(10.))
                            // layout: the emoji is a picture
                            .text_lg()
                            .cursor_pointer()
                            .hover_fade(gpui::transparent_black(), hover)
                            .on_click(cx.listener(|this, _, _, cx| this.cycle_skin_tone(cx)))
                            .child(TONES[tone.min(5)]),
                        "Skin tone",
                    ))
                })
                .child(
                    icon_button_in(
                        "emoji-close",
                        Icon::X,
                        16.,
                        palette.muted_foreground,
                        "Close",
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.open.emoji = None;
                            cx.notify();
                        }),
                    )
                    .size(crate::widgets::target_size(36.))
                    .rounded(px(10.)),
                )
        });
        let picker = div()
            .id("emoji-picker")
            .flex()
            .flex_col()
            .w_full()
            .h_full()
            .rounded(px(14.))
            .border_1()
            .border_color(palette.border)
            .bg(palette.elevated)
            .shadow_lg()
            .occlude()
            .children(bar)
            .children(tabs)
            .child(if let Some(editor) = &self.picker.editor {
                self.render_pack_editor(editor, palette, window, cx)
            } else if empty {
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .p_4()
                    .child(icon(
                        if no_stickers {
                            Icon::Sticker
                        } else {
                            Icon::SearchX
                        },
                        22.,
                        palette.muted_foreground,
                    ))
                    .child(
                        div()
                            .t_small()
                            .text_center()
                            .text_color(palette.muted_foreground)
                            .child(if no_stickers && !listed {
                                "Loading your stickers…"
                            } else if no_stickers && !own_stickers {
                                "This room has no stickers yet. Make a pack of pictures, for \
                                 everyone in it to use."
                            } else if no_stickers {
                                "You have no stickers yet. Make a pack, or add the one of a \
                                 sticker someone sent you from its menu."
                            } else if self.picker.stickers {
                                "No sticker has that name."
                            } else {
                                "No emoji has that name."
                            }),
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
                .track_scroll(&self.picker.scroll)
                .flex_1()
                .px_2()
                .into_any_element()
            });
        div()
            .absolute()
            .top_2()
            .bottom_2()
            .items_end()
            .left_2()
            .right_2()
            .flex()
            .justify_center()
            .child(
                div()
                    .relative()
                    .w(px(grid_width + GRID_INSET))
                    .max_w_full()
                    .h(px(388.))
                    .max_h_full()
                    .top(px(12. * (1. - shown)))
                    .opacity(shown)
                    .child(picker)
                    .children(crate::motion::inert(self.open.emoji.is_none())),
            )
            .into_any_element()
    }

    fn render_emoji_row(&self, ix: usize, palette: &Palette, cx: &Context<Self>) -> AnyElement {
        let hover = palette.accent;
        match self.picker.rows.get(ix) {
            Some(EmojiRow::Heading(section))
                if let Some(pack) = self.pack_with_buttons(*section) =>
            {
                self.render_pack_heading(ix, pack, palette, cx)
            }
            Some(EmojiRow::Heading(section)) => div()
                .h(px(HEADING))
                .flex()
                .items_end()
                .pb_1()
                .px(px(CONTENT))
                .t_meta()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.muted_foreground)
                .truncate()
                .child(section_name(*section, &self.picker.packs))
                .into_any_element(),
            Some(EmojiRow::Emojis(emojis)) => div()
                .h(px(CELL))
                .flex()
                .children(emojis.iter().map(|&emoji| {
                    let name = emojis::get(emoji).map_or(emoji, |e| e.name());
                    crate::widgets::Button::new(gpui::ElementId::Name(
                        format!("emoji-{ix}-{emoji}").into(),
                    ))
                    .accessibility_label(name.to_owned())
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(CELL))
                    .rounded(px(8.))
                    // layout: the emoji is a picture
                    .text_xl()
                    .cursor_pointer()
                    .hover_fade(gpui::transparent_black(), hover)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.pick_emoji(emoji, window, cx)),
                    )
                    .child(emoji)
                }))
                .into_any_element(),
            Some(EmojiRow::Custom(cells)) => self.render_custom_row(ix, cells, false, palette, cx),
            Some(EmojiRow::Stickers(cells)) => self.render_custom_row(ix, cells, true, palette, cx),
            None => div().into_any_element(),
        }
    }

    /// The pack a section lists, when there is something to do with it.
    fn pack_with_buttons(&self, section: Section) -> Option<&ImagePack> {
        let Section::Pack(ix) = section else {
            return None;
        };
        self.picker
            .packs
            .get(ix)
            .filter(|pack| pack.can_edit || pack.everywhere.is_some())
    }

    /// The heading of a pack, with buttons to change it and to use it in
    /// every conversation.
    fn render_pack_heading(
        &self,
        ix: usize,
        pack: &ImagePack,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let everywhere = pack.everywhere.map(|on| {
            let id = pack.id.clone();
            let (color, label) = match on {
                true => (palette.primary, "Stop using in all rooms"),
                false => (palette.muted_foreground, "Use in all rooms"),
            };
            icon_button_in(
                ("pack-everywhere", ix),
                Icon::Globe,
                16.,
                color,
                label,
                palette,
                cx.listener(move |this, _, _, cx| {
                    let change = PackChange::UseEverywhere(!on);
                    this.chat
                        .update(cx, |chat, _| chat.change_pack(id.clone(), change));
                }),
            )
            .size(px(PACK_BUTTON))
            .rounded(px(8.))
        });
        let edit = pack.can_edit.then(|| {
            let id = pack.id.clone();
            icon_button_in(
                ("pack-edit", ix),
                Icon::Pencil,
                16.,
                palette.muted_foreground,
                "Change pack",
                palette,
                cx.listener(move |this, _, window, cx| {
                    let packs = this.picker.packs.clone();
                    let pack = packs.iter().find(|pack| pack.id == id);
                    if pack.is_some() {
                        this.edit_pack(pack, window, cx);
                    }
                }),
            )
            .size(px(PACK_BUTTON))
            .rounded(px(8.))
        });
        div()
            .h(px(OWN_HEADING))
            .w_full()
            .flex()
            .items_center()
            .gap_1()
            .pl(px(CONTENT))
            // Its last button under the one that closes the picker.
            .pr((target_size(space::FIELD) - px(PACK_BUTTON)) / 2.)
            .t_meta()
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette.muted_foreground)
            .child(div().flex_1().min_w_0().truncate().child(pack.name.clone()))
            .children(everywhere)
            .children(edit)
            .into_any_element()
    }

    /// A row of custom emoji, or of stickers, larger.
    fn render_custom_row(
        &self,
        ix: usize,
        cells: &[Custom],
        stickers: bool,
        palette: &Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let hover = palette.accent;
        let (cell, side) = if stickers {
            (STICKER_CELL, STICKER)
        } else {
            (CELL, CUSTOM)
        };
        let account = self.chat.read(cx).active();
        div()
            .h(px(cell))
            .flex()
            .children(cells.iter().filter_map(|&custom| {
                let image = self
                    .picker
                    .packs
                    .get(custom.pack)?
                    .images
                    .get(custom.image)?;
                let name = format!(":{}:", image.shortcode);
                let shown = match account.and_then(|a| a.avatar_image(Some(&image.key))) {
                    Some(picture) => picture.contain(side, side).into_any_element(),
                    None => div()
                        .t_meta()
                        .text_color(palette.muted_foreground)
                        .truncate()
                        .child(name.clone())
                        .into_any_element(),
                };
                let button = crate::widgets::Button::new(gpui::ElementId::Name(
                    format!("custom-{ix}-{}-{}", custom.pack, custom.image).into(),
                ))
                .accessibility_label(name.clone())
                .flex()
                .items_center()
                .justify_center()
                .size(px(cell))
                .overflow_hidden()
                .rounded(px(8.))
                .cursor_pointer()
                .hover_fade(gpui::transparent_black(), hover)
                .on_click(
                    cx.listener(move |this, _, window, cx| this.pick_custom(custom, window, cx)),
                )
                .child(shown);
                Some(with_tooltip(button, name).into_any_element())
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emojis_in(rows: Vec<EmojiRow>) -> Vec<&'static str> {
        rows.into_iter()
            .flat_map(|row| match row {
                EmojiRow::Emojis(e) => e,
                _ => Vec::new(),
            })
            .collect()
    }

    /// The custom emoji, or with `stickers` the stickers, in `rows`, by
    /// shortcode, each row's apart.
    fn custom_in(rows: &[EmojiRow], packs: &[ImagePack], stickers: bool) -> Vec<Vec<String>> {
        rows.iter()
            .filter_map(|row| match row {
                EmojiRow::Custom(cells) if !stickers => Some(cells),
                EmojiRow::Stickers(cells) if stickers => Some(cells),
                _ => None,
            })
            .map(|cells| {
                cells
                    .iter()
                    .map(|c| packs[c.pack].images[c.image].shortcode.clone())
                    .collect()
            })
            .collect()
    }

    fn image(shortcode: &str, emoticon: bool, sticker: bool) -> PackImage {
        PackImage {
            shortcode: shortcode.into(),
            body: format!("{shortcode} picture"),
            key: format!("mxc://example.org/{shortcode}"),
            emoticon,
            sticker,
        }
    }

    fn packs() -> Vec<ImagePack> {
        vec![
            ImagePack {
                id: "!a:example.org/".into(),
                name: "Blobs".into(),
                avatar: None,
                images: vec![
                    image("blob", true, true),
                    image("blobcat", true, true),
                    image("blobwave", true, true),
                ],
                can_edit: true,
                everywhere: Some(false),
            },
            ImagePack {
                id: "!b:example.org/stickers".into(),
                name: "Cats".into(),
                avatar: None,
                images: vec![image("catjam", false, true)],
                can_edit: false,
                everywhere: None,
            },
        ]
    }

    #[test]
    fn packs_come_after_recent_emoji_and_stickers_apart() {
        let packs = packs();
        let rows = emoji_rows("", &["🎉".to_owned()], None, 2, &packs, false);
        let headings: Vec<Section> = rows
            .iter()
            .filter_map(|r| match r {
                EmojiRow::Heading(section) => Some(*section),
                _ => None,
            })
            .take(3)
            .collect();
        // The sticker-only pack has no custom emoji to offer.
        assert_eq!(
            headings,
            [
                Section::Recent,
                Section::Pack(0),
                Section::Group(emojis::Group::SmileysAndEmotion)
            ]
        );
        assert_eq!(
            custom_in(&rows, &packs, false),
            [vec!["blob", "blobcat"], vec!["blobwave"]]
        );
        assert_eq!(section_name(Section::Pack(0), &packs), "Blobs");

        // Stickers take two emojis' room.
        let stickers = emoji_rows("", &[], None, 4, &packs, true);
        assert!(matches!(
            stickers.first(),
            Some(EmojiRow::Heading(Section::Pack(0)))
        ));
        assert_eq!(
            custom_in(&stickers, &packs, true),
            [vec!["blob", "blobcat"], vec!["blobwave"], vec!["catjam"]]
        );
        assert!(custom_in(&stickers, &packs, false).is_empty());
    }

    #[test]
    fn searching_finds_custom_emoji_by_shortcode_or_picture() {
        let packs = packs();
        let rows = emoji_rows("cat", &[], None, MAX_COLUMNS, &packs, false);
        assert_eq!(custom_in(&rows, &packs, false), [vec!["blobcat"]]);
        assert!(
            emojis_in(emoji_rows("cat", &[], None, MAX_COLUMNS, &packs, false)).contains(&"🐱")
        );
        let rows = emoji_rows("wave picture", &[], None, MAX_COLUMNS, &packs, true);
        assert_eq!(custom_in(&rows, &packs, true), [vec!["blobwave"]]);
        assert!(!rows.iter().any(|r| matches!(r, EmojiRow::Heading(_))));
    }

    #[test]
    fn every_group_shows_and_names_find_emojis() {
        let all = emoji_rows("", &[], None, MAX_COLUMNS, &[], false);
        let headings = all
            .iter()
            .filter(|r| matches!(r, EmojiRow::Heading(_)))
            .count();
        assert_eq!(headings, emojis::Group::iter().count());
        let found = emojis_in(emoji_rows("thumbs up", &[], None, MAX_COLUMNS, &[], false));
        assert!(found.contains(&"👍"), "{found:?}");
        assert!(emoji_rows("no such emoji at all", &[], None, MAX_COLUMNS, &[], false).is_empty());
    }

    #[test]
    fn resizing_keeps_all_emojis_and_every_cell_inside_the_sheet() {
        let all = emojis_in(emoji_rows("", &[], None, MAX_COLUMNS, &[], false));
        for pane in [320., 356., 390., 700.] {
            let columns = columns_for(pane);
            assert!(columns as f32 * CELL + GRID_INSET + 16. <= pane);
            let rows = emoji_rows("", &[], None, columns, &[], false);
            assert!(
                rows.iter()
                    .all(|row| !matches!(row, EmojiRow::Emojis(cells) if cells.len() > columns))
            );
            assert_eq!(emojis_in(rows), all);
        }
    }

    #[test]
    fn recent_emoji_come_first_and_tones_apply() {
        let rows = emoji_rows("", &["🎉".to_owned()], None, MAX_COLUMNS, &[], false);
        assert!(matches!(
            rows.first(),
            Some(EmojiRow::Heading(Section::Recent))
        ));
        assert!(matches!(rows.get(1), Some(EmojiRow::Emojis(e)) if e == &["🎉"]));
        let found = emojis_in(emoji_rows(
            "thumbs up",
            &[],
            Some(5),
            MAX_COLUMNS,
            &[],
            false,
        ));
        assert!(found.contains(&"👍🏿"), "{found:?}");
    }
}
