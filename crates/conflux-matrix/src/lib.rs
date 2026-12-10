//! Matrix backend for Conflux, built on matrix-sdk and matrix-sdk-ui.
//!
//! One account is one [`run`] task. It logs in or restores a session, starts
//! the [`SyncService`] (Simplified Sliding Sync, MSC4186), streams the room
//! list, and keeps one [`Timeline`] per open conversation.

mod convert;

use std::collections::HashMap;
use std::path::Path;
use std::pin::pin;
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use conflux_core::{
    BackendCommand, BackendContext, BackendEvent, ConversationId, EventSink, LoginRequest,
    Protocol, StartMode, Storage, StoredAccount, secret_keys,
};
use eyeball_im::Vector;
use futures_util::StreamExt as _;
use matrix_sdk::authentication::matrix::MatrixSession;
use matrix_sdk::ruma::api::client::receipt::create_receipt::v3::ReceiptType;
use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
use matrix_sdk::ruma::{OwnedRoomId, RoomOrAliasId, UserId};
use matrix_sdk::{Client, Room};
use matrix_sdk_ui::room_list_service::filters::new_filter_non_left;
use matrix_sdk_ui::sync_service::{self, SyncService};
use matrix_sdk_ui::timeline::{RoomExt as _, Timeline, TimelineItem};
use tokio::task::JoinHandle;

/// Rooms loaded per page of the room list.
const ROOM_PAGE_SIZE: usize = 200;
/// Events requested per "load older" step.
const BACK_PAGINATION: u16 = 30;

/// Runs one Matrix account until it logs out, shuts down or the UI goes away.
pub async fn run(ctx: BackendContext) {
    let events = ctx.events.clone();
    let client = match connect(&ctx).await {
        Ok(client) => client,
        Err(e) => {
            log::error!("matrix login failed: {e:#}");
            events.send(BackendEvent::LoginFailed(format!("{e:#}")));
            return;
        }
    };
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

    match &ctx.mode {
        StartMode::Login(request) => {
            ctx.events.send(BackendEvent::Status("Signing in…".into()));
            // A failed earlier attempt may have left a store without a session.
            if store_dir.exists() {
                std::fs::remove_dir_all(&store_dir)?;
            }
            let client = build_client(&request_server(request)?, &store_dir, &passphrase).await?;
            client
                .matrix_auth()
                .login_username(&request.user, &request.password)
                .initial_device_display_name("Conflux")
                .await
                .context("login rejected")?;
            let session = client
                .matrix_auth()
                .session()
                .ok_or_else(|| anyhow!("no session after login"))?;
            storage.set_secret(
                &ctx.account,
                secret_keys::MATRIX_SESSION,
                &serde_json::to_string(&session)?,
            )?;
            storage.save_account(StoredAccount {
                id: ctx.account.clone(),
                protocol: Protocol::Matrix,
                user_id: session.meta.user_id.to_string(),
                server: client.homeserver().to_string(),
            })?;
            Ok(client)
        }
        StartMode::Restore => {
            ctx.events
                .send(BackendEvent::Status("Restoring session…".into()));
            let account = storage
                .load_accounts()
                .into_iter()
                .find(|a| a.id == ctx.account)
                .ok_or_else(|| anyhow!("account not found"))?;
            let session: MatrixSession = serde_json::from_str(
                &storage
                    .secret(&ctx.account, secret_keys::MATRIX_SESSION)
                    .ok_or_else(|| anyhow!("no stored session; sign in again"))?,
            )?;
            let client = build_client(&account.server, &store_dir, &passphrase).await?;
            client.restore_session(session).await?;
            Ok(client)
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

async fn build_client(server: &str, store_dir: &Path, passphrase: &str) -> Result<Client> {
    let builder = Client::builder();
    #[cfg(target_os = "android")]
    let builder = builder
        .disable_built_in_root_certificates()
        .add_root_certificates(
            webpki_root_certs::TLS_SERVER_ROOT_CERTS
                .iter()
                .filter_map(|der| matrix_sdk::reqwest::Certificate::from_der(der.as_ref()).ok())
                .collect(),
        );
    builder
        .server_name_or_homeserver_url(server)
        .sqlite_store(store_dir, Some(passphrase))
        .handle_refresh_tokens()
        .build()
        .await
        .with_context(|| format!("cannot reach homeserver {server}"))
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
    task: JoinHandle<()>,
}

struct Session {
    client: Client,
    ctx: BackendContext,
    sync: Arc<SyncService>,
    timelines: HashMap<ConversationId, OpenTimeline>,
}

impl Session {
    async fn new(client: Client, ctx: BackendContext) -> Result<Self> {
        // Offline mode keeps the service alive through network loss and
        // resumes on its own once the homeserver is reachable again.
        let sync = SyncService::builder(client.clone())
            .with_offline_mode()
            .build()
            .await
            .context("starting sync")?;
        Ok(Self {
            client,
            ctx,
            sync: Arc::new(sync),
            timelines: HashMap::new(),
        })
    }

    async fn run(mut self) -> Result<()> {
        let events = self.ctx.events.clone();
        let user_id = self
            .client
            .user_id()
            .map(|u| u.to_string())
            .unwrap_or_default();
        events.send(BackendEvent::LoggedIn { user_id });
        events.send(BackendEvent::Status("Syncing…".into()));

        self.sync.start().await;
        let mut sync_state = self.sync.state();
        let mut session_changes = self.client.subscribe_to_session_changes();

        let room_list_service = self.sync.room_list_service();
        let all_rooms = room_list_service.all_rooms().await?;
        let (room_stream, controller) = all_rooms.entries_with_dynamic_adapters(ROOM_PAGE_SIZE);
        controller.set_filter(Box::new(new_filter_non_left()));
        let mut room_stream = pin!(room_stream);
        let mut rooms: Vector<matrix_sdk_ui::room_list_service::RoomListItem> = Vector::new();

        loop {
            tokio::select! {
                diffs = room_stream.next() => {
                    let Some(diffs) = diffs else { break };
                    for diff in diffs {
                        diff.apply(&mut rooms);
                    }
                    let list = rooms.iter().map(|r| convert::conversation(r)).collect();
                    if !events.send(BackendEvent::ConversationsReset(list)) {
                        break;
                    }
                }
                state = sync_state.next() => {
                    match state {
                        Some(sync_service::State::Running) => {
                            events.send(BackendEvent::Status(String::new()));
                        }
                        Some(sync_service::State::Error(e)) => {
                            events.send(BackendEvent::Disconnected(e.to_string()));
                            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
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
                command = self.ctx.commands.recv() => {
                    let Ok(command) = command else { break };
                    match command {
                        BackendCommand::Logout => {
                            self.logout().await;
                            return Ok(());
                        }
                        BackendCommand::Shutdown => break,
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

    async fn handle(&mut self, command: BackendCommand) -> Result<()> {
        match command {
            BackendCommand::OpenConversation(id) => self.open(id).await?,
            BackendCommand::CloseConversation(id) => {
                if let Some(open) = self.timelines.remove(&id) {
                    open.task.abort();
                }
            }
            BackendCommand::SendText { conversation, body } => {
                let timeline = self.timeline(&conversation).await?;
                timeline
                    .send(RoomMessageEventContent::text_markdown(body).into())
                    .await?;
            }
            BackendCommand::LoadOlder(id) => {
                let timeline = self.timeline(&id).await?;
                let events = self.ctx.events.clone();
                tokio::spawn(async move {
                    match timeline.paginate_backwards(BACK_PAGINATION).await {
                        Ok(true) => {
                            events.send(BackendEvent::HistoryExhausted(id));
                        }
                        Ok(false) => {}
                        Err(e) => {
                            events.error(format!("Loading history failed: {e}"));
                        }
                    }
                });
            }
            BackendCommand::MarkRead(id) => {
                let timeline = self.timeline(&id).await?;
                tokio::spawn(async move {
                    if let Err(e) = timeline.mark_as_read(ReceiptType::Read).await {
                        log::warn!("mark as read: {e}");
                    }
                });
            }
            BackendCommand::Join(target) => {
                let target = <&RoomOrAliasId>::try_from(target.trim())
                    .map_err(|_| anyhow!("not a room ID or alias: {target}"))?;
                self.client.join_room_by_id_or_alias(target, &[]).await?;
            }
            BackendCommand::Logout | BackendCommand::Shutdown => unreachable!(),
        }
        Ok(())
    }

    /// Stores the current tokens so a restart can restore the session.
    fn save_session(&self) {
        let Some(session) = self.client.matrix_auth().session() else {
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
    /// and cheap at the sizes a chat view holds.
    async fn open(&mut self, id: ConversationId) -> Result<()> {
        if self.timelines.contains_key(&id) {
            return Ok(());
        }
        let room = self.room(&id)?;
        let timeline = Arc::new(room.timeline().await?);
        let (items, mut stream) = timeline.subscribe().await;
        let events = self.ctx.events.clone();
        let conversation = id.clone();
        let task = tokio::spawn(async move {
            let mut items: Vector<Arc<TimelineItem>> = items;
            send_timeline(&events, &conversation, &items);
            while let Some(diffs) = stream.next().await {
                for diff in diffs {
                    diff.apply(&mut items);
                }
                if !send_timeline(&events, &conversation, &items) {
                    break;
                }
            }
        });
        self.timelines.insert(id, OpenTimeline { timeline, task });
        Ok(())
    }

    async fn logout(mut self) {
        self.close_timelines();
        self.sync.stop().await;
        if let Err(e) = self.client.matrix_auth().logout().await {
            log::warn!("server logout failed, removing local data anyway: {e}");
        }
        if let Err(e) = self.ctx.storage.remove_account(&self.ctx.account) {
            log::error!("removing account data: {e:#}");
        }
        self.ctx.events.send(BackendEvent::LoggedOut);
    }

    async fn shutdown(mut self) {
        self.close_timelines();
        self.sync.stop().await;
    }

    fn close_timelines(&mut self) {
        for (_, open) in self.timelines.drain() {
            open.task.abort();
        }
    }
}

fn send_timeline(
    events: &EventSink,
    conversation: &ConversationId,
    items: &Vector<Arc<TimelineItem>>,
) -> bool {
    let messages = items
        .iter()
        .filter_map(|item| convert::message(item))
        .collect();
    events.send(BackendEvent::TimelineReset {
        conversation: conversation.clone(),
        messages,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(user: &str, server: &str) -> LoginRequest {
        LoginRequest {
            protocol: Protocol::Matrix,
            user: user.into(),
            server: server.into(),
            password: String::new(),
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
