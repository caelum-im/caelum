//! Custom emoji and stickers: the image packs a room can use, stickers
//! sent from them, and custom emoji written as `:shortcode:` in text.
//!
//! The packs come from the state of the rooms that define them, which the
//! room list syncs: the packs the user enabled everywhere, the room's own,
//! then those of the spaces it is in.

use std::collections::HashMap;

use anemo_core::{ImagePack, PackImage};
use anyhow::{Context as _, Result, anyhow};
use matrix_sdk::Room;
use matrix_sdk::ruma::events::room::ImageInfo;
use matrix_sdk::ruma::events::room::message::{FormattedBody, MessageFormat, MessageType};
use matrix_sdk::ruma::events::sticker::StickerEventContent;
use matrix_sdk_ui::Timeline;
use matrix_sdk_ui::image_packs::{self, ImagePack as RoomPack};
use matrix_sdk_ui::spaces::SpaceService;

use crate::error::SdkResult as _;

/// The height custom emoji ask to be shown at, as the spec suggests.
const EMOTICON_HEIGHT: u32 = 32;

/// Custom emoji by shortcode: the address of each one's picture.
pub type Emoticons = HashMap<String, String>;

/// The packs `room` can use, in the order to offer them.
pub async fn list(room: &Room, spaces: &SpaceService) -> Result<Vec<ImagePack>> {
    let packs = image_packs::available_image_packs(room, spaces)
        .await
        .into_anyhow()?;
    Ok(packs.iter().map(convert).collect())
}

/// A pack as the UI shows it.
fn convert(pack: &RoomPack) -> ImagePack {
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
    }
}

/// What tells a pack apart: the room that defines it and its state key.
fn pack_id(pack: &RoomPack) -> String {
    format!("{}/{}", pack.room_id, pack.state_key)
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

/// Escapes text for HTML.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The text of escaped HTML.
fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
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
    fn text_without_custom_emoji_stays_plain() {
        let mut message = MessageType::Text(TextMessageEventContent::markdown("at 10:30"));
        add_emoticons(&mut message, &emoticons());
        assert!(matches!(message, MessageType::Text(t) if t.formatted.is_none()));
        let html = "<a href=\"https://example.org/:blob:\">:blob:</a>";
        assert_eq!(with_emoticons(html, &emoticons()), None);
    }
}
