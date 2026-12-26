// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Matrix backend for Anemo, built on matrix-sdk and matrix-sdk-ui.
//!
//! One account is one [`run`] task. It logs in or restores a session, starts
//! the [`SyncService`] (Simplified Sliding Sync, MSC4186), streams the room
//! list, and keeps one [`Timeline`] per open conversation.

// The SDK's services and timelines are `Send` and `Sync` everywhere but in
// the browser, where everything runs on one thread; the code that shares
// them is the same for both.
#![cfg_attr(target_family = "wasm", allow(clippy::arc_with_non_send_sync))]

mod account;
mod addresses;
mod calls;
mod code_login;
mod commands;
mod convert;
mod crypto;
mod error;
mod history;
mod html;
mod identity;
mod live_location;
mod manage;
mod media;
mod mention;
mod missed;
mod notify;
mod packs;
mod permissions;
mod poll;
mod preview;
mod push;
mod qr_login;
mod recovery;
mod register;
mod retention;
mod search;
mod space_order;
mod spaces;
mod threads;
mod uploads;
#[cfg(target_family = "wasm")]
mod web;

pub use live_location::live_share_until;

use crate::error::SdkResult as _;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use caelum_core::{
    AccountCommand, AccountEvent, EncryptionEvent, MediaEvent, RoomEvent, TimelineEvent,
    rt::JoinHandle,
};
use caelum_core::{
    BackendCommand, BackendContext, BackendEvent, Conversation, ConversationId, EncryptionStatus,
    EventSink, IdentityTrust, LoginRequest, NotifyLevel, Protocol, Reader, StartMode, Storage,
    StoredAccount, VerificationPeer, VerificationStage, secret_keys,
};
use eyeball_im::Vector;
use futures_util::StreamExt as _;
use matrix_sdk::authentication::matrix::MatrixSession;
use matrix_sdk::authentication::oauth::OAuthSession;
use matrix_sdk::authentication::oauth::registration::{
    ApplicationType, ClientMetadata, Localized, OAuthGrantType,
};
use matrix_sdk::deserialized_responses::RawAnySyncOrStrippedTimelineEvent;
use matrix_sdk::encryption::recovery::RecoveryError;
use matrix_sdk::encryption::secret_storage::SecretStorageError;
use matrix_sdk::encryption::verification::{VerificationRequest, VerificationRequestState};
use matrix_sdk::encryption::{BackupDownloadStrategy, EncryptionSettings};
use matrix_sdk::event_handler::EventHandlerHandle;
use matrix_sdk::media::MediaRequestParameters;
use matrix_sdk::ruma::api::client::receipt::create_receipt::v3::ReceiptType;
use matrix_sdk::ruma::events::key::verification::request::ToDeviceKeyVerificationRequestEvent;
use matrix_sdk::ruma::events::room::message::{
    MessageType, OriginalSyncRoomMessageEvent, RoomMessageEventContentWithoutRelation,
};
use matrix_sdk::ruma::events::{AnySyncMessageLikeEvent, AnySyncTimelineEvent};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedEventId, OwnedRoomId, OwnedUserId, RoomId, UInt, UserId};
use matrix_sdk::utils::UrlOrQuery;
#[cfg(not(target_family = "wasm"))]
use matrix_sdk::utils::local_server::{
    LocalServerBuilder, LocalServerIpAddress, LocalServerResponse,
};
use matrix_sdk::{Client, Room, RoomState, ThreadingSupport};
use matrix_sdk_ui::room_list_service::RoomListLoadingState;
use matrix_sdk_ui::room_list_service::filters::{
    new_filter_all, new_filter_any, new_filter_invite, new_filter_non_left, new_filter_not,
    new_filter_space,
};
use matrix_sdk_ui::spaces::SpaceService;
use matrix_sdk_ui::sync_service::{self, SyncService};
use matrix_sdk_ui::timeline::{
    AttachmentConfig, AttachmentSource, EventTimelineItem, RoomExt as _, Timeline, TimelineFocus,
    TimelineItem,
};
use tokio::sync::mpsc;

/// Events requested per "load older" step.
const BACK_PAGINATION: u16 = 30;
/// Pages fetched at most for one "load older" that turns up no messages.
const MAX_EMPTY_PAGES: usize = 10;
/// Pictures downloaded at once, so that a long room list does not hold up
/// the downloads a user is waiting for.
const AVATAR_FETCHES: usize = 6;
/// Distinguishes thread items from room items in commands about a message.
const THREAD_IDS: &str = "thread-";
/// Distinguishes the items of the pinned messages' timeline.
const PINNED_IDS: &str = "pinned-";
/// Events fetched for a notification's action when nothing of its
/// conversation or thread is cached: enough to find a message among them.
const NOTIFIED_PAGE: u16 = 10;
/// The name this device gets on the server.
pub(crate) const DEVICE_NAME: &str = "Anemo";
/// The homepage Anemo registers with OAuth 2.0 servers, which may show it
/// on their consent page.
const CLIENT_URI: &str = "https://caelum.im/anemo";
/// The page the browser shows once it hands the sign-in back to Anemo.
#[cfg(not(target_family = "wasm"))]
const SIGNED_IN_PAGE: &str = "<!DOCTYPE html><html><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width\"><title>Anemo</title></head>\
<body style=\"font-family:sans-serif;text-align:center;margin-top:20vh\">\
<h1>Back to Anemo</h1><p>You can close this page.</p></body></html>";

/// A stored session: from a password login, or from OAuth 2.0.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
enum StoredSession {
    // First: an OAuth session has a client ID, which a Matrix one lacks.
    OAuth(OAuthSession),
    Matrix(MatrixSession),
}

impl StoredSession {
    fn of(client: &Client) -> Option<Self> {
        client
            .oauth()
            .full_session()
            .map(Self::OAuth)
            .or_else(|| client.matrix_auth().session().map(Self::Matrix))
    }

    fn user_id(&self) -> &UserId {
        match self {
            Self::OAuth(s) => &s.user.meta.user_id,
            Self::Matrix(s) => &s.meta.user_id,
        }
    }
}

/// What runs the app's accounts.
pub const BACKEND: caelum_core::Backend = caelum_core::Backend {
    run: |ctx| Box::pin(run(ctx)),
    live_share_until,
};

/// Runs one Matrix account until it logs out, shuts down or the UI goes away.
pub async fn run(mut ctx: BackendContext) {
    let events = ctx.events.clone();
    let client = match connect(&ctx).await {
        Ok(client) => client,
        Err(e) => {
            log::error!("matrix login failed: {e:#}");
            events.send(BackendEvent::LoginFailed(format!("{e:#}")));
            return;
        }
    };
    // Drop the sign-in credentials or QR payload once the client owns the session.
    ctx.mode = StartMode::Restore;
    let result = match Session::new(client, ctx).await {
        Ok(session) => session.run().await,
        Err(e) => Err(e),
    };
    if let Err(e) = result {
        log::error!("matrix backend stopped: {e:#}");
        events.send(BackendEvent::Error(format!("Matrix: {e:#}")));
    }
}

async fn connect(ctx: &BackendContext) -> Result<Client> {
    let storage = &ctx.storage;
    let store_dir = storage.account_dir(&ctx.account)?.join("matrix");
    let passphrase = store_passphrase(storage, ctx)?;

    if !matches!(ctx.mode, StartMode::Restore) {
        ctx.events.send(BackendEvent::Status("Signing in…".into()));
        // A failed earlier attempt may have left a store without a session.
        #[cfg(not(target_family = "wasm"))]
        if store_dir.exists() {
            std::fs::remove_dir_all(&store_dir)?;
        }
        #[cfg(target_family = "wasm")]
        {
            web::delete_stores(&store_dir.to_string_lossy()).await?;
            let dir = storage.account_dir(&ctx.account)?;
            let _ = caelum_core::fs::remove_file(search::marker(&dir));
            let _ = caelum_core::fs::remove_file(history::file(&dir));
        }
    }
    let client = match &ctx.mode {
        StartMode::Login(request) => {
            let client = build_client(&request_server(request)?, &store_dir, &passphrase).await?;
            // A server with OAuth 2.0 makes accounts on its own page.
            let oauth_signup = request.register
                && !request.browser
                && client.oauth().server_metadata().await.is_ok();
            if request.qr {
                qr_login::sign_in_showing(&client, ctx).await?;
            } else if request.code {
                code_login::sign_in(&client, ctx).await?;
            } else if request.browser || oauth_signup {
                sign_in_with_browser(&client, ctx, request).await?;
            } else if request.register {
                register::register(&client, request).await?;
            } else {
                client
                    .matrix_auth()
                    .login_username(&request.user, &request.password)
                    .initial_device_display_name(DEVICE_NAME)
                    .await
                    .into_anyhow()
                    .context("login rejected")?;
            }
            client
        }
        StartMode::QrLogin(bytes) => tokio::select! {
            biased;
            () = cancelled(ctx) => bail!("Sign-in cancelled."),
            result = qr_login::sign_in(bytes, &store_dir, &passphrase, &ctx.events) => result?,
        },
        StartMode::Restore => {
            ctx.events
                .send(BackendEvent::Status("Restoring session…".into()));
            let account = storage
                .load_accounts()
                .into_iter()
                .find(|a| a.id == ctx.account)
                .ok_or_else(|| anyhow!("account not found"))?;
            let session: StoredSession = serde_json::from_str(
                &storage
                    .secret(&ctx.account, secret_keys::MATRIX_SESSION)
                    .ok_or_else(|| anyhow!("no stored session; sign in again"))?,
            )?;
            let client = build_client(&account.server, &store_dir, &passphrase).await?;
            match session {
                StoredSession::OAuth(session) => {
                    client.restore_session(session).await.into_anyhow()?
                }
                StoredSession::Matrix(session) => {
                    client.restore_session(session).await.into_anyhow()?
                }
            }
            return Ok(client);
        }
    };
    let session = StoredSession::of(&client).ok_or_else(|| anyhow!("no session after login"))?;
    storage.set_secret(
        &ctx.account,
        secret_keys::MATRIX_SESSION,
        &serde_json::to_string(&session)?,
    )?;
    storage.save_account(StoredAccount {
        id: ctx.account.clone(),
        protocol: Protocol::Matrix,
        user_id: session.user_id().to_string(),
        server: client.homeserver().to_string(),
    })?;
    Ok(client)
}

/// Signs in on the homeserver's web page (OAuth 2.0, MSC3861): registers
/// Anemo as a native client whose redirect goes to a server on 127.0.0.1
/// (RFC 8252), has the UI open the page, and waits for the browser to come
/// back, or for the user to cancel. In the browser Anemo registers as a
/// web client instead, whose redirect comes back to its own page in the
/// window the UI opened (see `web::redirected`).
async fn sign_in_with_browser(
    client: &Client,
    ctx: &BackendContext,
    request: &LoginRequest,
) -> Result<()> {
    let oauth = client.oauth();
    if let Err(e) = oauth.server_metadata().await {
        log::info!("no OAuth 2.0 server: {e}");
        if register::offers_sso(client).await {
            return sign_in_with_sso(client, ctx).await;
        }
        anyhow::bail!(
            "{} does not offer signing in with the browser. Sign in with a password.",
            client.homeserver()
        );
    }
    #[cfg(not(target_family = "wasm"))]
    let (redirect_uri, metadata, redirected) = {
        let (redirect_uri, redirected) = LocalServerBuilder::new()
            .ip_address(LocalServerIpAddress::Localhostv4)
            .response(LocalServerResponse::Html(SIGNED_IN_PAGE.into()))
            .spawn()
            .await
            .context("listening for the browser")?;
        // Tuwunel requires loopback registration without a port. Keep the
        // listener's ephemeral port in the authorization request (RFC 8252 §7.3).
        let mut registered_uri = redirect_uri.clone();
        registered_uri
            .set_port(None)
            .map_err(|_| anyhow!("invalid loopback redirect URI"))?;
        let metadata = ClientMetadata::new(
            ApplicationType::Native,
            vec![OAuthGrantType::AuthorizationCode {
                redirect_uris: vec![registered_uri],
            }],
            Localized::new(CLIENT_URI.parse()?, []),
        );
        let redirected = async move { redirected.await.map(|query| query.0) };
        (redirect_uri, metadata, redirected)
    };
    #[cfg(target_family = "wasm")]
    let (redirect_uri, metadata, redirected) = {
        let redirect_uri = web::redirect_uri()?;
        let metadata = ClientMetadata::new(
            ApplicationType::Web,
            vec![OAuthGrantType::AuthorizationCode {
                redirect_uris: vec![redirect_uri.clone()],
            }],
            Localized::new(web::client_uri()?, []),
        );
        (redirect_uri, metadata, web::redirected())
    };
    let mut metadata = metadata;
    metadata.client_name = Some(Localized::new("Anemo".to_owned(), []));
    let mut login = oauth.login(redirect_uri, None, Some(Raw::new(&metadata)?.into()), None);
    if let Ok(user_id) = <&UserId>::try_from(request.user.trim()) {
        login = login.user_id_hint(user_id);
    }
    if request.register {
        use matrix_sdk::ruma::api::client::discovery::get_authorization_server_metadata::v1::Prompt;
        login = login.prompt(vec![Prompt::Create]);
    }
    let auth = match login.build().await.into_anyhow() {
        Ok(auth) => auth,
        // Sign-in services take web apps only from secure pages (MAS's
        // default policy), and say so only as an invalid address.
        #[cfg(target_family = "wasm")]
        Err(e) if !web::secure_page() && format!("{e:#}").contains("invalid_redirect_uri") => {
            bail!(
                "This server's sign-in service accepts web apps only on pages served over \
                 https. Open Anemo over https to sign in this way."
            )
        }
        Err(e) => return Err(e.context("registering with the sign-in service")),
    };
    ctx.events
        .send(BackendEvent::ContinueInBrowser(auth.url.to_string()));
    #[cfg(not(target_family = "wasm"))]
    let waiting = "Continue in your browser…";
    #[cfg(target_family = "wasm")]
    let waiting = "Continue in the new tab…";
    ctx.events.send(BackendEvent::Status(waiting.into()));
    let query = tokio::select! {
        query = redirected => query,
        () = cancelled(ctx) => None,
    };
    let Some(query) = query else {
        oauth.abort_login(&auth.state).await;
        anyhow::bail!("Sign-in cancelled.");
    };
    ctx.events.send(BackendEvent::Status("Signing in…".into()));
    // The code can be exchanged only once. Android cuts the network of apps
    // in the background, where Anemo is while the browser has the
    // redirect, so first wait until the server can be reached.
    let mut delay = Duration::from_millis(500);
    while let Err(e) = oauth.server_metadata().await {
        log::info!("waiting for the server before finishing the sign-in: {e}");
        tokio::select! {
            () = caelum_core::rt::time::sleep(delay) => {}
            () = cancelled(ctx) => {
                oauth.abort_login(&auth.state).await;
                anyhow::bail!("Sign-in cancelled.");
            }
        }
        delay = (delay * 2).min(Duration::from_secs(5));
    }
    oauth
        .finish_login(UrlOrQuery::Query(query))
        .await
        .into_anyhow()
        .context("finishing the sign-in")?;
    if let Some(device) = client.device_id()
        && let Err(e) = client.rename_device(device, DEVICE_NAME).await
    {
        log::warn!("naming this device: {e}");
    }
    Ok(())
}

/// Signs in through the server's older single sign-on page, which sends
/// the browser back to Anemo as the OAuth 2.0 sign-in does.
async fn sign_in_with_sso(client: &Client, ctx: &BackendContext) -> Result<()> {
    #[cfg(not(target_family = "wasm"))]
    {
        let (redirect_uri, redirected) = LocalServerBuilder::new()
            .ip_address(LocalServerIpAddress::Localhostv4)
            .response(LocalServerResponse::Html(SIGNED_IN_PAGE.into()))
            .spawn()
            .await
            .context("listening for the browser")?;
        let redirected = async move { redirected.await.map(|query| query.0) };
        register::sign_in_with_sso(client, ctx, redirect_uri.as_str(), redirected).await?;
    }
    #[cfg(target_family = "wasm")]
    register::sign_in_with_sso(
        client,
        ctx,
        web::redirect_uri()?.as_str(),
        web::redirected(),
    )
    .await?;
    Ok(())
}

/// Boxes a stream for the task that reads it. In the browser, matrix-sdk's
/// streams are not `Send`, and need not be.
#[cfg(not(target_family = "wasm"))]
fn box_stream<'a, S>(stream: S) -> futures_util::stream::BoxStream<'a, S::Item>
where
    S: futures_util::Stream + Send + 'a,
{
    futures_util::StreamExt::boxed(stream)
}

/// Boxes a stream for the task that reads it. In the browser, matrix-sdk's
/// streams are not `Send`, and need not be.
#[cfg(target_family = "wasm")]
fn box_stream<'a, S>(stream: S) -> futures_util::stream::LocalBoxStream<'a, S::Item>
where
    S: futures_util::Stream + 'a,
{
    futures_util::StreamExt::boxed_local(stream)
}

/// Resolves once the UI asks the backend to stop or goes away.
pub(crate) async fn cancelled(ctx: &BackendContext) {
    loop {
        match ctx.commands.recv().await {
            Ok(BackendCommand::Shutdown | BackendCommand::Logout) | Err(_) => return,
            Ok(other) => log::debug!("ignoring {other:?} while signing in"),
        }
    }
}

/// The server to contact for a login: the form's server field, or the server
/// part of a full MXID.
fn request_server(request: &LoginRequest) -> Result<String> {
    let server = request.server.trim();
    if !server.is_empty() {
        return Ok(server.to_owned());
    }
    let user_id = <&UserId>::try_from(request.user.trim())
        .map_err(|_| anyhow!("enter a homeserver, or a full user ID like @you:example.org"))?;
    Ok(user_id.server_name().to_string())
}

/// A client for `server` whose stores are at `store_dir`: SQLite databases
/// in that folder, or in the browser IndexedDB databases named after it.
async fn build_client(server: &str, store_dir: &Path, passphrase: &str) -> Result<Client> {
    #[allow(unused_mut)]
    let mut builder = Client::builder();
    // Where the platform gives the authorities to trust (Android) rather
    // than a verifier to ask, only those; otherwise reqwest asks the
    // platform's verifier.
    #[cfg(not(target_family = "wasm"))]
    if let Some(config) = caelum_core::tls::http_config() {
        builder = builder.http_client(http_client(config)?);
    }
    #[cfg(not(target_family = "wasm"))]
    let builder = builder
        // Databases made before matrix-sdk 0.21 are rewritten once, so that
        // like new ones they give the space of deleted messages, rooms and
        // media back instead of keeping it for later.
        .sqlite_store_with_config_and_cache_path(
            matrix_sdk::SqliteStoreConfig::new(store_dir)
                .passphrase(Some(passphrase))
                .convert_to_incremental_auto_vacuum(true),
            None::<&Path>,
        )
        // Message search, in an index of the messages this device loaded,
        // encrypted like the stores.
        .search_index_store(
            matrix_sdk::search_index::SearchIndexStoreKind::EncryptedDirectory(
                store_dir.join("search"),
                passphrase.to_owned(),
            ),
        )
        // Only one process opens an account's stores. The lock against others
        // writes to the database 20 times a second, all the time, which a
        // phone that stays connected pays for with its battery.
        .cross_process_store_config(
            matrix_sdk_common::cross_process_lock::CrossProcessLockConfig::SingleProcess,
        );
    #[cfg(target_family = "wasm")]
    let builder = builder.indexeddb_store(&store_dir.to_string_lossy(), Some(passphrase));
    builder
        // For `search::fill_index`, the only thing that uses it.
        .with_enable_automatic_back_pagination(true)
        .server_name_or_homeserver_url(server)
        .handle_refresh_tokens()
        // Thread summaries, timelines of one thread, and following threads
        // where the server knows about that.
        .with_threading_support(ThreadingSupport::Enabled {
            with_subscriptions: true,
        })
        // Set up cross-signing and key backup for accounts that lack them,
        // and fetch keys from the backup for messages that fail to decrypt.
        .with_encryption_settings(EncryptionSettings {
            auto_enable_cross_signing: true,
            auto_enable_backups: true,
            backup_download_strategy: BackupDownloadStrategy::AfterDecryptionFailure,
        })
        .build()
        .await
        .into_anyhow()
        .with_context(|| format!("cannot reach homeserver {server}"))
}

/// The HTTP client the SDK would make, with `config` for TLS, which it does
/// not take. The SDK sets the timeout on each request.
#[cfg(not(target_family = "wasm"))]
fn http_client(config: impl std::any::Any) -> Result<matrix_sdk::reqwest::Client> {
    Ok(matrix_sdk::reqwest::Client::builder()
        .user_agent("matrix-rust-sdk")
        .http2_keep_alive_interval(std::time::Duration::from_secs(10))
        .http2_keep_alive_timeout(std::time::Duration::from_secs(5))
        .http2_keep_alive_while_idle(true)
        .tls_backend_preconfigured(config)
        .build()?)
}

/// The passphrase that encrypts the local sqlite stores, created on first use.
fn store_passphrase(storage: &Storage, ctx: &BackendContext) -> Result<String> {
    if let Some(existing) = storage.secret(&ctx.account, secret_keys::MATRIX_STORE_PASSPHRASE) {
        return Ok(existing);
    }
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("no randomness: {e}"))?;
    let passphrase: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    storage.set_secret(
        &ctx.account,
        secret_keys::MATRIX_STORE_PASSPHRASE,
        &passphrase,
    )?;
    Ok(passphrase)
}

struct OpenTimeline {
    timeline: Arc<Timeline>,
    // Dropping this timeline cancels its outstanding pagination.
    history: caelum_core::rt::JoinSet<()>,
    task: JoinHandle<()>,
    /// Streams the room's pinned messages.
    pinned: JoinHandle<()>,
    /// Lists the room's members again when they change.
    members: JoinHandle<()>,
    /// The UI asked for the member list, so it gets every change to it.
    members_listed: Arc<std::sync::atomic::AtomicBool>,
}

impl OpenTimeline {
    fn abort(&self) {
        self.task.abort();
        self.pinned.abort();
        self.members.abort();
    }
}

/// The thread open in a room.
struct OpenThread {
    /// Its first message, by its id in the room's timeline.
    root: String,
    timeline: Arc<Timeline>,
    // Dropping this timeline cancels its outstanding pagination.
    history: caelum_core::rt::JoinSet<()>,
    task: JoinHandle<()>,
    /// Tells the UI whether the user follows it.
    follow: JoinHandle<()>,
}

/// A device verification in progress and the task reporting its stages.
struct Flow {
    request: VerificationRequest,
    task: JoinHandle<()>,
}

struct Session {
    client: Client,
    ctx: BackendContext,
    sync: Arc<SyncService>,
    timelines: HashMap<ConversationId, OpenTimeline>,
    threads: HashMap<ConversationId, OpenThread>,
    thread_list: Option<threads::List>,
    grant: Option<qr_login::Grant>,
    encryption: EncryptionStatus,
    verification: Option<Flow>,
    /// A reset of the user's encryption identity waiting for the password
    /// or for approval in the browser.
    reset: Option<recovery::PendingReset>,
    /// The address being linked to the account.
    adding_address: Option<addresses::Adding>,
    /// Verification requests other devices sent to this one.
    incoming: mpsc::UnboundedReceiver<VerificationRequest>,
    incoming_handlers: [EventHandlerHandle; 3],
    /// Rooms the user is invited to and has open in the UI, which get a
    /// timeline once joined.
    open_invites: HashSet<ConversationId>,
    /// The push rules, read for each room's notification level.
    notify_settings: matrix_sdk::notification_settings::NotificationSettings,
    /// When the session started: older events notify no one.
    started_ms: i64,
    /// Events notified, from the sync or from pushes.
    notified: push::Notified,
    notifier: notify::Notifier,
    /// How far earlier sessions got, to notify what came after them.
    missed: missed::Missed,
    /// The spaces the user joined, and the rooms in them.
    spaces: Arc<SpaceService>,
    /// Held while a change to an image pack is on its way (see `packs`).
    pack_edits: Arc<tokio::sync::Mutex<()>>,
    /// The rooms of the space the user browses.
    space_listing: Option<spaces::Listing>,
    /// Limits how many pictures download at once.
    avatar_fetches: Arc<tokio::sync::Semaphore>,
    /// Settings of the account kept on this device.
    settings: account::Settings,
    /// Whether rooms are in the server's directory, once asked.
    published: std::sync::Mutex<HashMap<OwnedRoomId, bool>>,
    /// The room version the server makes new rooms with, once asked
    /// (`Some(None)` when the server did not say).
    default_room_version: std::sync::Mutex<Option<Option<String>>>,
    /// The room directory the user browses.
    directory: Option<manage::Directory>,
    /// Availability of people, as fetched.
    presence_found: (
        mpsc::UnboundedSender<Vec<PresenceFound>>,
        mpsc::UnboundedReceiver<Vec<PresenceFound>>,
    ),
    /// Rooms whose tags changed.
    tags_changed: mpsc::UnboundedReceiver<OwnedRoomId>,
    tags_handler: EventHandlerHandle,
    /// How long rooms keep messages, and which have expired.
    retention: tokio::sync::watch::Receiver<retention::Retention>,
    /// Files whose messages went out before them.
    uploads: uploads::Uploads,
    /// The rooms that are told where the user goes.
    live_locations: live_location::LiveLocations,
    calls: calls::Calls,
    /// Looks for expired messages again.
    retention_check: Arc<tokio::sync::Notify>,
    /// How far back a search goes, and what extends that.
    index_reach: tokio::sync::watch::Receiver<search::Reach>,
    index_filling: Option<JoinHandle<()>>,
    /// The rooms whose whole history is on this device, and what loads
    /// that.
    history: tokio::sync::watch::Receiver<history::Loaded>,
    history_loading: Option<JoinHandle<()>>,
    /// The rooms with a timeline.
    open_rooms: tokio::sync::watch::Sender<HashSet<OwnedRoomId>>,
    /// Going on with a search through older history.
    searching_further: Option<JoinHandle<()>>,
}

/// A person's availability, or `None` where the server does not share it.
pub(crate) type PresenceFound = (OwnedUserId, Option<(caelum_core::Presence, Option<String>)>);

/// How often the availability of direct chat peers is fetched again, while
/// the app is in front.
const PRESENCE_POLL: Duration = Duration::from_secs(180);

impl Session {
    async fn new(client: Client, ctx: BackendContext) -> Result<Self> {
        // Offline mode keeps the service alive through network loss and
        // resumes on its own once the homeserver is reachable again.
        let sync = SyncService::builder(client.clone())
            .with_offline_mode()
            .build()
            .await
            .into_anyhow()
            .context("starting sync")?;
        let (incoming_tx, incoming) = mpsc::unbounded_channel();
        let to_device_tx = incoming_tx.clone();
        let to_device = client.add_event_handler(
            move |event: ToDeviceKeyVerificationRequestEvent, client: Client| {
                let incoming = to_device_tx.clone();
                async move {
                    let request = client
                        .encryption()
                        .get_verification_request(&event.sender, &event.content.transaction_id)
                        .await;
                    if let Some(request) = request {
                        let _ = incoming.send(request);
                    }
                }
            },
        );
        // Other people ask in a room, usually the direct chat, with a
        // message addressed to the user.
        let in_room =
            client.add_event_handler(move |event: OriginalSyncRoomMessageEvent, client: Client| {
                let incoming = incoming_tx.clone();
                async move {
                    let MessageType::VerificationRequest(content) = &event.content.msgtype else {
                        return;
                    };
                    if Some(content.to.as_ref()) != client.user_id() {
                        return;
                    }
                    let request = client
                        .encryption()
                        .get_verification_request(&event.sender, &event.event_id)
                        .await;
                    // Old requests the crypto store let lapse come back as None.
                    if let Some(request) = request.filter(|r| !r.is_done() && !r.is_cancelled()) {
                        let _ = incoming.send(request);
                    }
                }
            });
        // The SDK queues its answers to verification steps that arrive in a
        // room, but sends that queue only when the encryption sync gets a
        // response, which can take its whole long poll of 30 seconds. A
        // message to this device ends the poll at once.
        let steps = client.add_event_handler(
            |event: AnySyncMessageLikeEvent, client: Client| async move {
                use AnySyncMessageLikeEvent::*;
                let step = matches!(
                    event,
                    KeyVerificationReady(_)
                        | KeyVerificationStart(_)
                        | KeyVerificationAccept(_)
                        | KeyVerificationKey(_)
                        | KeyVerificationMac(_)
                        | KeyVerificationDone(_)
                );
                if step && Some(event.sender()) != client.user_id() {
                    wake_encryption_sync(&client).await;
                }
            },
        );
        let incoming_handlers = [to_device, in_room, steps];
        // What the push rules say notifies, as it syncs. Invitations
        // already known were notified in an earlier session.
        let own = client.user_id().context("no user id")?.to_owned();
        let started_ms = caelum_core::now_ms();
        let known_invites: Arc<HashSet<OwnedRoomId>> = Arc::new(
            client
                .invited_rooms()
                .iter()
                .map(|r| r.room_id().to_owned())
                .collect(),
        );
        let notifier = notify::Notifier::start(ctx.events.clone());
        let handler_notifier = notifier.clone();
        let notified = push::Notified::default();
        let handler_notified = notified.clone();
        client
            .register_notification_handler(move |notification, room: Room, _| {
                let notifier = handler_notifier.clone();
                let own = own.clone();
                let known_invites = known_invites.clone();
                let notified = handler_notified.clone();
                async move {
                    if let RawAnySyncOrStrippedTimelineEvent::Sync(raw) = &notification.event
                        && matrix_sdk_common::serde_helpers::extract_thread_root(raw).is_some()
                        && notify::follows_threads(&room.client()).await
                    {
                        return;
                    }
                    let described =
                        notify::describe(&notification, &room, &own, started_ms, &known_invites)
                            .await;
                    let event_id = match &notification.event {
                        RawAnySyncOrStrippedTimelineEvent::Sync(raw) => {
                            raw.get_field::<OwnedEventId>("event_id").ok().flatten()
                        }
                        RawAnySyncOrStrippedTimelineEvent::Stripped(_) => None,
                    };
                    let Some(described) = described else {
                        return;
                    };
                    // Keys sync apart from the rooms, and may come after
                    // the message they are for.
                    if let RawAnySyncOrStrippedTimelineEvent::Sync(raw) = &notification.event
                        && push::is_encrypted(raw)
                        && let Some(event_id) = event_id
                    {
                        caelum_core::rt::spawn(push::notify_pushed(
                            room.client(),
                            room.room_id().to_owned(),
                            event_id,
                            own,
                            notified,
                            notifier,
                        ));
                        return;
                    }
                    if event_id.is_none_or(|id| notified.first_time(&id)) {
                        notifier.send(&room.client(), described);
                    }
                }
            })
            .await;
        let notify_settings = client.notification_settings().await;
        let spaces = Arc::new(SpaceService::new(client.clone()).await);
        let settings = account::Settings::load(&ctx.storage.account_dir(&ctx.account)?);
        let missed = missed::Missed::load(ctx.storage.account_dir(&ctx.account).ok());
        // The SDK reads only a room's favourite and low priority tags
        // without being asked; the user's own groups are read when the tags
        // change.
        let (tags_tx, tags_changed) = mpsc::unbounded_channel();
        let uploads = uploads::Uploads::resume(client.clone(), ctx.events.clone()).await;
        let live_locations = live_location::LiveLocations::resume(client.clone(), &ctx);
        let (ringing, rang) = caelum_core::RingingCalls::load(&ctx.storage, &ctx.account);
        let calls = calls::Calls::start(client.clone(), ctx.events.clone(), ringing, rang)?;
        let client_for_retention = client.clone();
        let retention_check = Arc::new(tokio::sync::Notify::new());
        let tags_handler = client.add_event_handler(
            move |_: matrix_sdk::ruma::events::tag::TagEvent, room: Room| {
                let _ = tags_tx.send(room.room_id().to_owned());
                async {}
            },
        );
        Ok(Self {
            client,
            ctx,
            sync: Arc::new(sync),
            timelines: HashMap::new(),
            threads: HashMap::new(),
            thread_list: None,
            grant: None,
            encryption: EncryptionStatus::default(),
            verification: None,
            reset: None,
            adding_address: None,
            incoming,
            incoming_handlers,
            open_invites: HashSet::new(),
            notify_settings,
            started_ms,
            notified,
            notifier,
            missed,
            spaces,
            pack_edits: Arc::default(),
            space_listing: None,
            avatar_fetches: Arc::new(tokio::sync::Semaphore::new(AVATAR_FETCHES)),
            settings,
            published: Default::default(),
            default_room_version: Default::default(),
            directory: None,
            presence_found: mpsc::unbounded_channel(),
            tags_changed,
            tags_handler,
            uploads,
            live_locations,
            calls,
            retention: retention::follow(client_for_retention, retention_check.clone()),
            retention_check,
            index_reach: tokio::sync::watch::channel(search::Reach::default()).1,
            index_filling: None,
            history: tokio::sync::watch::channel(Default::default()).1,
            history_loading: None,
            open_rooms: Default::default(),
            searching_further: None,
        })
    }

    /// Fetches the availability of `users` again.
    fn poll_presence(&self, users: &HashSet<OwnedUserId>) {
        if !users.is_empty() {
            account::poll_presence(
                self.client.clone(),
                users.iter().cloned().collect(),
                self.presence_found.0.clone(),
            );
        }
    }

    /// Starts loading the last months of every room to search them.
    fn fill_search_index(&mut self) {
        let Ok(dir) = self.ctx.storage.account_dir(&self.ctx.account) else {
            return;
        };
        let (reach, index_reach) = tokio::sync::watch::channel(search::Reach::Filling);
        self.index_reach = index_reach;
        let client = self.client.clone();
        let check = self.retention_check.clone();
        self.index_filling = Some(caelum_core::rt::spawn(async move {
            search::fill_index(client, search::marker(&dir), reach).await;
            // Some of what loaded may have expired.
            check.notify_one();
        }));
        self.load_history();
    }

    /// Starts loading the whole history of every room to search it, or
    /// stops that, as the user chose.
    pub(crate) fn load_history(&mut self) {
        if let Some(loading) = self.history_loading.take() {
            loading.abort();
        }
        let Ok(dir) = self.ctx.storage.account_dir(&self.ctx.account) else {
            return;
        };
        let file = history::file(&dir);
        // Kept when it is turned off: what is loaded stays.
        let (loaded, history) = tokio::sync::watch::channel(history::before(&file));
        self.history = history;
        if self.settings.loads_history && self.index_filling.is_some() {
            self.history_loading = Some(caelum_core::rt::spawn(history::load(
                self.client.clone(),
                file,
                self.index_reach.clone(),
                self.open_rooms.subscribe(),
                loaded,
                self.retention_check.clone(),
            )));
        }
    }

    async fn run(mut self) -> Result<()> {
        let events = self.ctx.events.clone();
        let user_id = self
            .client
            .user_id()
            .map(|u| u.to_string())
            .unwrap_or_default();
        events.send(BackendEvent::LoggedIn { user_id });
        qr_login::check_grant_support(&self.client, &events);
        self.send_account_page().await;
        events.send(BackendEvent::Status("Syncing…".into()));
        events.send(AccountEvent::PrivateReceipts(
            self.settings.private_receipts,
        ));
        events.send(AccountEvent::LoadsHistory(self.settings.loads_history));
        account::follow_ignored(&self.client, events.clone());
        self.send_own_presence();

        let mut updates = self.client.subscribe_to_all_room_updates();
        let mut unread = threads::Unread::restore(&self.client).await;
        self.sync.start().await;
        let mut sync_state = self.sync.state();
        let mut session_changes = self.client.subscribe_to_session_changes();
        let encryption = self.client.encryption();
        let mut device_trust = encryption.verification_state();
        let mut recovery_state = pin!(encryption.recovery().state_stream());
        self.encryption.device = crypto::device_trust(device_trust.get());
        self.encryption.recovery = crypto::recovery_status(encryption.recovery().state());
        events.send(EncryptionEvent::Encryption(self.encryption));

        let room_list_service = self.sync.room_list_service();
        let all_rooms = room_list_service.all_rooms().await.into_anyhow()?;
        // Both the switcher and notification navigation need every room.
        // The SDK otherwise exposes only the first page of its local list.
        let (room_stream, controller) = all_rooms.entries_with_dynamic_adapters(usize::MAX);
        // Spaces the user joined show as filters (`Spaces`) rather than as
        // conversations; invitations to them do show, to be answered.
        controller.set_filter(Box::new(new_filter_all(vec![
            Box::new(new_filter_non_left()),
            Box::new(new_filter_any(vec![
                Box::new(new_filter_not(Box::new(new_filter_space()))),
                Box::new(new_filter_invite()),
            ])),
        ])));
        let (filters, mut filter_updates) = self.spaces.subscribe_to_space_filters().await;
        let mut space_filters = filters;
        events.send(RoomEvent::Spaces(
            spaces::spaces(&self.client, space_filters.iter()).await,
        ));
        self.send_own_avatar();
        let mut room_stream = pin!(room_stream);
        // "Syncing…" lasts until the room list first loads, as it does for an
        // account without rooms too. `start` has already set the service to
        // running, so its state stream reports only later changes.
        let mut loading = all_rooms.loading_state();
        let mut loaded = false;
        let mut rooms: Vector<matrix_sdk_ui::room_list_service::RoomListItem> = Vector::new();
        // What each invitation says. Read again on each change, as an
        // invitation's state may sync after the room is listed.
        let mut invites: HashMap<OwnedRoomId, convert::InviteInfo> = HashMap::new();
        // The trust of direct chat peers; `None` for those without an
        // identity. Read once, then kept current by the identity stream.
        let mut peers: HashMap<OwnedUserId, Option<IdentityTrust>> = HashMap::new();
        let mut identity_updates = pin!(encryption.user_identities_stream().await.into_anyhow()?);

        // Each room's notification level, from the push rules; read again
        // when they change, here or in another client.
        let mut levels: HashMap<OwnedRoomId, NotifyLevel> = HashMap::new();
        let mut rule_changes = self.notify_settings.subscribe_to_changes();
        let mut rules_open = true;
        self.send_notify_defaults().await;
        // Each room's latest message. The SDK works one out only for the
        // rooms it is told to watch, and updates the room list when it does.
        let mut previews = convert::Previews::default();
        let mut watched: HashSet<OwnedRoomId> = HashSet::new();
        // The user's own groups of each room, read for rooms not seen yet
        // and when a room's tags change.
        let mut tags: HashMap<OwnedRoomId, Vec<String>> = HashMap::new();
        // The availability of direct chat peers, fetched now and then.
        let mut presence: HashMap<OwnedUserId, (caelum_core::Presence, Option<String>)> =
            HashMap::new();
        let mut presence_poll = caelum_core::rt::time::interval(PRESENCE_POLL);
        let mut asked_presence: HashSet<OwnedUserId> = HashSet::new();
        // In the background nobody looks at it: a poll waits until the app
        // is in front again.
        let mut in_background = false;
        let mut presence_due = false;
        loop {
            tokio::select! {
                update = updates.recv() => {
                    match update {
                        Ok(update) => {
                            for (room, changes) in update.joined {
                                if let Some(since) = self.missed.synced(&room, &changes.timeline.events) {
                                    self.notify_missed(&room, since);
                                }
                                let mut replies = Vec::new();
                                for event in changes.timeline.events {
                                    if let Some(root) = matrix_sdk_common::serde_helpers::extract_thread_root(event.raw()) {
                                        unread.watch(&self.client, &room, root).await;
                                        replies.push(event.raw().clone());
                                    }
                                }
                                if !replies.is_empty() {
                                    self.notify_thread_replies(&room, replies);
                                }
                            }
                            self.missed.save(false);
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        Err(e) => log::warn!("thread updates: {e}"),
                    }
                }
                Some(change) = unread.changes.next(), if !unread.changes.is_empty() => {
                    if unread.apply(&self.client, change).await {
                        events.send(RoomEvent::ConversationsReset(conversations(&rooms, &invites, &peers, &levels, &unread, &previews, &tags, &presence)));
                    }
                }
                diffs = room_stream.next() => {
                    let Some(diffs) = diffs else { break };
                    for diff in diffs {
                        diff.apply(&mut rooms);
                    }
                    invites.clear();
                    for room in rooms.iter() {
                        if room.state() == RoomState::Invited {
                            let info = convert::InviteInfo::of(room).await;
                            invites.insert(room.room_id().to_owned(), info);
                        }
                        if let Some(user) = convert::direct_peer(room)
                            && !peers.contains_key(&user)
                        {
                            let trust = self.peer_trust(&user).await;
                            peers.insert(user, trust);
                        }
                    }
                    let unknown: Vec<OwnedRoomId> = rooms
                        .iter()
                        .map(|r| r.room_id().to_owned())
                        .filter(|id| !levels.contains_key(id))
                        .collect();
                    levels.extend(notify::levels(&self.notify_settings, &unknown).await);
                    if let Some(latest) = self.client.latest_events().await {
                        for room in rooms.iter() {
                            if watched.insert(room.room_id().to_owned())
                                && let Err(e) = latest.listen_to_room(room.room_id()).await
                            {
                                log::warn!("latest event of {}: {e}", room.room_id());
                            }
                        }
                    }
                    let listed: Vec<Room> = rooms.iter().map(|room| (**room).clone()).collect();
                    previews.refresh(&listed).await;
                    for room in &listed {
                        if !tags.contains_key(room.room_id()) {
                            tags.insert(room.room_id().to_owned(), convert::user_tags(room).await);
                        }
                    }
                    // New direct chat peers have their availability asked at
                    // once; the others at the next poll.
                    let new_peers: Vec<OwnedUserId> = rooms
                        .iter()
                        .filter_map(|room| convert::direct_peer(room))
                        .filter(|user| asked_presence.insert(user.clone()))
                        .collect();
                    if !new_peers.is_empty() {
                        account::poll_presence(self.client.clone(), new_peers, self.presence_found.0.clone());
                    }
                    if !events.send(RoomEvent::ConversationsReset(conversations(&rooms, &invites, &peers, &levels, &unread, &previews, &tags, &presence))) {
                        break;
                    }
                    // A name, topic or power level of an open room may have
                    // changed.
                    let open: Vec<ConversationId> = self.timelines.keys().cloned().collect();
                    for id in open {
                        if let Ok(room) = self.room(&id) {
                            self.send_details(&room).await;
                        }
                    }
                }
                changed = rule_changes.recv(), if rules_open => {
                    if let Err(tokio::sync::broadcast::error::RecvError::Closed) = changed {
                        rules_open = false;
                        continue;
                    }
                    let listed: Vec<OwnedRoomId> = rooms.iter().map(|r| r.room_id().to_owned()).collect();
                    levels = notify::levels(&self.notify_settings, &listed).await;
                    self.send_notify_defaults().await;
                    events.send(RoomEvent::ConversationsReset(conversations(&rooms, &invites, &peers, &levels, &unread, &previews, &tags, &presence)));
                }
                Some(updates) = identity_updates.next() => {
                    let mut listed = false;
                    for (user, identity) in updates.new.iter().chain(&updates.changed) {
                        if let Some(trust) = peers.get_mut(user) {
                            *trust = Some(convert::identity_trust(identity));
                            listed = true;
                        }
                    }
                    if listed {
                        events.send(RoomEvent::ConversationsReset(conversations(&rooms, &invites, &peers, &levels, &unread, &previews, &tags, &presence)));
                    }
                }
                state = loading.next(), if !loaded => {
                    match state {
                        Some(RoomListLoadingState::Loaded { .. }) => {
                            loaded = true;
                            self.fill_search_index();
                            if matches!(self.sync.state().get(), sync_service::State::Running) {
                                events.send(BackendEvent::Status(String::new()));
                            }
                        }
                        Some(RoomListLoadingState::NotLoaded) => {}
                        None => loaded = true,
                    }
                }
                state = sync_state.next() => {
                    match state {
                        Some(sync_service::State::Running) => {
                            events.send(BackendEvent::Status(String::new()));
                        }
                        Some(sync_service::State::Error(e)) => {
                            events.send(BackendEvent::Disconnected(e.to_string()));
                            caelum_core::rt::time::sleep(std::time::Duration::from_secs(5)).await;
                            self.sync.start().await;
                        }
                        Some(sync_service::State::Offline) => {
                            events.send(BackendEvent::Disconnected("Offline".into()));
                        }
                        Some(_) => {}
                        None => break,
                    }
                }
                change = session_changes.recv() => {
                    match change {
                        Ok(matrix_sdk::SessionChange::TokensRefreshed) => self.save_session(),
                        Ok(matrix_sdk::SessionChange::UnknownToken(_)) => {
                            events.send(BackendEvent::LoginFailed(
                                "The server ended this session. Sign in again.".into(),
                            ));
                            self.shutdown().await;
                            return Ok(());
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => self.save_session(),
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {}
                    }
                }
                Some(trust) = device_trust.next() => {
                    self.encryption.device = crypto::device_trust(trust);
                    events.send(EncryptionEvent::Encryption(self.encryption));
                }
                Some(state) = recovery_state.next() => {
                    self.encryption.recovery = crypto::recovery_status(state);
                    events.send(EncryptionEvent::Encryption(self.encryption));
                }
                Some(request) = self.incoming.recv() => self.follow(request).await,
                Ok(()) = self.calls.rooms.changed() => self.update_subscriptions().await,
                Some(room_id) = self.tags_changed.recv() => {
                    if let Some(room) = self.client.get_room(&room_id) {
                        tags.insert(room_id, convert::user_tags(&room).await);
                        events.send(RoomEvent::ConversationsReset(conversations(&rooms, &invites, &peers, &levels, &unread, &previews, &tags, &presence)));
                    }
                }
                Some(results) = self.presence_found.1.recv() => {
                    let mut changed = false;
                    for (user, found) in results {
                        changed |= match found {
                            Some(found) => presence.insert(user, found.clone()) != Some(found),
                            None => presence.remove(&user).is_some(),
                        };
                    }
                    if changed {
                        events.send(RoomEvent::ConversationsReset(conversations(&rooms, &invites, &peers, &levels, &unread, &previews, &tags, &presence)));
                    }
                }
                _ = presence_poll.tick() => {
                    if in_background {
                        presence_due = true;
                    } else {
                        self.poll_presence(&asked_presence);
                    }
                }
                Some(diffs) = filter_updates.next() => {
                    for diff in diffs {
                        diff.apply(&mut space_filters);
                    }
                    events.send(RoomEvent::Spaces(spaces::spaces(&self.client, space_filters.iter()).await));
                }
                command = self.ctx.commands.recv() => {
                    let Ok(command) = command else { break };
                    match command {
                        BackendCommand::Logout => {
                            self.logout().await;
                            return Ok(());
                        }
                        // A closed account can only be signed out of.
                        BackendCommand::Account(AccountCommand::DeleteAccount { password }) => {
                            if self.deactivate(&password).await {
                                self.logout().await;
                                return Ok(());
                            }
                        }
                        BackendCommand::Shutdown => break,
                        BackendCommand::SetInForeground(foreground) => {
                            in_background = !foreground;
                            if foreground && std::mem::take(&mut presence_due) {
                                self.poll_presence(&asked_presence);
                            }
                        }
                        other => {
                            if let Err(e) = self.handle(other).await {
                                events.error(format!("{e:#}"));
                            }
                        }
                    }
                }
            }
        }
        self.shutdown().await;
        Ok(())
    }

    /// Makes `request` the current verification, replacing any earlier one.
    async fn follow(&mut self, request: VerificationRequest) {
        // A room's events can sync again, such as when it is subscribed to.
        if self.verification.as_ref().is_some_and(|f| {
            f.request.flow_id() == request.flow_id()
                && f.request.other_user_id() == request.other_user_id()
        }) {
            return;
        }
        if let Some(old) = self.verification.take() {
            old.task.abort();
            if !old.request.is_done() && !old.request.is_cancelled() {
                let old = old.request;
                caelum_core::rt::spawn(async move {
                    let _ = old.cancel().await;
                });
            }
        }
        let peer = if request.is_self_verification() {
            VerificationPeer::OwnDevice
        } else {
            VerificationPeer::User(self.display_name(request.other_user_id()).await)
        };
        let other = match &peer {
            VerificationPeer::OwnDevice => "The other device".to_owned(),
            VerificationPeer::User(name) => name.clone(),
        };
        self.ctx
            .events
            .send(EncryptionEvent::VerificationWith(peer));
        let task = caelum_core::rt::spawn(crypto::drive(
            request.clone(),
            self.ctx.events.clone(),
            other,
            self.ctx
                .can_scan_qr
                .load(std::sync::atomic::Ordering::Relaxed),
        ));
        self.verification = Some(Flow { request, task });
        self.update_subscriptions().await;
    }

    /// Syncs every event of the open rooms and of those a verification or a
    /// call runs in. The room list alone syncs only each room's latest event,
    /// which would skip messages and verification steps that arrive together.
    async fn update_subscriptions(&self) {
        let mut rooms: Vec<OwnedRoomId> = self
            .timelines
            .keys()
            .filter_map(|id| OwnedRoomId::try_from(id.0.as_str()).ok())
            .collect();
        self.open_rooms
            .send_replace(rooms.iter().cloned().collect());
        if let Some(room) = self.verification.as_ref().and_then(|f| f.request.room_id()) {
            rooms.push(room.to_owned());
        }
        rooms.extend(self.calls.rooms.borrow().iter().cloned());
        let rooms: Vec<&RoomId> = rooms.iter().map(|r| r.as_ref()).collect();
        self.sync
            .room_list_service()
            .set_room_subscriptions(&rooms)
            .await;
    }

    /// A user's display name in the direct chat with them, or their ID.
    async fn display_name(&self, user: &UserId) -> String {
        if let Some(room) = self.client.get_dm_room(user)
            && let Ok(Some(member)) = room.get_member_no_sync(user).await
        {
            return member.name().to_owned();
        }
        user.to_string()
    }

    /// How far a direct chat peer is trusted, or `None` without an identity.
    async fn peer_trust(&self, user: &UserId) -> Option<IdentityTrust> {
        match self.client.encryption().get_user_identity(user).await {
            Ok(identity) => identity.as_ref().map(convert::identity_trust),
            Err(e) => {
                log::warn!("identity of {user}: {e}");
                None
            }
        }
    }

    /// Ends the verification in progress, telling the UI `reason`.
    async fn cancel_verification(&mut self, reason: &str) {
        let Some(flow) = self.verification.take() else {
            return;
        };
        flow.task.abort();
        let result = match flow.request.state() {
            VerificationRequestState::Transitioned { verification, .. } => {
                if let Some(sas) = verification.clone().sas() {
                    sas.cancel().await
                } else if let Some(qr) = verification.qr() {
                    qr.cancel().await
                } else {
                    flow.request.cancel().await
                }
            }
            VerificationRequestState::Done | VerificationRequestState::Cancelled(_) => Ok(()),
            _ => flow.request.cancel().await,
        };
        if let Err(e) = result {
            log::warn!("cancelling verification: {e}");
        }
        self.ctx
            .events
            .send(EncryptionEvent::Verification(VerificationStage::Cancelled(
                reason.into(),
            )));
    }

    /// Stores the current tokens so a restart can restore the session.
    fn save_session(&self) {
        let Some(session) = StoredSession::of(&self.client) else {
            return;
        };
        let saved = serde_json::to_string(&session)
            .map_err(anyhow::Error::from)
            .and_then(|json| {
                self.ctx
                    .storage
                    .set_secret(&self.ctx.account, secret_keys::MATRIX_SESSION, &json)
            });
        if let Err(e) = saved {
            log::error!("saving refreshed session: {e:#}");
        }
    }

    /// Whether the user has yet to get in: invited, or waiting for an
    /// answer to a request to join. Such a room has no timeline.
    fn is_invite(&self, id: &ConversationId) -> bool {
        self.room(id)
            .is_ok_and(|room| matches!(room.state(), RoomState::Invited | RoomState::Knocked))
    }

    /// Joins a room the user was invited to, or declines the invitation.
    async fn answer_invite(&mut self, id: ConversationId, accept: bool) -> Result<()> {
        let room = self.room(&id)?;
        if !accept {
            self.open_invites.remove(&id);
            room.leave()
                .await
                .into_anyhow()
                .context("declining the invitation")?;
            return Ok(());
        }
        room.join().await.into_anyhow().context("joining")?;
        if self.open_invites.remove(&id) {
            self.open(id.clone()).await?;
        }
        self.ctx.events.send(RoomEvent::ConversationReady(id));
        Ok(())
    }

    /// Opens the direct chat with a user, creating it (and inviting them)
    /// if there is none.
    async fn start_direct_chat(&mut self, address: &str) -> Result<()> {
        let user = <&UserId>::try_from(address.trim())
            .map_err(|_| anyhow!("enter a user ID like @friend:example.org"))?;
        if Some(user) == self.client.user_id() {
            anyhow::bail!("that is your own user ID");
        }
        let room = match self.client.get_dm_room(user) {
            Some(room) => room,
            None => self
                .client
                .create_dm(user)
                .await
                .into_anyhow()
                .with_context(|| format!("starting a chat with {user}"))?,
        };
        self.ctx
            .events
            .send(RoomEvent::ConversationReady(ConversationId(
                room.room_id().to_string(),
            )));
        Ok(())
    }

    /// Loads the picture `key` names, as `request` asks the server for it,
    /// and answers with `Avatar`.
    fn fetch_picture(&self, key: String, request: fn(&str) -> Option<MediaRequestParameters>) {
        let client = self.client.clone();
        let events = self.ctx.events.clone();
        let fetches = self.avatar_fetches.clone();
        caelum_core::rt::spawn(async move {
            let _permit = fetches.acquire().await;
            let result = match request(&key) {
                Some(request) => media::content(&client, &request, None)
                    .await
                    .map(Arc::new)
                    .map_err(|e| e.to_string()),
                None => Err("not a Matrix media address".into()),
            };
            events.send(MediaEvent::Avatar { key, result });
        });
    }

    fn room(&self, id: &ConversationId) -> Result<Room> {
        let room_id = OwnedRoomId::try_from(id.0.as_str())?;
        self.client
            .get_room(&room_id)
            .ok_or_else(|| anyhow!("unknown room {room_id}"))
    }

    async fn timeline(&mut self, id: &ConversationId) -> Result<Arc<Timeline>> {
        if !self.timelines.contains_key(id) {
            self.open(id.clone()).await?;
        }
        Ok(self.timelines[id].timeline.clone())
    }

    /// Builds the room's timeline and streams it to the UI. Each batch of
    /// diffs is applied to a local mirror and sent as a full reset: simple,
    /// and cheap at the sizes a chat view holds, as only the items that
    /// changed are converted.
    async fn open(&mut self, id: ConversationId) -> Result<()> {
        if self.timelines.contains_key(&id) {
            return Ok(());
        }
        let room = self.room(&id)?;
        let own = self
            .client
            .user_id()
            .ok_or_else(|| anyhow!("not signed in"))?
            .to_owned();
        // SDK item numbers restart on each open. Give each timeline its own
        // namespace so late media results cannot match a different item.
        let timeline = Arc::new(
            room.timeline_builder()
                .with_focus(TimelineFocus::Live {
                    hide_threaded_events: true,
                })
                .with_internal_id_prefix(format!(
                    "room-{}:",
                    matrix_sdk::ruma::TransactionId::new()
                ))
                .build()
                .await
                .into_anyhow()?,
        );
        let (items, mut stream) = timeline.subscribe().await;
        let (_typing_guard, mut typing) = room.subscribe_to_typing_notifications();
        // Members whose identity changed, for a warning in the chat.
        let mut identities = match room.subscribe_to_identity_status_changes().await {
            Ok(stream) => box_stream(stream),
            Err(e) => {
                log::warn!("watching identities in {id}: {e}");
                box_stream(futures_util::stream::pending())
            }
        };
        let events = self.ctx.events.clone();
        let conversation = id.clone();
        let fetcher = timeline.clone();
        let mut retention = self.retention.clone();
        let mut waiting = self.uploads.waiting();
        let task = caelum_core::rt::spawn(async move {
            // Dropping the guard (when the task ends) stops typing updates.
            let _typing_guard = _typing_guard;
            let mut items: Vector<Arc<TimelineItem>> = items;
            let mut fetched = HashSet::new();
            let mut changed = identity::Changed::default();
            events.send(TimelineEvent::Typing {
                conversation: conversation.clone(),
                users: Vec::new(),
            });
            let mut shown = Shown {
                conversation: conversation.clone(),
                own,
                readers: HashMap::new(),
                converted: convert::Converted::default(),
                calls: calls::Records::new(calls::between_two(&room).await),
            };
            let mut about_calls = box_stream(calls::events(&room).await);
            name_readers(&room, &items, &shown.own, &mut shown.readers).await;
            events.send(shown.reset(&items, &retention.borrow(), &waiting.borrow()));
            fetch_replies(&fetcher, &items, &mut fetched);
            loop {
                tokio::select! {
                    diffs = stream.next() => {
                        let Some(diffs) = diffs else { break };
                        for diff in diffs {
                            diff.apply(&mut items);
                        }
                        name_readers(&room, &items, &shown.own, &mut shown.readers).await;
                        if !events.send(shown.reset(&items, &retention.borrow(), &waiting.borrow())) {
                            break;
                        }
                        fetch_replies(&fetcher, &items, &mut fetched);
                    }
                    // Messages expired.
                    Ok(()) = retention.changed() => {
                        let current = retention.borrow_and_update().clone();
                        if !events.send(shown.reset(&items, &current, &waiting.borrow())) {
                            break;
                        }
                    }
                    // A file is uploaded, or about to be.
                    Ok(()) = waiting.changed() => {
                        let current = waiting.borrow_and_update().clone();
                        if !events.send(shown.reset(&items, &retention.borrow(), &current)) {
                            break;
                        }
                    }
                    // Something may have become of a call.
                    Some(came) = about_calls.next() => {
                        let mut news = false;
                        for event in &came {
                            news |= shown.calls.learn(event);
                        }
                        if news && !events.send(shown.reset(&items, &retention.borrow(), &waiting.borrow())) {
                            break;
                        }
                    }
                    users = typing.recv() => {
                        let users = match users {
                            Ok(users) => users,
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        };
                        let users = display_names(&room, users).await;
                        events.send(TimelineEvent::Typing {
                            conversation: conversation.clone(),
                            users,
                        });
                    }
                    Some(batch) = identities.next() => {
                        changed.apply(batch);
                        let changes = changed.list(&room).await;
                        events.send(EncryptionEvent::IdentityChanges {
                            conversation: conversation.clone(),
                            changes,
                        });
                    }
                }
            }
        });
        let pinned = self.follow_pinned(&id).await;
        // Its stored messages may have expired since they were last
        // looked at.
        self.retention_check.notify_one();
        let members_listed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let members = mention::follow_members(
            self.room(&id)?,
            id.clone(),
            self.ctx.events.clone(),
            members_listed.clone(),
        );
        self.timelines.insert(
            id.clone(),
            OpenTimeline {
                timeline,
                task,
                pinned,
                members,
                members_listed,
                history: Default::default(),
            },
        );
        self.update_subscriptions().await;
        let room = self.room(&id)?;
        self.learn_published(&room).await;
        self.send_details(&room).await;
        // A direct chat shows how available the other person is now.
        if let Some(user) = room
            .direct_targets()
            .into_iter()
            .find_map(|target| target.into_user_id())
            .filter(|_| room.direct_targets_length() == 1)
        {
            account::poll_presence(
                self.client.clone(),
                vec![user],
                self.presence_found.0.clone(),
            );
        }
        Ok(())
    }

    /// Streams a room's pinned messages to the UI while it is open.
    async fn follow_pinned(&self, id: &ConversationId) -> JoinHandle<()> {
        let events = self.ctx.events.clone();
        let conversation = id.clone();
        let own = self.client.user_id().map(ToOwned::to_owned);
        let room = self.room(id).ok();
        caelum_core::rt::spawn(async move {
            let (Some(room), Some(own)) = (room, own) else {
                return;
            };
            let timeline = match room
                .timeline_builder()
                .with_focus(TimelineFocus::PinnedEvents)
                .with_internal_id_prefix(format!(
                    "{PINNED_IDS}{}:",
                    matrix_sdk::ruma::TransactionId::new()
                ))
                .build()
                .await
            {
                Ok(timeline) => timeline,
                Err(e) => {
                    log::debug!("pinned messages of {conversation}: {e}");
                    return;
                }
            };
            let (items, mut stream) = timeline.subscribe().await;
            let mut items: Vector<Arc<TimelineItem>> = items;
            let mut converted = convert::Converted::default();
            let mut send = |items: &Vector<Arc<TimelineItem>>| {
                let items: Vec<Arc<TimelineItem>> = items.iter().cloned().collect();
                events.send(RoomEvent::Pinned {
                    conversation: conversation.clone(),
                    messages: convert::messages(&items, &own, &HashMap::new(), &mut converted),
                })
            };
            send(&items);
            while let Some(diffs) = stream.next().await {
                for diff in diffs {
                    diff.apply(&mut items);
                }
                if !send(&items) {
                    break;
                }
            }
        })
    }

    async fn logout(mut self) {
        self.live_locations.finish().await;
        self.calls.finish().await;
        self.uploads.stop();
        self.grant = None;
        self.cancel_verification("Verification cancelled.").await;
        for handler in &self.incoming_handlers {
            self.client.remove_event_handler(handler.clone());
        }
        self.client.remove_event_handler(self.tags_handler.clone());
        self.close_timelines();
        self.stop_sync().await;
        if let Err(e) = self.client.logout().await {
            log::warn!("server logout failed, removing local data anyway: {e}");
        }
        #[cfg(target_family = "wasm")]
        let stores = self.ctx.storage.account_dir(&self.ctx.account);
        if let Err(e) = self.ctx.storage.remove_account(&self.ctx.account) {
            log::error!("removing account data: {e:#}");
        }
        // The browser deletes the databases once the client lets go of them.
        #[cfg(target_family = "wasm")]
        if let Err(e) = match stores {
            Ok(dir) => web::delete_stores(&dir.join("matrix").to_string_lossy()).await,
            Err(e) => Err(e),
        } {
            log::error!("removing the account's stores: {e:#}");
        }
        self.ctx.events.send(BackendEvent::LoggedOut);
    }

    async fn shutdown(mut self) {
        self.missed.save(true);
        self.live_locations.pause();
        self.calls.finish().await;
        self.uploads.stop();
        self.grant = None;
        self.stop_searching();
        if let Some(filling) = self.index_filling.take() {
            filling.abort();
        }
        if let Some(loading) = self.history_loading.take() {
            loading.abort();
        }
        if let Some(flow) = self.verification.take() {
            flow.task.abort();
        }
        for handler in &self.incoming_handlers {
            self.client.remove_event_handler(handler.clone());
        }
        self.client.remove_event_handler(self.tags_handler.clone());
        self.close_timelines();
        self.stop_sync().await;
    }

    /// Stops syncing. The SDK tells its room list only once, which is lost
    /// on one that has yet to start, and then waits for it for good: this
    /// tells it again.
    async fn stop_sync(&self) {
        const AGAIN: Duration = Duration::from_millis(500);
        const ATTEMPTS: u32 = 20;
        let mut stopping = pin!(self.sync.stop());
        for _ in 0..ATTEMPTS {
            if caelum_core::rt::time::timeout(AGAIN, &mut stopping)
                .await
                .is_ok()
            {
                return;
            }
            // Fails where it has stopped by now.
            let _ = self.sync.room_list_service().stop_sync();
        }
        log::warn!("the sync did not stop in time");
    }

    fn close_timelines(&mut self) {
        for (_, open) in self.timelines.drain() {
            open.abort();
        }
        for (_, thread) in self.threads.drain() {
            thread.task.abort();
            thread.follow.abort();
        }
    }

    /// The timeline a message goes to: the room's, or its open thread's.
    async fn send_timeline(
        &mut self,
        conversation: &ConversationId,
        thread: Option<String>,
    ) -> Result<Arc<Timeline>> {
        let timeline = match thread {
            None => self.timeline(conversation).await?,
            Some(root) => match self.threads.get(conversation) {
                Some(open) if open.root == root => open.timeline.clone(),
                _ => bail!("that thread is no longer open"),
            },
        };
        until_joined(timeline.room()).await;
        Ok(timeline)
    }

    /// The timeline a notification's action works on: the conversation's,
    /// or that of the thread `thread` starts. It is the open one if there is
    /// one; otherwise one built for the moment, which neither opens the
    /// conversation nor sends the UI anything, and is gone once dropped.
    async fn notified_timeline(
        &mut self,
        conversation: &ConversationId,
        thread: Option<&str>,
    ) -> Result<Arc<Timeline>> {
        let open = match thread {
            None => self.timelines.get(conversation).map(|t| t.timeline.clone()),
            Some(root) => self
                .threads
                .get(conversation)
                .filter(|t| t.root == root)
                .map(|t| t.timeline.clone()),
        };
        if let Some(open) = open {
            return Ok(open);
        }
        let focus = match thread {
            None => TimelineFocus::Live {
                hide_threaded_events: true,
            },
            Some(root) => TimelineFocus::Thread {
                thread_id: OwnedEventId::try_from(root)?,
            },
        };
        let room = self.room(conversation)?;
        Ok(Arc::new(
            room.timeline_builder()
                .with_focus(focus)
                .build()
                .await
                .into_anyhow()?,
        ))
    }

    /// Sends a copy of a message to another room: its latest text, or its
    /// file, as a new message of the user's.
    async fn forward(
        &mut self,
        conversation: ConversationId,
        message_id: String,
        to: ConversationId,
    ) -> Result<()> {
        let (_, event) = self.find_message(&conversation, &message_id).await?;
        let message = convert::forwardable(event.content())
            .ok_or_else(|| anyhow!("that message cannot be forwarded"))?;
        // A copy mentions nobody: the people it named were in the
        // original's conversation.
        let content = RoomMessageEventContentWithoutRelation::new(message)
            .add_mentions(matrix_sdk::ruma::events::Mentions::new())
            .with_relation(None);
        let timeline = self.notified_timeline(&to, None).await?;
        until_joined(timeline.room()).await;
        timeline
            .send(content.into())
            .await
            .into_anyhow()
            .context("forwarding the message")?;
        Ok(())
    }

    /// A message of the room's timeline or of its open thread, with the
    /// timeline that holds it.
    async fn find_message(
        &mut self,
        conversation: &ConversationId,
        message_id: &str,
    ) -> Result<(Arc<Timeline>, EventTimelineItem)> {
        let timeline = if message_id.starts_with(THREAD_IDS) {
            self.threads
                .get(conversation)
                .map(|t| t.timeline.clone())
                .ok_or_else(|| anyhow!("that thread is no longer open"))?
        } else {
            self.timeline(conversation).await?
        };
        let event = find_event(&timeline, message_id).await?;
        Ok((timeline, event))
    }

    /// Builds the timeline of the thread `root` starts and streams it to
    /// the UI, in place of the thread open before.
    async fn open_thread(&mut self, conversation: ConversationId, root: String) -> Result<()> {
        if self
            .threads
            .get(&conversation)
            .is_some_and(|t| t.root == root)
        {
            return Ok(());
        }
        self.close_thread(&conversation);
        let thread_id = OwnedEventId::try_from(root.as_str())?;
        let room = self.room(&conversation)?;
        let own = self
            .client
            .user_id()
            .ok_or_else(|| anyhow!("not signed in"))?
            .to_owned();
        let timeline = Arc::new(
            room.timeline_builder()
                .with_focus(TimelineFocus::Thread {
                    thread_id: thread_id.clone(),
                })
                .with_internal_id_prefix(format!(
                    "{THREAD_IDS}{}:",
                    matrix_sdk::ruma::TransactionId::new()
                ))
                .build()
                .await
                .into_anyhow()?,
        );
        let (items, mut stream) = timeline.subscribe().await;
        let events = self.ctx.events.clone();
        let fetcher = timeline.clone();
        let (id, first) = (conversation.clone(), root.clone());
        let mut retention = self.retention.clone();
        let mut waiting = self.uploads.waiting();
        let task = caelum_core::rt::spawn(async move {
            let mut items: Vector<Arc<TimelineItem>> = items;
            let mut fetched = HashSet::new();
            let mut converted = convert::Converted::default();
            let mut send = |items: &Vector<Arc<TimelineItem>>,
                            retention: &retention::Retention,
                            waiting: &uploads::Waiting| {
                let items: Vec<Arc<TimelineItem>> = items.iter().cloned().collect();
                let mut messages = convert::messages(&items, &own, &HashMap::new(), &mut converted);
                waiting.mark(&items, &mut messages);
                retention.keep_current(&mut messages);
                events.send(TimelineEvent::ThreadReset {
                    conversation: id.clone(),
                    root: first.clone(),
                    messages,
                })
            };
            send(&items, &retention.borrow(), &waiting.borrow());
            fetch_replies(&fetcher, &items, &mut fetched);
            loop {
                tokio::select! {
                    diffs = stream.next() => {
                        let Some(diffs) = diffs else { break };
                        for diff in diffs {
                            diff.apply(&mut items);
                        }
                        if !send(&items, &retention.borrow(), &waiting.borrow()) {
                            break;
                        }
                        fetch_replies(&fetcher, &items, &mut fetched);
                    }
                    // Messages expired.
                    Ok(()) = retention.changed() => {
                        let current = retention.borrow_and_update().clone();
                        if !send(&items, &current, &waiting.borrow()) {
                            break;
                        }
                    }
                    // A file is uploaded, or about to be.
                    Ok(()) = waiting.changed() => {
                        let current = waiting.borrow_and_update().clone();
                        if !send(&items, &retention.borrow(), &current) {
                            break;
                        }
                    }
                }
            }
        });
        let follow =
            threads::watch_followed(room, timeline.clone(), thread_id, self.ctx.events.clone());
        self.threads.insert(
            conversation,
            OpenThread {
                root,
                follow,
                timeline,
                history: Default::default(),
                task,
            },
        );
        Ok(())
    }

    fn close_thread(&mut self, conversation: &ConversationId) {
        if let Some(thread) = self.threads.remove(conversation) {
            thread.task.abort();
            thread.follow.abort();
        }
    }

    /// Notifies the user of new replies in the threads of a room, where the
    /// server knows which they follow.
    fn notify_thread_replies(&self, room: &RoomId, replies: Vec<Raw<AnySyncTimelineEvent>>) {
        let Some(room) = self.client.get_room(room) else {
            return;
        };
        let (notifier, notified) = (self.notifier.clone(), self.notified.clone());
        let started_ms = self.started_ms;
        caelum_core::rt::spawn(async move {
            if !notify::follows_threads(&room.client()).await {
                return;
            }
            let own = room.own_user_id();
            for (id, reply) in notify::thread_replies(&room, &replies, own, started_ms).await {
                if notified.first_time(&id) {
                    notifier.send(&room.client(), reply);
                }
            }
        });
    }

    /// Notifies what came to a room since `since_ms`, before this session.
    fn notify_missed(&self, room: &RoomId, since_ms: i64) {
        if let Some(room) = self.client.get_room(room) {
            caelum_core::rt::spawn(missed::notify_missed(
                room,
                since_ms,
                self.notified.clone(),
                self.notifier.clone(),
            ));
        }
    }

    /// Tells the UI what notifies the user where a room does not say.
    async fn send_notify_defaults(&self) {
        let defaults = notify::defaults(&self.notify_settings).await;
        self.ctx.events.send(AccountEvent::NotifyDefaults(defaults));
    }

    /// Tells the UI the account's own picture.
    fn send_own_avatar(&self) {
        let client = self.client.clone();
        let events = self.ctx.events.clone();
        caelum_core::rt::spawn(async move {
            match client.account().get_avatar_url().await {
                Ok(url) => {
                    events.send(AccountEvent::OwnAvatar(url.map(|u| u.to_string())));
                }
                Err(e) => log::debug!("own avatar: {e}"),
            }
            match client.account().get_display_name().await {
                Ok(name) => {
                    events.send(AccountEvent::OwnName(name));
                }
                Err(e) => log::debug!("own name: {e}"),
            }
        });
    }
}

/// Ends the encryption sync's long poll by sending this device an empty
/// message, so the SDK sends what it queued.
async fn wake_encryption_sync(client: &Client) {
    use matrix_sdk::ruma::api::client::to_device::send_event_to_device::v3::Request;
    use matrix_sdk::ruma::{TransactionId, serde::Raw, to_device::DeviceIdOrAllDevices};
    let (Some(user), Some(device)) = (client.user_id(), client.device_id()) else {
        return;
    };
    let Ok(content) = Raw::new(&serde_json::json!({})) else {
        return;
    };
    let mut messages = std::collections::BTreeMap::new();
    messages.insert(
        user.to_owned(),
        [(
            DeviceIdOrAllDevices::DeviceId(device.to_owned()),
            content.cast_unchecked(),
        )]
        .into(),
    );
    let request = Request::new_raw("im.caelum.wake".into(), TransactionId::new(), messages);
    if let Err(e) = client.send(request).await {
        log::warn!("waking the encryption sync: {e}");
    }
}

/// The room list as conversations.
#[allow(clippy::too_many_arguments)]
fn conversations(
    rooms: &Vector<matrix_sdk_ui::room_list_service::RoomListItem>,
    invites: &HashMap<OwnedRoomId, convert::InviteInfo>,
    peers: &HashMap<OwnedUserId, Option<IdentityTrust>>,
    levels: &HashMap<OwnedRoomId, NotifyLevel>,
    unread: &threads::Unread,
    previews: &convert::Previews,
    tags: &HashMap<OwnedRoomId, Vec<String>>,
    presence: &HashMap<OwnedUserId, (caelum_core::Presence, Option<String>)>,
) -> Vec<Conversation> {
    rooms
        .iter()
        .map(|room| {
            let direct = convert::direct_peer(room);
            let peer = direct
                .as_ref()
                .and_then(|user| Some((user.clone(), (*peers.get(user)?)?)));
            let mut conversation = convert::conversation(
                room,
                invites.get(room.room_id()),
                peer.as_ref().map(|(user, trust)| (user.as_ref(), *trust)),
                previews.get(room.room_id()),
            );
            unread.include(room.room_id(), &mut conversation);
            conversation.notify = levels.get(room.room_id()).copied().unwrap_or_default();
            conversation.tags = tags.get(room.room_id()).cloned().unwrap_or_default();
            if let Some((available, status)) = direct.and_then(|user| presence.get(&user)) {
                conversation.presence = Some(*available);
                conversation.status = status.clone();
            }
            conversation
        })
        .collect()
}

/// A user-facing explanation of a failed recovery step.
fn recovery_error(error: &RecoveryError) -> String {
    match error {
        RecoveryError::SecretStorage(SecretStorageError::SecretStorageKey(_)) => {
            "That recovery key or passphrase is not correct.".into()
        }
        RecoveryError::BackupExistsOnServer => "This account already has a key backup that \
            this device cannot open. Enter its recovery key instead, or reset your encryption \
            if you lost it."
            .into(),
        other => other.to_string(),
    }
}

/// Only one history request may run for a timeline at a time.
fn request_history(
    jobs: &mut caelum_core::rt::JoinSet<()>,
    timeline: Arc<Timeline>,
    events: EventSink,
    conversation: ConversationId,
    thread: Option<String>,
) {
    while jobs.try_join_next().is_some() {}
    // The UI can request another page as soon as it receives the event,
    // even before the task that sent it has returned.
    jobs.abort_all();
    jobs.spawn(async move {
        let result = load_older(&timeline).await;
        let event = match result {
            Ok(true) => match thread {
                Some(root) => {
                    BackendEvent::Timeline(TimelineEvent::ThreadExhausted { conversation, root })
                }
                None => BackendEvent::Timeline(TimelineEvent::HistoryExhausted(conversation)),
            },
            result => BackendEvent::Timeline(TimelineEvent::HistoryPageFinished {
                conversation,
                thread,
                error: result.err().map(|e| format!("Loading history failed: {e}")),
            }),
        };
        events.send(event);
    });
}

/// Skip pages containing only hidden state events.
async fn load_older(timeline: &Timeline) -> Result<bool> {
    let before = message_count(timeline).await;
    for _ in 0..MAX_EMPTY_PAGES {
        if timeline
            .paginate_backwards(BACK_PAGINATION)
            .await
            .into_anyhow()?
        {
            return Ok(true);
        }
        if message_count(timeline).await > before {
            break;
        }
    }
    Ok(false)
}

async fn message_count(timeline: &Timeline) -> usize {
    let own = timeline.room().own_user_id().to_owned();
    timeline
        .items()
        .await
        .iter()
        .filter(|item| convert::message(item, &own).is_some())
        .count()
}

impl Session {
    /// How to download a message's attachment, or a thumbnail of it, and
    /// whether that is the whole file.
    async fn media_request(
        &mut self,
        conversation: &ConversationId,
        message_id: &str,
        thumbnail: bool,
    ) -> Result<(MediaRequestParameters, bool)> {
        let (_, event) = self.find_message(conversation, message_id).await?;
        let msg_like = event
            .content()
            .as_msglike()
            .ok_or_else(|| anyhow!("that message has no attachment"))?;
        match &msg_like.kind {
            matrix_sdk_ui::timeline::MsgLikeKind::Sticker(sticker) => {
                Ok(convert::sticker_request(sticker, thumbnail))
            }
            matrix_sdk_ui::timeline::MsgLikeKind::Message(message) => {
                convert::media_request(message.msgtype(), thumbnail)
                    .ok_or_else(|| anyhow!("that message has no attachment"))
            }
            _ => Err(anyhow!("that message has no attachment")),
        }
    }
}

/// How long a message waits for its room to be joined again.
const JOINED_AGAIN: Duration = Duration::from_secs(5);

/// Waits a little while a room the user writes in counts as one they are
/// invited to. A sync answered before they accepted the invitation may arrive
/// after, and the SDK takes its word until the next one. Until then it sends
/// nothing there.
async fn until_joined(room: &Room) {
    let mut info = room.subscribe_info();
    let joined =
        async { while room.state() == RoomState::Invited && info.next().await.is_some() {} };
    if caelum_core::rt::time::timeout(JOINED_AGAIN, joined)
        .await
        .is_err()
    {
        log::warn!("writing in a room that the user is still invited to");
    }
}

/// The largest thumbnail sent with a picture, in pixels each way.
const THUMBNAIL_SIZE: u32 = 800;

/// Uploads the file at `path` and sends it through the send queue, whose
/// local echo shows meanwhile. A large one follows its message where the
/// server allows that (see [`uploads`]). A large picture goes with a thumbnail, which
/// clients show in the timeline instead of downloading the whole.
fn send_attachment(
    timeline: Arc<Timeline>,
    uploads: uploads::Uploads,
    path: PathBuf,
    mime: mime::Mime,
    mut config: AttachmentConfig,
    name: String,
    events: &EventSink,
) {
    let events = events.clone();
    // Uploading can take a while.
    caelum_core::rt::spawn(async move {
        // Read here rather than by the SDK, which knows only `std::fs`: in
        // the browser the file is in Anemo's own store.
        let read = path.clone();
        let bytes = match caelum_core::rt::spawn_blocking(move || caelum_core::fs::read(read)).await
        {
            Ok(bytes) => bytes,
            Err(e) => {
                events.error(format!("Could not send {name}: {e}"));
                return;
            }
        };
        if matches!(
            config.info,
            Some(matrix_sdk::attachment::AttachmentInfo::Image(_))
        ) {
            config.thumbnail = thumbnail(&bytes).await;
        }
        let filename = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| name.clone());
        // Again, as reading the file took a while.
        until_joined(timeline.room()).await;
        let place = uploads
            .place(timeline.room(), bytes.len(), &mime, &config)
            .await;
        if let Some(place) = place {
            let send = uploads.send(&timeline, place, bytes, filename, &mime, config);
            if let Err(e) = send.await {
                events.error(format!("Could not send {name}: {e:#}"));
            }
            return;
        }
        let send = timeline
            .send_attachment(AttachmentSource::Data { bytes, filename }, mime, config)
            .use_send_queue();
        if let Err(e) = send.await {
            events.error(format!("Could not send {name}: {e}"));
        }
    });
}

/// A thumbnail of a picture larger than [`THUMBNAIL_SIZE`], or none: for
/// a small one, or one that cannot be read, which is sent without.
async fn thumbnail(bytes: &[u8]) -> Option<matrix_sdk::attachment::Thumbnail> {
    #[cfg(not(target_family = "wasm"))]
    let made = {
        let bytes = bytes.to_vec();
        caelum_core::rt::spawn_blocking(move || caelum_image::thumbnail(&bytes, THUMBNAIL_SIZE))
            .await
    };
    #[cfg(target_family = "wasm")]
    let made = caelum_image::thumbnail(bytes, THUMBNAIL_SIZE);
    let thumbnail = match made {
        Ok(thumbnail) => thumbnail?,
        Err(e) => {
            log::warn!("no thumbnail: {e:#}");
            return None;
        }
    };
    Some(matrix_sdk::attachment::Thumbnail {
        size: UInt::try_from(thumbnail.data.len()).ok()?,
        data: thumbnail.data,
        content_type: thumbnail.mime.parse().ok()?,
        width: thumbnail.width.into(),
        height: thumbnail.height.into(),
    })
}

/// Marks a timeline from [`Session::notified_timeline`] read. One
/// built for the moment starts with what the event cache holds, which may be
/// nothing yet: then it fetches the latest messages first, as a receipt
/// needs one to go on, and a reply in a thread one to answer.
async fn mark_notified_read(timeline: &Timeline, receipt: ReceiptType) -> Result<()> {
    if timeline.latest_event_id().await.is_none() {
        timeline
            .paginate_backwards(NOTIFIED_PAGE)
            .await
            .into_anyhow()?;
    }
    timeline.mark_as_read(receipt).await.into_anyhow()?;
    Ok(())
}

/// The event behind a message id the UI holds.
async fn find_event(timeline: &Timeline, message_id: &str) -> Result<EventTimelineItem> {
    timeline
        .items()
        .await
        .iter()
        .find(|item| item.unique_id().0 == message_id)
        .and_then(|item| item.as_event().cloned())
        .ok_or_else(|| anyhow!("that message is no longer in the timeline"))
}

/// Loads the originals of replies whose original is not in the timeline,
/// once per reply. The timeline updates when one arrives.
fn fetch_replies(
    timeline: &Arc<Timeline>,
    items: &Vector<Arc<TimelineItem>>,
    fetched: &mut HashSet<matrix_sdk::ruma::OwnedEventId>,
) {
    let items: Vec<Arc<TimelineItem>> = items.iter().cloned().collect();
    for event_id in convert::missing_replies(&items) {
        if fetched.insert(event_id.clone()) {
            let timeline = timeline.clone();
            caelum_core::rt::spawn(async move {
                if let Err(e) = timeline.fetch_details_for_event(&event_id).await {
                    log::debug!("loading the original of reply {event_id}: {e}");
                }
            });
        }
    }
}

async fn display_names(room: &Room, users: Vec<OwnedUserId>) -> Vec<String> {
    let mut names = Vec::with_capacity(users.len());
    for user in users {
        let name = match room.get_member_no_sync(&user).await {
            Ok(Some(member)) => member.name().to_owned(),
            _ => user.to_string(),
        };
        names.push(name);
    }
    names
}

/// Looks up the room members with a read receipt in `items` that
/// `readers` does not name yet. Someone the store does not know is kept by
/// their address, so they are not looked up again with each update.
async fn name_readers(
    room: &matrix_sdk::Room,
    items: &Vector<Arc<TimelineItem>>,
    own: &UserId,
    readers: &mut HashMap<OwnedUserId, Reader>,
) {
    let items: Vec<Arc<TimelineItem>> = items.iter().cloned().collect();
    for user in convert::unnamed_readers(&items, own, readers) {
        let member = room.get_member_no_sync(&user).await.ok().flatten();
        let reader = match member {
            Some(member) => Reader {
                id: user.to_string(),
                name: member.name().to_owned(),
                avatar: member.avatar_url().map(ToString::to_string),
            },
            None => Reader {
                id: user.to_string(),
                name: user.to_string(),
                avatar: None,
            },
        };
        readers.insert(user, reader);
    }
}

/// What an open timeline is shown with.
struct Shown {
    conversation: ConversationId,
    own: OwnedUserId,
    /// Who read up to where, by their names in the room.
    readers: HashMap<OwnedUserId, Reader>,
    converted: convert::Converted,
    /// What became of calls does not show by itself, so the timeline does
    /// not have it.
    calls: calls::Records,
}

impl Shown {
    fn reset(
        &mut self,
        items: &Vector<Arc<TimelineItem>>,
        retention: &retention::Retention,
        waiting: &uploads::Waiting,
    ) -> TimelineEvent {
        let items: Vec<Arc<TimelineItem>> = items.iter().cloned().collect();
        let mut messages = convert::messages(&items, &self.own, &self.readers, &mut self.converted);
        self.calls.tell(&mut messages, caelum_core::now_ms());
        waiting.mark(&items, &mut messages);
        retention.keep_current(&mut messages);
        TimelineEvent::TimelineReset {
            conversation: self.conversation.clone(),
            messages,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_sessions_of_both_kinds_load() {
        // As saved before browser sign-in existed.
        let password = r#"{"user_id":"@a:example.org","device_id":"DEV","access_token":"at","refresh_token":"rt"}"#;
        let StoredSession::Matrix(session) = serde_json::from_str(password).unwrap() else {
            panic!("a password session loads as one");
        };
        assert_eq!(session.meta.device_id.as_str(), "DEV");

        let oauth = r#"{"client_id":"01CLIENT","user_id":"@a:example.org","device_id":"DEV","access_token":"at","refresh_token":"rt"}"#;
        let loaded: StoredSession = serde_json::from_str(oauth).unwrap();
        assert_eq!(loaded.user_id().as_str(), "@a:example.org");
        let StoredSession::OAuth(session) = loaded else {
            panic!("an OAuth session loads as one");
        };
        assert_eq!(session.client_id.as_str(), "01CLIENT");
        assert_eq!(session.user.tokens.refresh_token.as_deref(), Some("rt"));
        // And saves the same way.
        let saved = serde_json::to_value(StoredSession::OAuth(session)).unwrap();
        assert_eq!(
            saved,
            serde_json::from_str::<serde_json::Value>(oauth).unwrap()
        );
    }

    fn request(user: &str, server: &str) -> LoginRequest {
        LoginRequest {
            protocol: Protocol::Matrix,
            user: user.into(),
            server: server.into(),
            password: String::new(),
            browser: false,
            code: false,
            qr: false,
            register: false,
            token: None,
        }
    }

    #[test]
    fn server_comes_from_field_or_mxid() {
        assert_eq!(
            request_server(&request("alice", "example.org")).unwrap(),
            "example.org"
        );
        assert_eq!(
            request_server(&request("@bob:matrix.org", "")).unwrap(),
            "matrix.org"
        );
        assert!(request_server(&request("carol", "")).is_err());
    }
}
