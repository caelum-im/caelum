// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Making and changing packs of custom emoji and stickers, in place of what
//! the emoji picker lists.

use caelum_core::{ImagePack, PackChange, PackImage};
use gpui::{
    AnyElement, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_base::input::InputState;

use super::CaelumApp;
use super::setup::{new_field, on_enter};
use crate::icons::{Icon, icon};
use crate::ime::Field;
use crate::theme::{Palette, Type as _};
use crate::widgets::{
    ButtonKind, bare_text_field, button, icon_button_in, target_size, text_field_with,
};
use crate::zoom::px;

/// Side of a pack's picture in the editor.
const PICTURE: f32 = 32.;

/// A pack being made or changed.
pub(super) struct PackEditor {
    /// The id of the pack, or `None` for a new one.
    pub pack: Option<String>,
    pub name: Entity<InputState>,
    /// The picture being renamed, by its shortcode, and its new one.
    pub renaming: Option<(String, Entity<InputState>)>,
    /// It asks to confirm removing the pack.
    confirming: bool,
    _name_entered: Subscription,
    rename_entered: Option<Subscription>,
}

impl CaelumApp {
    /// Opens the editor for a pack, or for a new one.
    pub(super) fn edit_pack(
        &mut self,
        pack: Option<&ImagePack>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = new_field("", Field::Prose, &self.hooks, window, cx);
        name.update(cx, |field, cx| {
            if let Some(pack) = pack {
                field.set_value(pack.name.clone(), window, cx);
            } else {
                field.focus(window, cx);
            }
        });
        self.picker.editor = Some(PackEditor {
            pack: pack.map(|pack| pack.id.clone()),
            renaming: None,
            confirming: false,
            _name_entered: on_enter(&name, |this, _, cx| this.name_pack(cx), window, cx),
            rename_entered: None,
            name,
        });
        cx.notify();
    }

    pub(super) fn close_pack_editor(&mut self, cx: &mut Context<Self>) {
        self.picker.editor = None;
        cx.notify();
    }

    /// Stays with the pack being changed as the packs changed, and leaves
    /// it when it is gone.
    pub(super) fn follow_edited_pack(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.picker.editor else {
            return;
        };
        let Some(id) = &mut editor.pack else {
            return;
        };
        *id = self.chat.read(cx).current_pack(id).to_owned();
        if !self.picker.packs.iter().any(|pack| pack.id == *id) {
            self.picker.editor = None;
        }
    }

    /// The pack the editor changes.
    fn edited_pack(&self) -> Option<&ImagePack> {
        let id = self.picker.editor.as_ref()?.pack.as_ref()?;
        self.picker.packs.iter().find(|pack| pack.id == *id)
    }

    fn change_edited_pack(&mut self, change: PackChange, cx: &mut Context<Self>) {
        if let Some(id) = self.edited_pack().map(|pack| pack.id.clone()) {
            self.chat.update(cx, |chat, _| chat.change_pack(id, change));
        }
        cx.notify();
    }

    /// The name typed for the pack, when it has one it did not have.
    fn new_pack_name(&self, cx: &gpui::App) -> Option<String> {
        let editor = self.picker.editor.as_ref()?;
        let name = editor.name.read(cx).value().trim().to_owned();
        let known = self.edited_pack().map(|pack| pack.name.as_str());
        (!name.is_empty() && known != Some(name.as_str())).then_some(name)
    }

    /// Gives the pack the name typed. A new one goes on to its first
    /// picture, as there is no pack without any.
    fn name_pack(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.new_pack_name(cx) else {
            return;
        };
        if self.edited_pack().is_some() {
            self.change_edited_pack(PackChange::Rename(name), cx);
        } else {
            self.pick_pack_picture(cx);
        }
    }

    /// Lets the user pick a picture to add to the pack, or to make a new
    /// pack of.
    fn pick_pack_picture(&mut self, cx: &mut Context<Self>) {
        let chat = self.chat.read(cx);
        let open = (
            chat.active_account.clone(),
            chat.active_conversation.clone(),
        );
        let pack = self.edited_pack().map(|pack| pack.id.clone());
        let name = self.new_pack_name(cx);
        let picked = crate::pick_file(&self.hooks, "Add", cx);
        cx.spawn(async move |this, cx| {
            let picked = picked.await;
            let _ = this.update(cx, |this, cx| {
                let path = match picked {
                    Ok(Some(path)) => path,
                    Ok(None) => return,
                    Err(e) => {
                        return this.chat.update(cx, |chat, cx| {
                            chat.error = Some(format!("Could not open the file: {e:#}"));
                            cx.notify();
                        });
                    }
                };
                let chat = this.chat.read(cx);
                let now = (&chat.active_account, &chat.active_conversation);
                if now != (&open.0, &open.1) {
                    return;
                }
                this.chat.update(cx, |chat, cx| {
                    match (pack, name) {
                        (Some(pack), _) => {
                            chat.change_pack(pack, PackChange::AddPictures(vec![path]));
                            chat.set_notice("Adding the picture…".into(), cx);
                        }
                        (None, Some(name)) => {
                            chat.create_pack(name, vec![path]);
                            chat.set_notice("Making the pack…".into(), cx);
                        }
                        (None, None) => {}
                    };
                });
                if this
                    .picker
                    .editor
                    .as_ref()
                    .is_some_and(|e| e.pack.is_none())
                {
                    this.close_pack_editor(cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn start_renaming_picture(
        &mut self,
        shortcode: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let field = new_field("", Field::Prose, &self.hooks, window, cx);
        field.update(cx, |field, cx| {
            field.set_value(shortcode.clone(), window, cx);
            field.focus(window, cx);
        });
        let entered = on_enter(&field, |this, _, cx| this.rename_picture(cx), window, cx);
        if let Some(editor) = &mut self.picker.editor {
            editor.renaming = Some((shortcode, field));
            editor.rename_entered = Some(entered);
        }
        cx.notify();
    }

    /// Gives a picture of the pack the name typed.
    pub(super) fn rename_picture(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.picker.editor else {
            return;
        };
        let Some((shortcode, field)) = editor.renaming.take() else {
            return;
        };
        editor.rename_entered = None;
        let to = field.read(cx).value().trim().to_owned();
        if !to.is_empty() && to != shortcode {
            self.change_edited_pack(PackChange::RenamePicture { shortcode, to }, cx);
        }
        cx.notify();
    }

    /// The editor, where the picker lists emoji or stickers otherwise.
    pub(super) fn render_pack_editor(
        &self,
        editor: &PackEditor,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let pack = self.edited_pack();
        let arranges = self.chat.read(cx).capabilities().own_stickers;
        let can_name = self.new_pack_name(cx).is_some();
        let save = (pack.is_some() && can_name).then(|| {
            icon_button_in(
                "pack-rename",
                Icon::Check,
                16.,
                palette.primary,
                "Save name",
                palette,
                cx.listener(|this, _, _, cx| this.name_pack(cx)),
            )
            .into_any_element()
        });
        let head = div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                icon_button_in(
                    "pack-back",
                    Icon::ArrowLeft,
                    18.,
                    palette.muted_foreground,
                    "Back",
                    palette,
                    cx.listener(|this, _, _, cx| this.close_pack_editor(cx)),
                )
                .size(target_size(36.))
                .rounded(px(10.)),
            )
            .child(
                div()
                    .flex_1()
                    .t_name()
                    .text_color(palette.foreground)
                    .child(if pack.is_some() {
                        "Change pack"
                    } else {
                        "New pack"
                    }),
            )
            .child(
                icon_button_in(
                    "pack-close",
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
                .size(target_size(36.))
                .rounded(px(10.)),
            );
        let hint = (pack.is_none()).then(|| {
            div()
                .t_small()
                .text_color(palette.muted_foreground)
                .child(if arranges {
                    "Name the pack, then pick the first sticker for it. You can add more after."
                } else {
                    "Name the pack, then pick the first picture for it. You can add more after. \
                     Everyone in this room can use them."
                })
        });
        let pictures = pack.into_iter().flat_map(|pack| {
            pack.images
                .iter()
                .enumerate()
                .map(|(ix, image)| self.render_pack_picture(editor, ix, image, palette, window, cx))
        });
        let add = button(
            "pack-add",
            if pack.is_some() {
                "Add a picture"
            } else {
                "Pick a picture"
            },
            ButtonKind::Outline,
            palette,
            cx.listener(|this, _, _, cx| this.pick_pack_picture(cx)),
        )
        .disabled(pack.is_none() && !can_name)
        .flex_none();
        let first =
            pack.is_some() && pack.map(|p| &p.id) == self.picker.packs.first().map(|p| &p.id);
        let actions = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(add)
            .when(arranges && pack.is_some() && !first, |d| {
                d.child(
                    button(
                        "pack-up",
                        "Move up",
                        ButtonKind::Outline,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.change_edited_pack(PackChange::MoveUp, cx)
                        }),
                    )
                    .flex_none(),
                )
            })
            .when(pack.is_some() && !editor.confirming, |d| {
                d.child(
                    button(
                        "pack-remove",
                        "Remove pack",
                        ButtonKind::Outline,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            if let Some(editor) = &mut this.picker.editor {
                                editor.confirming = true;
                            }
                            cx.notify();
                        }),
                    )
                    .flex_none(),
                )
            });
        let confirm = pack.filter(|_| editor.confirming).map(|pack| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .t_small()
                        .text_color(palette.foreground)
                        .child(format!("Remove “{}” and its pictures?", pack.name)),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            button(
                                "pack-keep",
                                "Keep",
                                ButtonKind::Secondary,
                                palette,
                                cx.listener(|this, _, _, cx| {
                                    if let Some(editor) = &mut this.picker.editor {
                                        editor.confirming = false;
                                    }
                                    cx.notify();
                                }),
                            )
                            .flex_none(),
                        )
                        .child(
                            button(
                                "pack-remove-confirm",
                                "Remove",
                                ButtonKind::Danger,
                                palette,
                                cx.listener(|this, _, _, cx| {
                                    this.change_edited_pack(PackChange::Remove, cx);
                                    this.close_pack_editor(cx);
                                }),
                            )
                            .flex_none(),
                        ),
                )
        });
        div()
            .id("pack-editor")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .p_2()
            .child(head)
            .child(text_field_with(
                "pack-name",
                "Name",
                &editor.name,
                save,
                false,
                palette,
                window,
                cx,
            ))
            .children(hint)
            .child(actions)
            .children(confirm)
            .child(div().flex().flex_col().gap_1().children(pictures))
            .into_any_element()
    }

    /// A picture of the pack with its name, to rename or remove.
    fn render_pack_picture(
        &self,
        editor: &PackEditor,
        ix: usize,
        image: &PackImage,
        palette: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let small = |name: &str, glyph, label| {
            let id = SharedString::from(format!("{name}-{ix}"));
            (id, glyph, label)
        };
        let shown = self
            .chat
            .read(cx)
            .active()
            .and_then(|account| account.avatar_image(Some(&image.key)))
            .map_or_else(
                || icon(Icon::Image, 16., palette.muted_foreground).into_any_element(),
                |picture| picture.contain(PICTURE, PICTURE).into_any_element(),
            );
        let row = div()
            .flex()
            .items_center()
            .gap_2()
            .min_h(target_size(36.))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(PICTURE))
                    .child(shown),
            );
        if let Some((_, field)) = editor
            .renaming
            .as_ref()
            .filter(|(shortcode, _)| *shortcode == image.shortcode)
        {
            let save = icon_button_in(
                "picture-rename-save",
                Icon::Check,
                16.,
                palette.primary,
                "Save name",
                palette,
                cx.listener(|this, _, _, cx| this.rename_picture(cx)),
            )
            .into_any_element();
            return row
                .child(div().flex_1().min_w_0().child(bare_text_field(
                    "picture-name",
                    "Name of the picture",
                    field,
                    Some(save),
                    false,
                    palette,
                    window,
                    cx,
                )))
                .into_any_element();
        }
        let (rename, remove) = (image.shortcode.clone(), image.shortcode.clone());
        let (rename_id, glyph, label) = small("picture-rename", Icon::Pencil, "Rename");
        let row = row
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .t_body()
                    .text_color(palette.foreground)
                    .child(image.shortcode.clone()),
            )
            .child(icon_button_in(
                rename_id,
                glyph,
                16.,
                palette.muted_foreground,
                label,
                palette,
                cx.listener(move |this, _, window, cx| {
                    this.start_renaming_picture(rename.clone(), window, cx)
                }),
            ));
        let (remove_id, glyph, label) = small("picture-remove", Icon::Trash2, "Remove");
        row.child(icon_button_in(
            remove_id,
            glyph,
            16.,
            palette.muted_foreground,
            label,
            palette,
            cx.listener(move |this, _, _, cx| {
                this.change_edited_pack(PackChange::RemovePicture(remove.clone()), cx)
            }),
        ))
        .into_any_element()
    }
}
