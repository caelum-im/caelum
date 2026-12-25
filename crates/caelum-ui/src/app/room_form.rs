//! A room's settings that come as a form: what an XMPP room's server
//! offers its owners, or what each thing in a Matrix room takes.

use caelum_core::{RoomCommand, SettingsField, SettingsForm, SettingsInput, SettingsOption};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_base::input::{InputState, TextareaState};

use super::setup::new_field;
use super::{CaelumApp, action_chip};
use crate::icons::{Icon, icon};
use crate::ime::Field;
use crate::theme::{Palette, Type as _};
use crate::widgets::{
    ButtonKind, bare_text_field, button, icon_button_in, radio_list, radio_row, text_area,
    text_field_with,
};
use crate::zoom::px;

/// What the user set each field of the form to.
pub(super) struct RoomFormUi {
    /// The form it is for, as the server sent it.
    form: SettingsForm,
    entries: Vec<Entry>,
}

enum Entry {
    /// Nothing to set.
    Note,
    Switch(bool),
    Text(Entity<InputState>),
    Level(Entity<InputState>),
    /// A text to hide unless `shown`.
    Secret {
        input: Entity<InputState>,
        shown: bool,
    },
    Lines(Entity<TextareaState>),
    One(Option<String>),
    Several(Vec<String>),
}

impl Entry {
    fn new(
        input: &SettingsInput,
        app: &CaelumApp,
        window: &mut Window,
        cx: &mut Context<CaelumApp>,
    ) -> Self {
        match input {
            SettingsInput::Note | SettingsInput::Fixed(_) => Entry::Note,
            SettingsInput::Switch(on) => Entry::Switch(*on),
            SettingsInput::Text(text) => {
                let input = new_field("", Field::Prose, &app.hooks, window, cx);
                input.update(cx, |s, cx| s.set_value(text.clone(), window, cx));
                Entry::Text(input)
            }
            SettingsInput::Level(level) => {
                let input = new_field("", Field::Address, &app.hooks, window, cx);
                input.update(cx, |s, cx| s.set_value(level.to_string(), window, cx));
                Entry::Level(input)
            }
            SettingsInput::Secret(text) => {
                let input = cx.new(|cx| InputState::new(window, cx).masked(true));
                app.hooks.bind_input(&input, Field::Secret, window, cx);
                input.update(cx, |s, cx| s.set_value(text.clone(), window, cx));
                Entry::Secret {
                    input,
                    shown: false,
                }
            }
            SettingsInput::Lines(lines) => {
                let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 6));
                app.hooks.bind_input(&input, Field::Prose, window, cx);
                input.update(cx, |s, cx| s.set_value(lines.join("\n"), window, cx));
                Entry::Lines(input)
            }
            SettingsInput::One { chosen, .. } => Entry::One(chosen.clone()),
            SettingsInput::Several { chosen, .. } => Entry::Several(chosen.clone()),
        }
    }

    /// The values to set, if they are not what the field had.
    fn change(&self, was: &SettingsInput, cx: &gpui::App) -> Option<Vec<String>> {
        match (self, was) {
            (Entry::Switch(on), SettingsInput::Switch(was)) => {
                (on != was).then(|| vec![if *on { "1" } else { "0" }.to_owned()])
            }
            (Entry::Text(input) | Entry::Secret { input, .. }, was) => {
                let (SettingsInput::Text(was) | SettingsInput::Secret(was)) = was else {
                    return None;
                };
                let now = input.read(cx).value().to_string();
                (now != *was).then(|| vec![now])
            }
            (Entry::Level(input), SettingsInput::Level(was)) => {
                let now = input.read(cx).value().trim().to_owned();
                (now != was.to_string()).then(|| vec![now])
            }
            (Entry::Lines(input), SettingsInput::Lines(was)) => {
                let now: Vec<String> = input
                    .read(cx)
                    .value()
                    .lines()
                    .map(|line| line.trim().to_owned())
                    .filter(|line| !line.is_empty())
                    .collect();
                let was = was.iter().map(|line| line.trim()).filter(|l| !l.is_empty());
                (!was.eq(now.iter())).then_some(now)
            }
            (Entry::One(now), SettingsInput::One { chosen, .. }) => {
                (now != chosen).then(|| now.iter().cloned().collect())
            }
            (Entry::Several(now), SettingsInput::Several { chosen, .. }) => {
                let same = now.len() == chosen.len() && now.iter().all(|v| chosen.contains(v));
                (!same).then(|| now.clone())
            }
            _ => None,
        }
    }
}

impl RoomFormUi {
    /// Whether the user may set anything in it.
    fn editable(&self) -> bool {
        self.entries.iter().any(|e| !matches!(e, Entry::Note))
    }

    fn changes(&self, cx: &gpui::App) -> Vec<(String, Vec<String>)> {
        self.form
            .fields
            .iter()
            .zip(&self.entries)
            .filter_map(|(field, entry)| {
                Some((field.name.clone(), entry.change(&field.input, cx)?))
            })
            .collect()
    }
}

impl CaelumApp {
    /// Makes the inputs for a form that arrived, and drops those of one
    /// that closed.
    pub(super) fn follow_room_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = self
            .chat
            .read(cx)
            .room_form
            .as_ref()
            .and_then(|f| f.form.as_ref()?.as_ref().ok());
        if form == self.rooms.form.as_ref().map(|ui| &ui.form) {
            return;
        }
        let form = form.cloned();
        self.rooms.form = form.map(|form| RoomFormUi {
            entries: form
                .fields
                .iter()
                .map(|field| Entry::new(&field.input, self, window, cx))
                .collect(),
            form,
        });
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn set_room_test_text(
        &mut self,
        ix: usize,
        text: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(Entry::Text(input) | Entry::Level(input)) =
            self.rooms.form.as_ref().map(|f| &f.entries[ix])
        {
            input.update(cx, |s, cx| s.set_value(text, window, cx));
        }
    }

    pub(super) fn save_room_form(&mut self, cx: &mut Context<Self>) {
        let Some(ui) = &self.rooms.form else {
            return;
        };
        let changes = ui.changes(cx);
        self.chat.update(cx, |chat, cx| {
            let Some(form) = chat.room_form.as_mut().filter(|f| !f.saving) else {
                return;
            };
            if changes.is_empty() {
                chat.close_room_form(cx);
                return;
            }
            form.saving = true;
            form.error = None;
            let conversation = form.conversation.clone();
            chat.send_active(RoomCommand::SaveSettingsForm {
                conversation,
                changes,
            });
            cx.notify();
        });
    }

    /// Sets a field of the form from its control.
    fn set_room_field(&mut self, ix: usize, entry: Entry, cx: &mut Context<Self>) {
        if let Some(now) = self.rooms.form.as_mut().and_then(|f| f.entries.get_mut(ix)) {
            *now = entry;
        }
        cx.notify();
    }

    /// The dialog with the open room's settings.
    pub(super) fn render_room_form(
        &self,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let chat = self.chat.read(cx);
        let state = chat.room_form.as_ref()?;
        let name = chat
            .active()
            .and_then(|a| a.conversations.get(&state.conversation))
            .map_or_else(|| state.conversation.0.clone(), |c| c.name.clone());
        let line = |text: String, color| div().t_small().text_color(color).child(text);
        let body = match (&state.form, &self.rooms.form) {
            (Some(Err(error)), _) => div().child(line(
                format!("Couldn’t load the settings: {error}"),
                palette.destructive,
            )),
            (Some(Ok(_)), Some(ui)) => div()
                .flex()
                .flex_col()
                .gap_4()
                .children(
                    ui.form
                        .instructions
                        .clone()
                        .map(|text| line(text, palette.muted_foreground)),
                )
                .children(ui.form.fields.iter().zip(&ui.entries).enumerate().map(
                    |(ix, (field, entry))| {
                        self.render_room_field(ix, field, entry, palette, window, cx)
                    },
                )),
            _ => div().child(line(
                "Loading the settings…".into(),
                palette.muted_foreground,
            )),
        };
        let title = match chat.capabilities().room_settings {
            true => format!("Permissions in {name}"),
            false => format!("Settings of {name}"),
        };
        let ready = self.rooms.form.as_ref().is_some_and(|f| f.editable());
        let saving = state.saving;
        let overlay = div()
            .id("room-form-overlay")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center();
        Some(
            self.hooks
                .pad_dialog(overlay, 16.)
                .bg(gpui::black().opacity(0.5))
                .occlude()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .w_full()
                        .max_w(px(520.))
                        .max_h_full()
                        .p_5()
                        .rounded(px(12.))
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .shadow_lg()
                        .child(
                            div()
                                .flex_none()
                                .t_title()
                                .text_color(palette.foreground)
                                .child(title),
                        )
                        .child(
                            div()
                                .id("room-form")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .child(body),
                        )
                        .children(state.error.clone().map(|error| {
                            line(
                                format!("The room did not take the changes: {error}"),
                                palette.destructive,
                            )
                            .flex_none()
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .justify_end()
                                .gap_2()
                                .child(button(
                                    "room-form-cancel",
                                    if ready { "Cancel" } else { "Close" },
                                    ButtonKind::Ghost,
                                    palette,
                                    cx.listener(|this, _, _, cx| {
                                        this.chat.update(cx, |chat, cx| chat.close_room_form(cx));
                                    }),
                                ))
                                .when(ready, |d| {
                                    d.child(
                                        button(
                                            "room-form-save",
                                            if saving { "Saving…" } else { "Save" },
                                            ButtonKind::Primary,
                                            palette,
                                            cx.listener(|this, _, _, cx| this.save_room_form(cx)),
                                        )
                                        .disabled(saving),
                                    )
                                }),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_room_field(
        &self,
        ix: usize,
        field: &SettingsField,
        entry: &Entry,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let label = field.label.clone();
        let muted = palette.muted_foreground;
        let caption = |text: String| {
            div()
                .t_meta()
                .font_weight(FontWeight::MEDIUM)
                .text_color(muted)
                .child(text)
        };
        let beside = |label: String, control: AnyElement| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .t_small()
                        .text_color(palette.foreground)
                        .child(label),
                )
                .child(div().flex_none().child(control))
        };
        let control =
            match (entry, &field.input) {
                (Entry::Switch(on), _) => {
                    let on = *on;
                    // As a choice of its two sides, like everywhere in Caelum.
                    let side = |side: bool, name: &'static str| {
                        let mark = (on == side)
                            .then(|| icon(Icon::Check, 14., palette.primary_foreground));
                        action_chip(format!("room-field-{ix}-{name}"), name, mark, palette)
                            .when(on == side, |chip| {
                                chip.colors(palette.primary, palette.primary_hover)
                                    .press(palette.primary_pressed)
                                    .text_color(palette.primary_foreground)
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_room_field(ix, Entry::Switch(side), cx)
                            }))
                    };
                    beside(
                        label,
                        div()
                            .flex()
                            .gap_1()
                            .child(side(true, "On"))
                            .child(side(false, "Off"))
                            .into_any_element(),
                    )
                }
                (Entry::Level(input), _) => beside(
                    label.clone(),
                    div()
                        .w(px(72.))
                        .child(bare_text_field(
                            ("room-field", ix),
                            label,
                            input,
                            None,
                            false,
                            palette,
                            window,
                            cx,
                        ))
                        .into_any_element(),
                ),
                (_, SettingsInput::Fixed(value)) => {
                    let value = div().t_small().text_color(muted).child(value.clone());
                    // A long one, such as a list of servers, goes under it.
                    if matches!(&field.input, SettingsInput::Fixed(v) if v.len() > 16) {
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(caption(label))
                            .child(value)
                    } else {
                        beside(label, value.whitespace_nowrap().into_any_element())
                    }
                }
                (Entry::Text(input), _) => div().child(text_field_with(
                    ("room-field", ix),
                    label,
                    input,
                    None,
                    false,
                    palette,
                    window,
                    cx,
                )),
                (Entry::Secret { input, shown }, _) => {
                    let (input, shown) = (input.clone(), *shown);
                    let reveal = icon_button_in(
                        ("room-secret", ix),
                        if shown { Icon::EyeOff } else { Icon::Eye },
                        16.,
                        muted,
                        if shown { "Hide" } else { "Show" },
                        palette,
                        cx.listener({
                            let input = input.clone();
                            move |this, _, window, cx| {
                                input.update(cx, |s, cx| s.set_masked(shown, window, cx));
                                let entry = Entry::Secret {
                                    input: input.clone(),
                                    shown: !shown,
                                };
                                this.set_room_field(ix, entry, cx);
                            }
                        }),
                    );
                    div().child(text_field_with(
                        ("room-field", ix),
                        label,
                        &input,
                        Some(reveal.into_any_element()),
                        false,
                        palette,
                        window,
                        cx,
                    ))
                }
                (Entry::Lines(input), _) => div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(text_area(
                        ("room-field", ix),
                        label,
                        input,
                        palette,
                        window,
                        cx,
                    ))
                    .child(div().t_meta().text_color(muted).child("One on each line")),
                (Entry::One(chosen), SettingsInput::One { options, .. }) => {
                    div().flex().flex_col().gap_2().child(caption(label)).child(
                        radio_list().children(options.iter().enumerate().map(|(at, option)| {
                            let SettingsOption { value, label } = option.clone();
                            radio_row(
                                gpui::ElementId::Name(format!("room-field-{ix}-{at}").into()),
                                label,
                                "",
                                chosen.as_ref() == Some(&value),
                                palette,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.set_room_field(ix, Entry::One(Some(value.clone())), cx)
                                },
                            ))
                        })),
                    )
                }
                (Entry::Several(chosen), SettingsInput::Several { options, .. }) => div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(caption(label))
                    .child(div().flex().flex_wrap().gap_1().children(
                        options.iter().enumerate().map(|(at, option)| {
                            let on = chosen.contains(&option.value);
                            let mut toggled = chosen.clone();
                            match on {
                                true => toggled.retain(|v| *v != option.value),
                                false => toggled.push(option.value.clone()),
                            }
                            let mark =
                                on.then(|| icon(Icon::Check, 14., palette.primary_foreground));
                            action_chip(
                                format!("room-field-{ix}-{at}"),
                                option.label.clone(),
                                mark,
                                palette,
                            )
                            .when(on, |chip| {
                                chip.colors(palette.primary, palette.primary_hover)
                                    .press(palette.primary_pressed)
                                    .text_color(palette.primary_foreground)
                            })
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.set_room_field(ix, Entry::Several(toggled.clone()), cx)
                                },
                            ))
                        }),
                    )),
                // A text of the server's, such as a heading.
                _ => div()
                    .t_small()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.foreground)
                    .child(label),
            };
        div().flex().flex_col().gap_1().child(control).children(
            field
                .help
                .clone()
                .map(|help| div().t_meta().text_color(muted).child(help)),
        )
    }
}
