// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Large files whose messages go out before they are uploaded (MSC2246), so
//! that neither the message nor what the user writes next waits for them.
//! The server holds whoever opens the file until it is there.
//!
//! What is left to upload is kept in the account's encrypted stores: it goes
//! on after a restart. Until it is done, the message shows as sending.

use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use caelum_core::rt::JoinHandle;
use caelum_core::{EventSink, Message, MessageState};
use matrix_sdk::attachment::{AttachmentInfo, Thumbnail};
use matrix_sdk::config::RequestConfig;
use matrix_sdk::media::{MediaFormat, MediaRequestParameters};
use matrix_sdk::ruma::api::client::media::{create_content_async, create_mxc_uri};
use matrix_sdk::ruma::api::error::ErrorKind;
use matrix_sdk::ruma::events::room::message::{
    AudioInfo, AudioMessageEventContent, FileInfo, FileMessageEventContent,
    ImageMessageEventContent, MessageType, RoomMessageEventContentWithoutRelation,
    TextMessageEventContent, VideoInfo, VideoMessageEventContent,
};
use matrix_sdk::ruma::events::room::{EncryptedFile, ImageInfo, MediaSource, ThumbnailInfo};
use matrix_sdk::ruma::{
    MilliSecondsSinceUnixEpoch, MxcUri, OwnedEventId, OwnedMxcUri, OwnedRoomId, OwnedTransactionId,
};
use matrix_sdk::send_queue::{LocalEcho, LocalEchoContent, RoomSendQueueUpdate};
use matrix_sdk::{Client, HttpError, Room};
use matrix_sdk_base::media::store::IgnoreMediaRetentionPolicy;
use matrix_sdk_crypto::AttachmentEncryptor;
use matrix_sdk_ui::Timeline;
use matrix_sdk_ui::timeline::{AttachmentConfig, TimelineItem};
use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, broadcast, watch};

use crate::error::SdkResult as _;

/// Smaller files are there soon enough either way.
const LARGE: usize = 1024 * 1024;
/// How many files upload at the same time.
const AT_ONCE: usize = 2;
/// How long the server has to answer that it takes a file later.
const PROMISE: Duration = Duration::from_secs(10);
/// How long to wait before trying again, at first and at most.
const FIRST_WAIT: Duration = Duration::from_secs(2);
const LONGEST_WAIT: Duration = Duration::from_secs(60);
/// An upload slower than this, in bytes a second, starts again.
const SLOWEST: usize = 8 * 1024;
/// What is left to upload, in the state store.
const LIST: &[u8] = b"anemo.uploads";

/// A file whose message went out, or is about to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct File {
    uri: OwnedMxcUri,
    room: OwnedRoomId,
    /// Its message, once the server has that.
    event: Option<OwnedEventId>,
    /// For the user.
    name: String,
    mime: String,
    /// Its bytes are encrypted, and so kept apart from those that show.
    encrypted: bool,
    /// When the server no longer takes it.
    expires: Option<MilliSecondsSinceUnixEpoch>,
}

impl File {
    /// Where the media store has the bytes to upload.
    fn stored(&self) -> MediaRequestParameters {
        let uri = match self.uri.parts() {
            // No server is called that, so nothing else is there.
            Ok((_, id)) if self.encrypted => format!("mxc://upload.anemo.invalid/{id}").into(),
            _ => self.uri.clone(),
        };
        whole(MediaSource::Plain(uri))
    }
}

fn whole(source: MediaSource) -> MediaRequestParameters {
    MediaRequestParameters {
        source,
        format: MediaFormat::File,
    }
}

/// The files that are not uploaded yet.
#[derive(Clone, Default)]
pub(crate) struct Waiting(Arc<HashSet<OwnedMxcUri>>);

impl Waiting {
    /// Shows the messages of these files as sending.
    pub(crate) fn mark(&self, items: &[Arc<TimelineItem>], messages: &mut [Message]) {
        if self.0.is_empty() {
            return;
        }
        let sending: HashSet<&str> = items
            .iter()
            .filter(|item| {
                item.as_event()
                    .and_then(|event| event.content().as_message())
                    .and_then(|message| file_of(message.msgtype()))
                    .is_some_and(|uri| self.0.contains(uri))
            })
            .map(|item| item.unique_id().0.as_str())
            .collect();
        for message in messages {
            if message.state != MessageState::Failed && sending.contains(message.id.as_str()) {
                message.state = MessageState::Sending;
            }
        }
    }
}

/// Where the file of a message is.
pub(crate) fn file_of(message: &MessageType) -> Option<&MxcUri> {
    let source = match message {
        MessageType::Image(content) => &content.source,
        MessageType::Video(content) => &content.source,
        MessageType::Audio(content) => &content.source,
        MessageType::File(content) => &content.source,
        _ => return None,
    };
    Some(match source {
        MediaSource::Plain(uri) => uri,
        MediaSource::Encrypted(file) => &file.url,
    })
}

/// A place on the server for a file that comes later.
pub(crate) struct Place {
    uri: OwnedMxcUri,
    expires: Option<MilliSecondsSinceUnixEpoch>,
    thumbnail: Option<(MediaSource, Box<ThumbnailInfo>)>,
}

#[derive(Clone)]
pub(crate) struct Uploads(Arc<Inner>);

struct Inner {
    client: Client,
    events: EventSink,
    /// As in the state store.
    files: tokio::sync::Mutex<Vec<File>>,
    waiting: watch::Sender<Waiting>,
    running: Mutex<HashMap<OwnedMxcUri, JoinHandle<()>>>,
    turns: Semaphore,
    /// The server does not do this.
    unsupported: AtomicBool,
}

impl Uploads {
    /// Goes on with what was left to upload.
    pub(crate) async fn resume(client: Client, events: EventSink) -> Self {
        let files: Vec<File> = match client.state_store().get_custom_value(LIST).await {
            Ok(Some(bytes)) => serde_json::from_slice(&bytes).unwrap_or_default(),
            _ => Vec::new(),
        };
        let uploads = Self(Arc::new(Inner {
            client,
            events,
            waiting: watch::channel(waiting(&files)).0,
            files: tokio::sync::Mutex::new(files.clone()),
            running: Mutex::default(),
            turns: Semaphore::new(AT_ONCE),
            unsupported: AtomicBool::new(false),
        }));
        for file in files {
            let sent = match uploads.0.client.get_room(&file.room) {
                Some(room) if file.event.is_none() => Sent::follow(&room).await,
                _ => None,
            };
            uploads.start(file, sent);
        }
        uploads
    }

    pub(crate) fn waiting(&self) -> watch::Receiver<Waiting> {
        self.0.waiting.subscribe()
    }

    /// Stops, to go on another time.
    pub(crate) fn stop(&self) {
        let mut running = self.0.running();
        for (_, task) in running.drain() {
            task.abort();
        }
    }

    /// The user deletes the message of the file at `uri`.
    pub(crate) async fn cancel(&self, uri: &MxcUri) {
        let task = self.0.running().remove(uri);
        if let Some(task) = task {
            task.abort();
            self.0.forget(uri).await;
        }
    }

    /// Asks the server for a place for a file, if its message can go first:
    /// if the file is large and people see something without it.
    /// `None` if it has to be uploaded first.
    pub(crate) async fn place(
        &self,
        room: &Room,
        size: usize,
        mime: &mime::Mime,
        config: &AttachmentConfig,
    ) -> Option<Place> {
        let shows_at_once = mime.type_() == mime::IMAGE && config.thumbnail.is_none();
        let voice = matches!(config.info, Some(AttachmentInfo::Voice(_)));
        if size < LARGE || shows_at_once || voice || self.0.unsupported.load(Ordering::Relaxed) {
            return None;
        }
        let client = &self.0.client;
        match client.load_or_fetch_max_upload_size().await {
            Ok(most) if size as u64 <= u64::from(most) => {}
            // What sends it the usual way says so.
            Ok(_) => return None,
            Err(e) => {
                log::info!("no limit of uploads: {e}");
                return None;
            }
        }
        let request = create_mxc_uri::v1::Request::default();
        let quick = RequestConfig::new().disable_retry().timeout(PROMISE);
        let promised = match client.send(request).with_request_config(quick).await {
            Ok(promised) => promised,
            Err(e) => {
                if e.is_endpoint_not_implemented() {
                    self.0.unsupported.store(true, Ordering::Relaxed);
                }
                log::info!("the file goes before its message: {e}");
                return None;
            }
        };
        let thumbnail = match &config.thumbnail {
            Some(thumbnail) => match upload_thumbnail(room, thumbnail).await {
                Ok(thumbnail) => Some(thumbnail),
                Err(e) => {
                    log::info!("the file goes before its message: {e:#}");
                    return None;
                }
            },
            None => None,
        };
        Some(Place {
            uri: promised.content_uri,
            expires: promised.unused_expires_at,
            thumbnail,
        })
    }

    /// Sends the message of a file, and uploads that to its place.
    pub(crate) async fn send(
        &self,
        timeline: &Timeline,
        place: Place,
        bytes: Vec<u8>,
        name: String,
        mime: &mime::Mime,
        config: AttachmentConfig,
    ) -> Result<()> {
        let Place {
            uri,
            expires,
            thumbnail,
        } = place;
        let room = timeline.room();
        let encrypted = is_encrypted(room).await?;
        let mut file = File {
            uri: uri.clone(),
            room: room.room_id().to_owned(),
            event: None,
            name: name.clone(),
            mime: mime.essence_str().to_owned(),
            encrypted,
            expires,
        };
        let (source, upload) = if encrypted {
            // The server learns nothing of an encrypted file.
            file.mime = mime::APPLICATION_OCTET_STREAM.to_string();
            let (sealed, info) = encrypt(&bytes)?;
            let sealed_file = EncryptedFile::new(uri, info.encryption_info, info.hashes);
            (MediaSource::Encrypted(Box::new(sealed_file)), Some(sealed))
        } else {
            (MediaSource::Plain(uri), None)
        };
        {
            let store = self.0.client.media_store().lock().await.into_anyhow()?;
            if let Some(upload) = upload {
                store
                    .add_media_content(&file.stored(), upload, IgnoreMediaRetentionPolicy::Yes)
                    .await
                    .into_anyhow()?;
            }
            // For this device to show it.
            store
                .add_media_content(
                    &whole(source.clone()),
                    bytes,
                    IgnoreMediaRetentionPolicy::Yes,
                )
                .await
                .into_anyhow()?;
        }
        let message = message(source, name, mime, config.info, config.caption, thumbnail);
        let mut content = RoomMessageEventContentWithoutRelation::new(message);
        if let Some(mentions) = config.mentions {
            content = content.add_mentions(mentions);
        }
        // From here on the file is known, should Anemo end.
        self.0.change(|files| files.push(file.clone())).await;
        let sent = Sent::follow(room).await;
        let sending = match config.in_reply_to {
            Some(id) => timeline.send_reply(content, id).await,
            None => timeline.send(content.with_relation(None).into()).await,
        };
        if let Err(e) = sending.into_anyhow() {
            self.0.forget(&file.uri).await;
            return Err(e);
        }
        self.start(file, sent);
        Ok(())
    }

    fn start(&self, file: File, sent: Option<Sent>) {
        let inner = self.0.clone();
        let uri = file.uri.clone();
        // Held until the task is listed, which it takes itself off.
        let mut running = self.0.running();
        let task = caelum_core::rt::spawn(async move {
            let uri = file.uri.clone();
            let learn = async {
                if let Some(sent) = sent
                    && let Some(event) = sent.event_of(&uri).await
                {
                    inner.sent(&uri, event).await;
                }
                std::future::pending::<()>().await
            };
            tokio::select! {
                () = inner.clone().run(file) => {}
                () = learn => {}
            }
        });
        running.insert(uri, task);
    }
}

impl Inner {
    fn running(&self) -> std::sync::MutexGuard<'_, HashMap<OwnedMxcUri, JoinHandle<()>>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes what is left to upload, here and in the store.
    async fn change(&self, change: impl FnOnce(&mut Vec<File>)) {
        let mut files = self.files.lock().await;
        change(&mut files);
        match serde_json::to_vec(&*files) {
            Ok(bytes) => {
                let store = self.client.state_store();
                if let Err(e) = store.set_custom_value_no_read(LIST, bytes).await {
                    log::warn!("saving what is left to upload: {e}");
                }
            }
            Err(e) => log::warn!("saving what is left to upload: {e}"),
        }
        self.waiting.send_replace(waiting(&files));
    }

    /// The server has the message of the file at `uri`.
    async fn sent(&self, uri: &MxcUri, event: OwnedEventId) {
        self.change(|files| {
            if let Some(file) = files.iter_mut().find(|file| *file.uri == *uri) {
                file.event = Some(event);
            }
        })
        .await;
    }

    async fn is_sent(&self, uri: &MxcUri) -> bool {
        let files = self.files.lock().await;
        files.iter().any(|f| *f.uri == *uri && f.event.is_some())
    }

    /// Nothing is left to do for the file at `uri`.
    async fn forget(&self, uri: &MxcUri) -> Option<File> {
        let mut found = None;
        self.change(|files| {
            if let Some(ix) = files.iter().position(|file| *file.uri == *uri) {
                found = Some(files.remove(ix));
            }
        })
        .await;
        let file = found?;
        match self.client.media_store().lock().await {
            Ok(store) => {
                let stored = file.stored();
                let done = if file.encrypted {
                    store.remove_media_content(&stored).await
                } else {
                    // It goes on showing, as long as others do.
                    let policy = IgnoreMediaRetentionPolicy::No;
                    store
                        .set_ignore_media_retention_policy(&stored, policy)
                        .await
                };
                if let Err(e) = done {
                    log::warn!("clearing up after an upload: {e}");
                }
            }
            Err(e) => log::warn!("clearing up after an upload: {e}"),
        }
        Some(file)
    }

    /// Uploads `file`, however often it takes.
    async fn run(self: Arc<Self>, file: File) {
        let result = self.upload(&file).await;
        if result.is_err() {
            // The message may still be on its way.
            for _ in 0..LONGEST_WAIT.as_secs() {
                if self.is_sent(&file.uri).await {
                    break;
                }
                caelum_core::rt::time::sleep(Duration::from_secs(1)).await;
            }
        }
        // The latest, with its message.
        let latest = self.forget(&file.uri).await;
        self.running().remove(&file.uri);
        let Err(e) = result else {
            return;
        };
        log::warn!("uploading a file whose message went out: {e:#}");
        let mut text = format!("Could not send {}: {e:#}", file.name);
        // Nobody can open what never came.
        if let Some(event) = latest.and_then(|file| file.event)
            && let Some(room) = self.client.get_room(&file.room)
        {
            match room.redact(&event, None, None).await {
                Ok(_) => text.push_str(". Its message is deleted"),
                Err(e) => log::warn!("deleting the message of a missing file: {e}"),
            }
        }
        self.events.error(text);
    }

    async fn upload(&self, file: &File) -> Result<()> {
        let _turn = self.turns.acquire().await?;
        let mut wait = FIRST_WAIT;
        loop {
            if file
                .expires
                .is_some_and(|at| MilliSecondsSinceUnixEpoch::now() >= at)
            {
                bail!("the server waited too long for it");
            }
            let bytes = self.bytes(file).await?;
            let slowest = Duration::from_secs((bytes.len() / SLOWEST) as u64).max(LONGEST_WAIT);
            let mut request = create_content_async::v3::Request::from_url(&file.uri, bytes)?;
            request.content_type = Some(file.mime.clone());
            let once = RequestConfig::new().disable_retry().timeout(slowest);
            let e = match self.client.send(request).with_request_config(once).await {
                Ok(_) => return Ok(()),
                Err(e) => e,
            };
            match e.client_api_error_kind() {
                // An earlier try came through, but not the answer to it.
                Some(ErrorKind::CannotOverwriteMedia) => return Ok(()),
                _ if passes(&e) => log::info!("an upload is tried again: {e}"),
                _ => return Err(e).into_anyhow(),
            }
            caelum_core::rt::time::sleep(wait).await;
            wait = (wait * 2).min(LONGEST_WAIT);
        }
    }

    async fn bytes(&self, file: &File) -> Result<Vec<u8>> {
        let store = self.client.media_store().lock().await.into_anyhow()?;
        store
            .get_media_content(&file.stored())
            .await
            .into_anyhow()?
            .ok_or_else(|| anyhow!("the file is gone from this device"))
    }
}

fn waiting(files: &[File]) -> Waiting {
    Waiting(Arc::new(files.iter().map(|f| f.uri.clone()).collect()))
}

/// Whether the same upload may work later: without a network, or with a
/// server that is busy, down or wants the user to sign in again.
fn passes(error: &HttpError) -> bool {
    match error {
        HttpError::Reqwest(_) | HttpError::RefreshToken(_) => true,
        _ => error.as_client_api_error().is_none_or(|e| {
            let status = e.status_code.as_u16();
            status >= 500 || status == 429 || status == 401
        }),
    }
}

/// The room's messages on their way out.
struct Sent {
    echoes: Vec<LocalEcho>,
    updates: broadcast::Receiver<RoomSendQueueUpdate>,
}

impl Sent {
    async fn follow(room: &Room) -> Option<Self> {
        let (echoes, updates) = room.send_queue().subscribe().await.ok()?;
        Some(Self { echoes, updates })
    }

    /// The event of the message with the file at `uri`, once it is sent.
    /// `None` if it does not go out.
    async fn event_of(mut self, uri: &MxcUri) -> Option<OwnedEventId> {
        let mut transaction = self.echoes.iter().find_map(|echo| has_file(echo, uri));
        loop {
            match self.updates.recv().await {
                Ok(RoomSendQueueUpdate::NewLocalEvent(echo)) if transaction.is_none() => {
                    transaction = has_file(&echo, uri);
                }
                Ok(RoomSendQueueUpdate::SentEvent {
                    transaction_id,
                    event_id,
                }) if transaction.as_ref() == Some(&transaction_id) => return Some(event_id),
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

/// The transaction of a message on its way out, if it has the file at `uri`.
fn has_file(echo: &LocalEcho, uri: &MxcUri) -> Option<OwnedTransactionId> {
    let LocalEchoContent::Event {
        serialized_event, ..
    } = &echo.content
    else {
        return None;
    };
    let (content, _) = serialized_event.raw();
    content
        .json()
        .get()
        .contains(uri.as_str())
        .then(|| echo.transaction_id.clone())
}

async fn is_encrypted(room: &Room) -> Result<bool> {
    let state = room.latest_encryption_state().await.into_anyhow()?;
    Ok(state.is_encrypted())
}

fn encrypt(bytes: &[u8]) -> Result<(Vec<u8>, matrix_sdk_crypto::MediaEncryptionInfo)> {
    let mut reader = bytes;
    let mut encryptor = AttachmentEncryptor::new(&mut reader);
    let mut sealed = Vec::with_capacity(bytes.len());
    encryptor
        .read_to_end(&mut sealed)
        .context("encrypting the file")?;
    Ok((sealed, encryptor.finish()))
}

/// The thumbnail is what people see meanwhile, so it goes first.
async fn upload_thumbnail(
    room: &Room,
    thumbnail: &Thumbnail,
) -> Result<(MediaSource, Box<ThumbnailInfo>)> {
    let client = room.client();
    let mut info = ThumbnailInfo::new();
    info.height = Some(thumbnail.height);
    info.width = Some(thumbnail.width);
    info.size = Some(thumbnail.size);
    info.mimetype = Some(thumbnail.content_type.to_string());
    let source = if is_encrypted(room).await? {
        let mut reader = thumbnail.data.as_slice();
        let file = client.upload_encrypted_file(&mut reader).await;
        MediaSource::Encrypted(Box::new(file.into_anyhow()?))
    } else {
        let bytes = thumbnail.data.clone();
        let uploaded = client.media().upload(&thumbnail.content_type, bytes, None);
        MediaSource::Plain(uploaded.await.into_anyhow()?.content_uri)
    };
    // This device has it already.
    let store = client.media_store().lock().await.into_anyhow()?;
    store
        .add_media_content(
            &whole(source.clone()),
            thumbnail.data.clone(),
            IgnoreMediaRetentionPolicy::No,
        )
        .await
        .into_anyhow()?;
    Ok((source, Box::new(info)))
}

/// The message of a file, as the SDK would make it.
fn message(
    source: MediaSource,
    name: String,
    mime: &mime::Mime,
    info: Option<AttachmentInfo>,
    caption: Option<TextMessageEventContent>,
    thumbnail: Option<(MediaSource, Box<ThumbnailInfo>)>,
) -> MessageType {
    let (body, formatted, filename) = match caption {
        Some(caption) => (caption.body, caption.formatted, Some(name)),
        None => (name, None, None),
    };
    let mimetype = Some(mime.to_string());
    let (thumbnail_source, thumbnail_info) = thumbnail.unzip();
    macro_rules! content {
        ($content:ident, $info:ident, $kind:ident $(, $field:ident)*) => {{
            let mut about = info.map($info::from).unwrap_or_default();
            let mut content = $content::new(body, source);
            content.formatted = formatted;
            content.filename = filename;
            about.mimetype = mimetype;
            $(about.$field = $field;)*
            content.info = Some(Box::new(about));
            MessageType::$kind(content)
        }};
    }
    match mime.type_() {
        mime::IMAGE => content!(
            ImageMessageEventContent,
            ImageInfo,
            Image,
            thumbnail_source,
            thumbnail_info
        ),
        mime::VIDEO => content!(
            VideoMessageEventContent,
            VideoInfo,
            Video,
            thumbnail_source,
            thumbnail_info
        ),
        mime::AUDIO => content!(AudioMessageEventContent, AudioInfo, Audio),
        _ => content!(
            FileMessageEventContent,
            FileInfo,
            File,
            thumbnail_source,
            thumbnail_info
        ),
    }
}
