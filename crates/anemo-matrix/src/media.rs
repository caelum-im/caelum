//! Loading the attachments of messages: from the media cache where they
//! are, and otherwise from the server, telling the UI how far a download
//! has come.

use std::future::IntoFuture as _;
use std::pin::pin;

use anemo_core::{BackendEvent, ConversationId, EventSink};
use matrix_sdk::Client;
use matrix_sdk::media::{MediaFormat, MediaRequestParameters};
use web_time::{Duration, Instant};

/// How often the UI hears how far a download has come.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// Whose attachment a download is, to report its progress.
pub(crate) struct Download {
    pub(crate) events: EventSink,
    pub(crate) conversation: ConversationId,
    pub(crate) message_id: String,
}

/// The content `request` asks for. A thumbnail is the whole file where
/// that is already on this device, as it is once opened or saved, rather
/// than another request to the server. A `download` reports its progress
/// while it comes from the server.
pub(crate) async fn content(
    client: &Client,
    request: &MediaRequestParameters,
    download: Option<Download>,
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
    let mut reported: Option<Instant> = None;
    loop {
        tokio::select! {
            result = &mut fetch => return result,
            Some(now) = progress.next() => {
                if reported.is_some_and(|at| at.elapsed() < PROGRESS_INTERVAL) {
                    continue;
                }
                reported = Some(Instant::now());
                download.events.send(BackendEvent::DownloadProgress {
                    conversation: download.conversation.clone(),
                    message_id: download.message_id.clone(),
                    received: now.current as u64,
                    total: (now.total > 0).then_some(now.total as u64),
                });
            }
        }
    }
}
