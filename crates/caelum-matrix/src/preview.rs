// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Link previews from the homeserver, which fetches the page itself.
use std::sync::Arc;

use caelum_core::{LinkPreview, LinkPreviewResult};
use matrix_sdk::Client;
use matrix_sdk::media::MediaRequestParameters;
use matrix_sdk::ruma::OwnedMxcUri;
use matrix_sdk::ruma::events::room::MediaSource;
use matrix_sdk::ruma::media::Method;

/// Side of the picture a preview asks for.
const IMAGE_SIZE: u32 = 400;

/// What the homeserver says `url` shows.
pub async fn fetch(client: &Client, url: &str) -> LinkPreviewResult {
    let data = match client.media().get_media_preview(url, None).await {
        Ok(Some(data)) => data,
        Ok(None) => return LinkPreviewResult::Nothing,
        Err(e) => return LinkPreviewResult::Failed(e.to_string()),
    };
    let Ok(fields) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(data.get())
    else {
        return LinkPreviewResult::Nothing;
    };
    let text = |key: &str| {
        fields
            .get(key)
            .and_then(|v| v.as_str())
            .map(|v| v.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|v| !v.is_empty())
    };
    let mut preview = LinkPreview {
        url: url.to_owned(),
        title: text("og:title"),
        description: text("og:description"),
        site: text("og:site_name"),
        image: None,
    };
    if preview.title.is_none() && preview.description.is_none() {
        return LinkPreviewResult::Nothing;
    }
    if let Some(image) = text("og:image") {
        let uri: OwnedMxcUri = image.into();
        if uri.is_valid() {
            let request = MediaRequestParameters {
                source: MediaSource::Plain(uri),
                format: crate::convert::thumbnail_format(Method::Scale, IMAGE_SIZE),
            };
            match client.media().get_media_content(&request, true).await {
                Ok(bytes) => preview.image = Some(Arc::new(bytes)),
                Err(e) => log::debug!("link preview picture: {e}"),
            }
        }
    }
    LinkPreviewResult::Ready(preview)
}
