// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Loading the attachments of messages: from the media cache where they
//! are, and otherwise from the server, telling the UI how far a download
//! has come.

use std::future::IntoFuture as _;
use std::pin::pin;
use std::time::Duration;

use caelum_core::Download;
use matrix_sdk::Client;
use matrix_sdk::media::{MediaFormat, MediaRequestParameters};
use matrix_sdk::ruma::api::error::ErrorKind;

/// How long to wait for a file that is not uploaded yet.
const STILL_UPLOADING: Duration = Duration::from_secs(15 * 60);
/// How long until the server is asked for it again, which itself waits.
const ASK_AGAIN: Duration = Duration::from_secs(2);

/// The content `request` asks for. A thumbnail is the whole file where
/// that is already on this device, as it is once opened or saved, rather
/// than another request to the server. A `download` reports its progress
/// while it comes from the server.
///
/// A file may still be on its way to the server, whose message went first
/// (MSC2246): the SDK asks again for a quarter of an hour, but not in the
/// browser, so that happens here.
pub(crate) async fn content(
    client: &Client,
    request: &MediaRequestParameters,
    mut download: Option<Download>,
) -> matrix_sdk::Result<Vec<u8>> {
    let started = web_time::Instant::now();
    loop {
        match fetch(client, request, download.as_mut()).await {
            Err(e)
                if cfg!(target_family = "wasm")
                    && started.elapsed() < STILL_UPLOADING
                    && e.client_api_error_kind() == Some(&ErrorKind::NotYetUploaded) => {}
            result => return result,
        }
        caelum_core::rt::time::sleep(ASK_AGAIN).await;
    }
}

async fn fetch(
    client: &Client,
    request: &MediaRequestParameters,
    download: Option<&mut Download>,
) -> matrix_sdk::Result<Vec<u8>> {
    let media = client.media();
    if matches!(request.format, MediaFormat::Thumbnail(_)) {
        let whole = MediaRequestParameters {
            source: request.source.clone(),
            format: MediaFormat::File,
        };
        match media.get_cached_media_content(&whole).await {
            Ok(Some(bytes)) => return Ok(bytes),
            Ok(None) => {}
            Err(e) => log::debug!("media cache: {e}"),
        }
    }
    let mut fetch = media.get_media_content(request, true);
    let Some(download) = download else {
        return fetch.await;
    };
    let mut progress = fetch.subscribe_to_recv_progress();
    let mut fetch = pin!(fetch.into_future());
    loop {
        tokio::select! {
            result = &mut fetch => return result,
            Some(now) = progress.next() => {
                let total = (now.total > 0).then_some(now.total as u64);
                download.report(now.current as u64, total);
            }
        }
    }
}

/// Downloads the file `request` asks for so that its start can be used
/// before the rest is here: hands it over as asked for at `path`. Says none
/// where it has to come from [`content`] instead: an encrypted file only
/// shows once whole that nobody changed it, and one in the media cache
/// needs no download.
#[cfg(not(target_family = "wasm"))]
pub(crate) async fn arriving(
    client: &Client,
    request: &MediaRequestParameters,
    download: &mut Download,
    path: &std::path::Path,
) -> anyhow::Result<Option<std::sync::Arc<Vec<u8>>>> {
    use caelum_core::{Arriving, MediaEvent};
    use matrix_sdk::ruma::events::room::MediaSource;

    let MediaSource::Plain(uri) = &request.source else {
        return Ok(None);
    };
    let Ok((server, id)) = uri.parts() else {
        return Ok(None);
    };
    if !matches!(
        client.media().get_cached_media_content(request).await,
        Ok(None)
    ) {
        return Ok(None);
    }
    let Some(token) = client.access_token() else {
        return Ok(None);
    };
    let mut url = client.homeserver();
    let Ok(mut parts) = url.path_segments_mut() else {
        return Ok(None);
    };
    parts
        .pop_if_empty()
        .extend(["_matrix", "client", "v1", "media", "download"])
        .extend([server.as_str(), id]);
    drop(parts);
    let answer = client
        .http_client()
        .raw()
        .get(url)
        .bearer_auth(token)
        .send()
        .await;
    // Whatever went wrong, such as a token to renew or a server without
    // this endpoint, the SDK knows what to do about it.
    let mut answer = match answer.and_then(|a| a.error_for_status()) {
        Ok(answer) => answer,
        Err(e) => {
            log::info!("a video is loaded whole: {}", e.without_url());
            return Ok(None);
        }
    };
    let total = answer.content_length();
    let (file, mut arrived) = Arriving::new(total);
    download.events.send(MediaEvent::Arriving {
        path: path.to_owned(),
        file,
    });
    let mut received = 0;
    while let Some(chunk) = answer.chunk().await? {
        received += chunk.len() as u64;
        arrived.push(&chunk);
        download.report(received, total);
    }
    Ok(Some(arrived.finish()))
}

/// The browser's player has no use for the start of a file.
#[cfg(target_family = "wasm")]
pub(crate) async fn arriving(
    _: &Client,
    _: &MediaRequestParameters,
    _: &mut Download,
    _: &std::path::Path,
) -> anyhow::Result<Option<std::sync::Arc<Vec<u8>>>> {
    Ok(None)
}
