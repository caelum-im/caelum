// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Custom emoji and stickers: the image packs a room can use, stickers
//! sent from them, and custom emoji written as `:shortcode:` in text.
//!
//! The packs come from the state of the rooms that define them, which the
//! room list syncs: the packs the user enabled everywhere, the room's own,
//! then those of the spaces it is in. Changes go to that state, where the
//! user's power level lets them, and are read back once they synced.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use caelum_core::{AttachmentKind, ImagePack, LocalFile, PackChange, PackImage};
use matrix_sdk::Room;
use matrix_sdk::ruma::events::StateEventType;
use matrix_sdk::ruma::events::room::ImageInfo;
use matrix_sdk::ruma::events::room::message::{FormattedBody, MessageFormat, MessageType};
use matrix_sdk::ruma::events::sticker::StickerEventContent;
use matrix_sdk_ui::Timeline;
use matrix_sdk_ui::image_packs::{self, ImagePack as RoomPack};
use matrix_sdk_ui::spaces::SpaceService;
use serde_json::{Map, Value, json};

use crate::error::SdkResult as _;
use crate::html::{escape, unescape};

/// The height custom emoji ask to be shown at, as the spec suggests.
const EMOTICON_HEIGHT: u32 = 32;

/// The state that defines a pack.
const PACK_EVENT: &str = "m.room.image_pack";
/// The largest picture to put in a pack.
const MAX_SIZE: u64 = 4 * 1024 * 1024;
/// The longest shortcode the spec allows, in bytes.
const MAX_SHORTCODE: usize = 100;
/// How often, and how many times, to see whether a change came back with
/// the sync: for 15 seconds.
const SYNC_CHECK_EVERY: Duration = Duration::from_millis(200);
const SYNC_CHECKS: u32 = 75;

/// Custom emoji by shortcode: the address of each one's picture.
pub type Emoticons = HashMap<String, String>;

/// The packs `room` can use, in the order to offer them.
pub async fn list(room: &Room, spaces: &SpaceService) -> Result<Vec<ImagePack>> {
    let packs = image_packs::available_image_packs(room, spaces)
        .await
        .into_anyhow()?;
    let mut listed = Vec::with_capacity(packs.len());
    for pack in &packs {
        let can_edit = match room.client().get_room(&pack.room_id) {
            Some(home) => can_edit(&home).await,
            None => false,
        };
        listed.push(convert(pack, can_edit));
    }
    Ok(listed)
}

/// Whether the user may define packs in a room.
pub async fn can_edit(room: &Room) -> bool {
    let Ok(levels) = room.power_levels().await else {
        return false;
    };
    let event = StateEventType::from(PACK_EVENT);
    levels.user_can_send_state(room.own_user_id(), event)
}

/// A pack as the UI shows it.
fn convert(pack: &RoomPack, can_edit: bool) -> ImagePack {
    let meta = &pack.content.pack;
    let (emoticon, sticker) = (pack.is_emoticon_pack(), pack.is_sticker_pack());
    ImagePack {
        id: pack_id(pack),
        name: meta
            .display_name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "Custom emoji".to_owned()),
        avatar: meta.avatar_url.as_ref().map(ToString::to_string),
        images: pack
            .content
            .images
            .iter()
            .map(|(shortcode, image)| PackImage {
                shortcode: shortcode.clone(),
                body: image.body.clone().unwrap_or_else(|| shortcode.clone()),
                key: image.url.to_string(),
                emoticon,
                sticker,
            })
            .collect(),
        can_edit,
        everywhere: Some(pack.is_enabled_globally),
    }
}

/// What tells a pack apart: the room that defines it and its state key.
fn pack_id(pack: &RoomPack) -> String {
    format!("{}/{}", pack.room_id, pack.state_key)
}

/// What to do to the packs a room can use.
pub enum Edit {
    Create {
        name: String,
        pictures: Vec<PathBuf>,
    },
    Change {
        /// The pack's id.
        pack: String,
        change: PackChange,
    },
}

pub async fn edit(room: &Room, spaces: &SpaceService, edit: Edit) -> Result<()> {
    match edit {
        Edit::Create { name, pictures } => create(room, &name, pictures).await,
        Edit::Change { pack, change } => self::change(room, spaces, &pack, change).await,
    }
}

/// Makes a pack of these pictures in `room`, for custom emoji and stickers
/// alike.
async fn create(room: &Room, name: &str, pictures: Vec<PathBuf>) -> Result<()> {
    let name = pack_name(name)?;
    let taken: Vec<String> = image_packs::room_image_packs(room)
        .await
        .into_anyhow()?
        .into_iter()
        // A pack that was removed leaves its place.
        .filter(|pack| !pack.content.images.is_empty())
        .map(|pack| pack.state_key)
        .collect();
    let key = unused(&shortcode_from(name), |key| {
        taken.iter().any(|taken| taken == key)
    });
    let mut images = Map::new();
    add_pictures(room, &mut images, pictures).await?;
    let content = json!({"images": images, "pack": {"display_name": name}});
    set_state(room, &key, content).await
}

/// Changes the pack `pack_id` that `room` can use.
async fn change(
    room: &Room,
    spaces: &SpaceService,
    pack_id: &str,
    change: PackChange,
) -> Result<()> {
    let client = room.client();
    let packs = image_packs::available_image_packs(room, spaces)
        .await
        .into_anyhow()?;
    let pack = packs
        .iter()
        .find(|pack| self::pack_id(pack) == pack_id)
        .ok_or_else(|| anyhow!("that pack is no longer available here"))?;
    if let PackChange::UseEverywhere(on) = change {
        return use_everywhere(room, pack, on).await;
    }
    let home = client
        .get_room(&pack.room_id)
        .ok_or_else(|| anyhow!("you are no longer in the room of that pack"))?;
    // As it was sent: `pack` has the room's name where it has none, and
    // lacks what Anemo does not know.
    let mut content = state(&home, &pack.state_key)
        .await?
        .ok_or_else(|| anyhow!("that pack is no longer there"))?;
    if change == PackChange::Remove {
        content = Map::new();
    }
    let images = object(&mut content, "images");
    match change {
        PackChange::Rename(name) => {
            let name = pack_name(&name)?.to_owned();
            object(&mut content, "pack").insert("display_name".into(), name.into());
        }
        PackChange::AddPictures(pictures) => add_pictures(room, images, pictures).await?,
        PackChange::RemovePicture(shortcode) => {
            images
                .remove(&shortcode)
                .ok_or_else(|| anyhow!("that picture is no longer in the pack"))?;
        }
        PackChange::RenamePicture { shortcode, to } => {
            let to = shortcode_from(&to);
            if to == shortcode {
                return Ok(());
            }
            if images.contains_key(&to) {
                bail!("another picture of the pack is called :{to}:");
            }
            let image = images
                .remove(&shortcode)
                .ok_or_else(|| anyhow!("that picture is no longer in the pack"))?;
            images.insert(to, image);
        }
        // An event cannot be taken back; one without images is no pack.
        PackChange::Remove => {}
        // The spec orders packs by where they are from.
        PackChange::UseEverywhere(_) | PackChange::MoveUp => return Ok(()),
    }
    let gone = object(&mut content, "images").is_empty();
    set_state(&home, &pack.state_key, Value::Object(content)).await?;
    if gone && pack.is_enabled_globally {
        use_everywhere(room, pack, false).await?;
    }
    Ok(())
}

async fn use_everywhere(room: &Room, pack: &RoomPack, on: bool) -> Result<()> {
    use matrix_sdk::ruma::events::image_pack::rooms::ImagePackRoomsEventContent;
    let account = room.client().account();
    account
        .set_image_pack_enabled_globally(&pack.room_id, &pack.state_key, on)
        .await
        .into_anyhow()?;
    for _ in 0..SYNC_CHECKS {
        let known = account.account_data::<ImagePackRoomsEventContent>().await;
        let known = known.ok().flatten().and_then(|raw| raw.deserialize().ok());
        let enabled = known.is_some_and(|content| {
            content
                .rooms
                .get(&pack.room_id)
                .is_some_and(|packs| packs.contains_key(&pack.state_key))
        });
        if enabled == on {
            break;
        }
        caelum_core::rt::time::sleep(SYNC_CHECK_EVERY).await;
    }
    Ok(())
}

/// The content of the pack with this state key, as this device has it.
async fn state(room: &Room, key: &str) -> Result<Option<Map<String, Value>>> {
    use matrix_sdk::deserialized_responses::RawAnySyncOrStrippedState as State;
    let event = room
        .get_state_event(PACK_EVENT.into(), key)
        .await
        .into_anyhow()?;
    let content = match event {
        Some(State::Sync(event)) => event.get_field("content")?,
        Some(State::Stripped(event)) => event.get_field("content")?,
        None => None,
    };
    Ok(content)
}

/// Defines a pack, and waits until this device knows of it: the next change
/// starts from that.
async fn set_state(room: &Room, key: &str, content: Value) -> Result<()> {
    room.send_state_event_raw(PACK_EVENT, key, content.clone())
        .await
        .into_anyhow()
        .context("changing the pack")?;
    for _ in 0..SYNC_CHECKS {
        let known = state(room, key).await?;
        if known.map(Value::Object).as_ref() == Some(&content) {
            break;
        }
        caelum_core::rt::time::sleep(SYNC_CHECK_EVERY).await;
    }
    Ok(())
}

/// The object `key` of `content`, made if it is not there.
fn object<'a>(content: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let value = content
        .entry(key)
        .and_modify(|value| {
            if !value.is_object() {
                *value = Value::Object(Map::new());
            }
        })
        .or_insert_with(|| Value::Object(Map::new()));
    value.as_object_mut().expect("just made one")
}

/// Uploads pictures and puts them with a pack's `images`, called as their
/// files are.
async fn add_pictures(
    room: &Room,
    images: &mut Map<String, Value>,
    pictures: Vec<PathBuf>,
) -> Result<()> {
    let files = pictures
        .iter()
        .map(|path| {
            let file = LocalFile::read(path)?;
            if file.kind != AttachmentKind::Image {
                bail!("{} is not a picture", file.name);
            }
            if file.size > MAX_SIZE {
                bail!("{} is too large for a custom emoji or sticker", file.name);
            }
            Ok(file)
        })
        .collect::<Result<Vec<_>>>()?;
    if files.is_empty() {
        bail!("a pack needs a picture");
    }
    let client = room.client();
    for file in files {
        let bytes = caelum_core::fs::read(&file.path)?;
        let mime: mime::Mime = file.mime.parse()?;
        let mut info = json!({"mimetype": file.mime, "size": bytes.len()});
        if let Some((width, height)) = file.dimensions {
            info["w"] = width.into();
            info["h"] = height.into();
        }
        let uploaded = client
            .media()
            .upload(&mime, bytes, None)
            .await
            .into_anyhow()
            .with_context(|| format!("uploading {}", file.name))?;
        let stem = file
            .name
            .rsplit_once('.')
            .map_or(file.name.as_str(), |(stem, _)| stem);
        let code = unused(&shortcode_from(stem), |code| images.contains_key(code));
        images.insert(code, json!({"url": uploaded.content_uri, "info": info}));
    }
    Ok(())
}

/// A shortcode from a file's name or what the user typed: letters, digits,
/// `-` and `_`, as colons and spaces would end it.
fn shortcode_from(name: &str) -> String {
    let mut code = String::new();
    for c in name.trim().trim_matches(':').chars() {
        let c = match c {
            c if c.is_alphanumeric() || c == '-' => c,
            _ => '_',
        };
        // Leaves room for a number that tells it from others.
        if code.len() + c.len_utf8() > MAX_SHORTCODE - 4 {
            break;
        }
        code.push(c);
    }
    if code.trim_matches('_').is_empty() {
        return "picture".to_owned();
    }
    code
}

/// `name`, or with a number after it if that is taken.
fn unused(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_owned();
    }
    (2..)
        .map(|n| format!("{name}-{n}"))
        .find(|name| !taken(name))
        .unwrap_or_default()
}

/// What the user called a pack.
fn pack_name(name: &str) -> Result<&str> {
    match name.trim() {
        "" => bail!("a pack needs a name"),
        name => Ok(name),
    }
}

/// Sends the sticker `shortcode` of the pack `pack_id` that `room` can use.
pub async fn send_sticker(
    timeline: &Timeline,
    room: &Room,
    spaces: &SpaceService,
    pack_id: &str,
    shortcode: &str,
) -> Result<()> {
    let packs = image_packs::available_image_packs(room, spaces)
        .await
        .into_anyhow()?;
    let pack = packs
        .iter()
        .find(|pack| self::pack_id(pack) == pack_id && pack.is_sticker_pack())
        .ok_or_else(|| anyhow!("that sticker pack is no longer available here"))?;
    let image = pack
        .content
        .images
        .get(shortcode)
        .ok_or_else(|| anyhow!("that sticker is no longer in its pack"))?;
    let body = image.body.clone().unwrap_or_else(|| shortcode.to_owned());
    let info = image.info.clone().unwrap_or_else(ImageInfo::new);
    let content = StickerEventContent::new(body, info, image.url.clone());
    timeline
        .send(content.into())
        .await
        .into_anyhow()
        .context("sending the sticker")?;
    Ok(())
}

/// The custom emoji `room` can use, when `body` might name one; the first
/// pack to have a shortcode wins.
pub async fn emoticons_for(room: &Room, spaces: &SpaceService, body: &str) -> Emoticons {
    if body.matches(':').count() < 2 {
        return Emoticons::new();
    }
    let packs = match image_packs::available_image_packs(room, spaces).await {
        Ok(packs) => packs,
        Err(e) => {
            log::warn!("reading the room's custom emoji: {e}");
            return Emoticons::new();
        }
    };
    let mut emoticons = Emoticons::new();
    for pack in packs.iter().filter(|pack| pack.is_emoticon_pack()) {
        for (shortcode, image) in &pack.content.images {
            emoticons
                .entry(shortcode.clone())
                .or_insert_with(|| image.url.to_string());
        }
    }
    emoticons
}

/// Shows the custom emoji a text or action names as `:shortcode:` as their
/// pictures, in its HTML. Its plain text keeps the shortcodes.
pub fn add_emoticons(message: &mut MessageType, emoticons: &Emoticons) {
    if emoticons.is_empty() {
        return;
    }
    let (body, formatted) = match message {
        MessageType::Text(text) => (&text.body, &mut text.formatted),
        MessageType::Emote(emote) => (&emote.body, &mut emote.formatted),
        _ => return,
    };
    let html = match formatted {
        Some(formatted) if formatted.format == MessageFormat::Html => formatted.body.clone(),
        _ => escape(body).replace('\n', "<br>"),
    };
    if let Some(html) = with_emoticons(&html, emoticons) {
        *formatted = Some(FormattedBody::html(html));
    }
}

/// `html` with each `:shortcode:` of `emoticons` in its text turned into
/// the emoji's picture, or `None` when it names none. Code and links keep
/// their text.
fn with_emoticons(html: &str, emoticons: &Emoticons) -> Option<String> {
    let mut out = String::with_capacity(html.len());
    let mut changed = false;
    // Inside code or a link, nesting counted.
    let mut verbatim = 0usize;
    let mut at = 0;
    while at < html.len() {
        if html[at..].starts_with('<') {
            let end = html[at..].find('>').map_or(html.len(), |e| at + e + 1);
            let tag = html[at..end].to_ascii_lowercase();
            let name: String = tag
                .trim_start_matches(['<', '/'])
                .chars()
                .take_while(char::is_ascii_alphanumeric)
                .collect();
            if matches!(name.as_str(), "code" | "pre" | "a") && !tag.ends_with("/>") {
                if tag.starts_with("</") {
                    verbatim = verbatim.saturating_sub(1);
                } else {
                    verbatim += 1;
                }
            }
            out.push_str(&html[at..end]);
            at = end;
            continue;
        }
        let end = html[at..].find('<').map_or(html.len(), |e| at + e);
        let text = &html[at..end];
        if verbatim > 0 {
            out.push_str(text);
        } else {
            let (replaced, any) = replace_shortcodes(text, emoticons);
            out.push_str(&replaced);
            changed |= any;
        }
        at = end;
    }
    changed.then_some(out)
}

/// `text` (escaped HTML) with each `:shortcode:` of `emoticons` turned into
/// its picture, and whether there was any.
fn replace_shortcodes(text: &str, emoticons: &Emoticons) -> (String, bool) {
    let mut out = String::with_capacity(text.len());
    let mut any = false;
    let mut rest = text;
    while let Some(open) = rest.find(':') {
        let after = &rest[open + 1..];
        let Some(close) = after.find(':') else {
            break;
        };
        let name = &after[..close];
        let url = (!name.is_empty() && !name.contains(char::is_whitespace))
            .then(|| emoticons.get(&unescape(name)))
            .flatten();
        match url {
            Some(url) => {
                let code = format!(":{name}:");
                out.push_str(&rest[..open]);
                out.push_str(&format!(
                    "<img data-mx-emoticon src=\"{}\" alt=\"{code}\" title=\"{code}\" \
                     height=\"{EMOTICON_HEIGHT}\">",
                    escape(url)
                ));
                rest = &after[close + 1..];
                any = true;
            }
            // The closing colon may open the next shortcode.
            None => {
                out.push_str(&rest[..=open + close]);
                rest = &after[close..];
            }
        }
    }
    out.push_str(rest);
    (out, any)
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::events::room::message::TextMessageEventContent;

    use super::*;

    fn emoticons() -> Emoticons {
        Emoticons::from([
            ("blob".to_owned(), "mxc://example.org/blob".to_owned()),
            ("cat".to_owned(), "mxc://example.org/cat".to_owned()),
        ])
    }

    fn picture(name: &str) -> String {
        format!(
            "<img data-mx-emoticon src=\"mxc://example.org/{name}\" alt=\":{name}:\" \
             title=\":{name}:\" height=\"32\">"
        )
    }

    #[test]
    fn shortcodes_in_text_become_pictures() {
        let mut message = MessageType::Text(TextMessageEventContent::markdown(
            "hi :blob::cat: at 10:30 :nope: `:blob:`",
        ));
        add_emoticons(&mut message, &emoticons());
        let MessageType::Text(text) = message else {
            unreachable!()
        };
        assert_eq!(text.body, "hi :blob::cat: at 10:30 :nope: `:blob:`");
        assert_eq!(
            text.formatted.unwrap().body,
            format!(
                "hi {}{} at 10:30 :nope: <code>:blob:</code>",
                picture("blob"),
                picture("cat")
            )
        );
    }

    #[test]
    fn shortcodes_can_be_written_between_colons() {
        assert_eq!(shortcode_from("Cat wave (2)"), "Cat_wave__2_");
        assert_eq!(shortcode_from(":blob:"), "blob");
        assert_eq!(shortcode_from("größe-1"), "größe-1");
        assert_eq!(shortcode_from(" :: "), "picture");
        assert_eq!(shortcode_from(&"ä".repeat(90)).len(), 96);
        let taken = ["cat", "cat-2"];
        assert_eq!(unused("cat", |c| taken.contains(&c)), "cat-3");
        assert_eq!(unused("dog", |c| taken.contains(&c)), "dog");
    }

    #[test]
    fn text_without_custom_emoji_stays_plain() {
        let mut message = MessageType::Text(TextMessageEventContent::markdown("at 10:30"));
        add_emoticons(&mut message, &emoticons());
        assert!(matches!(message, MessageType::Text(t) if t.formatted.is_none()));
        let html = "<a href=\"https://example.org/:blob:\">:blob:</a>";
        assert_eq!(with_emoticons(html, &emoticons()), None);
    }
}
