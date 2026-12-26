// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Link previews, fetched by this device: XMPP servers do not fetch pages
//! for their users. Loading a page tells its site the user's address, so
//! it waits for the user to ask (see `FetchLinkPreview`).

use std::sync::Arc;

use caelum_core::links::{self, HEAD_LIMIT};
use caelum_core::{LinkPreview, LinkPreviewResult};

/// Largest picture a preview loads.
const IMAGE_LIMIT: u64 = 2_000_000;
/// How long loading a page or its picture may take.
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// What the page at `url` says about itself.
pub async fn fetch(http: &reqwest::Client, url: &str) -> LinkPreviewResult {
    match load(http, url).await {
        Ok(Some(preview)) => LinkPreviewResult::Ready(preview),
        Ok(None) => LinkPreviewResult::Nothing,
        Err(e) => LinkPreviewResult::Failed(format!("{e:#}")),
    }
}

async fn load(http: &reqwest::Client, url: &str) -> anyhow::Result<Option<LinkPreview>> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        anyhow::bail!("not a web address");
    }
    let response = http
        .get(url)
        .header(reqwest::header::ACCEPT, "text/html")
        .timeout(TIMEOUT)
        .send()
        .await?
        .error_for_status()?;
    let html = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("html"));
    if !html {
        return Ok(None);
    }
    // The head is enough, and pages can be large.
    let page_url = response.url().clone();
    let mut page = Vec::new();
    let mut body = crate::media::Chunks::new(response);
    while let Some(chunk) = body.next().await? {
        page.extend_from_slice(&chunk);
        if page.len() >= HEAD_LIMIT {
            break;
        }
    }
    let page = String::from_utf8_lossy(&page);
    let info = links::page_info(page_url.as_str(), &page);
    if info.is_empty() {
        return Ok(None);
    }
    let image = match &info.image {
        Some(image) => image_bytes(http, image).await.ok().map(Arc::new),
        None => None,
    };
    Ok(Some(LinkPreview {
        url: url.to_owned(),
        title: info.title,
        description: info.description,
        site: info.site,
        image,
    }))
}

async fn image_bytes(http: &reqwest::Client, url: &str) -> anyhow::Result<Vec<u8>> {
    let response = http
        .get(url)
        .timeout(TIMEOUT)
        .send()
        .await?
        .error_for_status()?;
    if response.content_length().is_some_and(|l| l > IMAGE_LIMIT) {
        anyhow::bail!("the picture is too large");
    }
    let mut bytes = Vec::new();
    let mut body = crate::media::Chunks::new(response);
    while let Some(chunk) = body.next().await? {
        bytes.extend_from_slice(&chunk);
        if bytes.len() as u64 > IMAGE_LIMIT {
            anyhow::bail!("the picture is too large");
        }
    }
    Ok(bytes)
}
