// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The account itself: the name it shows, its availability, its sessions,
//! the people it ignores, and whether its read receipts are private.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::error::SdkResult as _;
use anyhow::{Context as _, Result, anyhow, bail};
use caelum_core::{
    AccountEvent, ConversationId, Device, EventSink, OwnPresence, Presence, ResetAuth,
};
use matrix_sdk::Client;
use matrix_sdk::ruma::api::client::discovery::get_authorization_server_metadata::v1::{
    AccountManagementActionData, DeviceDeleteData,
};
use matrix_sdk::ruma::api::client::uiaa::{
    AuthData, MatrixUserIdentifier, Password, UserIdentifier,
};
use matrix_sdk::ruma::presence::PresenceState;
use matrix_sdk::ruma::{OwnedDeviceId, OwnedUserId, UserId};

use crate::Session;

/// Settings kept on this device for the account.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    /// Read receipts go out as `m.read.private`.
    pub private_receipts: bool,
    /// The whole history of all rooms loads in the background.
    pub loads_history: bool,
}

impl Settings {
    fn path(dir: &Path) -> PathBuf {
        dir.join("matrix-settings.json")
    }

    pub(crate) fn load(dir: &Path) -> Self {
        caelum_core::fs::read(Self::path(dir))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self, dir: &Path) -> Result<()> {
        caelum_core::fs::write(Self::path(dir), &serde_json::to_vec(self)?)?;
        Ok(())
    }
}

/// Matrix's presence states as the UI shows them. Matrix has no "busy":
/// that is away with a status message.
pub(crate) fn presence(state: &PresenceState) -> Presence {
    match state {
        PresenceState::Online => Presence::Online,
        PresenceState::Unavailable => Presence::Away,
        _ => Presence::Offline,
    }
}

fn presence_state(presence: Presence) -> PresenceState {
    match presence {
        Presence::Online => PresenceState::Online,
        Presence::Away | Presence::Busy => PresenceState::Unavailable,
        Presence::Offline => PresenceState::Offline,
    }
}

/// How many batches of rooms shared with someone are asked for at most.
const MUTUAL_ROOM_BATCHES: usize = 20;

/// A person's availability and status message, or `None` where the
/// server does not share it.
pub(crate) async fn fetch_presence(
    client: &Client,
    user: &UserId,
) -> Option<(Presence, Option<String>)> {
    match client.fetch_presence(user).await {
        Ok(response) => Some((
            presence(&response.presence),
            response.status_msg.filter(|s| !s.trim().is_empty()),
        )),
        Err(e) => {
            log::debug!("presence of {user}: {e}");
            None
        }
    }
}

/// How long availability is gathered before it is handed on: each time, the
/// whole conversation list is sent again.
const PRESENCE_GATHER: web_time::Duration = web_time::Duration::from_secs(1);

/// Fetches the availability of direct chat peers, a few at a time, and
/// hands it to the session, together where it comes at about the same time.
pub(crate) fn poll_presence(
    client: Client,
    users: Vec<OwnedUserId>,
    found: tokio::sync::mpsc::UnboundedSender<Vec<crate::PresenceFound>>,
) {
    caelum_core::rt::spawn(async move {
        use futures_util::StreamExt as _;
        let mut fetches = futures_util::stream::iter(users)
            .map(|user| {
                let client = client.clone();
                async move {
                    let presence = fetch_presence(&client, &user).await;
                    (user, presence)
                }
            })
            .buffer_unordered(4);
        let mut gathered = Vec::new();
        let mut handed = web_time::Instant::now();
        while let Some(result) = fetches.next().await {
            gathered.push(result);
            if handed.elapsed() >= PRESENCE_GATHER {
                if found.send(std::mem::take(&mut gathered)).is_err() {
                    return;
                }
                handed = web_time::Instant::now();
            }
        }
        if !gathered.is_empty() {
            let _ = found.send(gathered);
        }
    });
}

impl Session {
    pub(crate) async fn set_display_name(&self, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            bail!("enter a name");
        }
        self.client
            .account()
            .set_display_name(Some(name))
            .await
            .into_anyhow()
            .context("changing your name")?;
        self.ctx
            .events
            .send(AccountEvent::OwnName(Some(name.to_owned())));
        Ok(())
    }

    pub(crate) async fn set_presence(&self, own: OwnPresence) -> Result<()> {
        let status = own.status.clone().filter(|s| !s.trim().is_empty());
        self.client
            .set_presence(presence_state(own.presence), status.clone(), true)
            .await
            .into_anyhow()
            .context("setting your availability")?;
        self.ctx.events.send(AccountEvent::OwnPresence(OwnPresence {
            presence: own.presence,
            status,
        }));
        Ok(())
    }

    /// Tells the UI the availability the server has for the user.
    pub(crate) fn send_own_presence(&self) {
        let client = self.client.clone();
        let events = self.ctx.events.clone();
        caelum_core::rt::spawn(async move {
            let Some(own) = client.user_id().map(ToOwned::to_owned) else {
                return;
            };
            if let Some((presence, status)) = fetch_presence(&client, &own).await {
                events.send(AccountEvent::OwnPresence(OwnPresence { presence, status }));
            }
        });
    }

    /// Answers `ListMutualRooms` with the rooms the user shares with
    /// `user`, as the homeserver knows them (Matrix 1.19, MSC2666).
    pub(crate) fn list_mutual_rooms(&self, user: String) -> Result<()> {
        let id = crate::manage::user_id(&user)?;
        let client = self.client.clone();
        let events = self.ctx.events.clone();
        caelum_core::rt::spawn(async move {
            let mut rooms = Vec::new();
            let mut from: Option<String> = None;
            // The server hands them out in batches.
            for _ in 0..MUTUAL_ROOM_BATCHES {
                match client.get_mutual_rooms(&id, from.as_deref()).await {
                    Ok(batch) => {
                        rooms.extend(
                            batch
                                .joined
                                .into_iter()
                                .map(|room| ConversationId(room.to_string())),
                        );
                        from = batch.next_batch;
                        if from.is_none() {
                            break;
                        }
                    }
                    Err(e) => {
                        log::info!("rooms shared with {id}: {e}");
                        events.send(AccountEvent::MutualRooms { user, rooms: None });
                        return;
                    }
                }
            }
            events.send(AccountEvent::MutualRooms {
                user,
                rooms: Some(rooms),
            });
        });
        Ok(())
    }

    pub(crate) fn set_private_receipts(&mut self, private: bool) -> Result<()> {
        self.settings.private_receipts = private;
        let dir = self.ctx.storage.account_dir(&self.ctx.account)?;
        self.settings.save(&dir)?;
        self.ctx.events.send(AccountEvent::PrivateReceipts(private));
        Ok(())
    }

    pub(crate) fn set_loads_history(&mut self, on: bool) -> Result<()> {
        self.settings.loads_history = on;
        let dir = self.ctx.storage.account_dir(&self.ctx.account)?;
        self.settings.save(&dir)?;
        self.load_history();
        self.ctx.events.send(AccountEvent::LoadsHistory(on));
        Ok(())
    }

    /// The receipt type that marks messages read, as the user chose.
    pub(crate) fn receipt_type(
        &self,
    ) -> matrix_sdk::ruma::api::client::receipt::create_receipt::v3::ReceiptType {
        use matrix_sdk::ruma::api::client::receipt::create_receipt::v3::ReceiptType;
        if self.settings.private_receipts {
            ReceiptType::ReadPrivate
        } else {
            ReceiptType::Read
        }
    }

    pub(crate) async fn set_ignored(&self, user: &str, ignored: bool) -> Result<()> {
        let user = crate::manage::user_id(user)?;
        let account = self.client.account();
        if ignored {
            account.ignore_user(&user).await
        } else {
            account.unignore_user(&user).await
        }
        .into_anyhow()
        .with_context(|| {
            if ignored {
                format!("ignoring {user}")
            } else {
                format!("no longer ignoring {user}")
            }
        })
    }

    /// Answers `ListDevices`.
    pub(crate) fn list_devices(&self) {
        let client = self.client.clone();
        let events = self.ctx.events.clone();
        caelum_core::rt::spawn(async move {
            let devices = devices(&client).await.map_err(|e| format!("{e:#}"));
            events.send(AccountEvent::Devices(devices));
        });
    }

    pub(crate) async fn rename_device(&self, device: &str, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            bail!("enter a name for the session");
        }
        let device: OwnedDeviceId = device.into();
        self.client
            .rename_device(&device, name)
            .await
            .into_anyhow()
            .context("renaming the session")?;
        self.list_devices();
        Ok(())
    }

    /// Signs other sessions out. The server asks who the user is first: the
    /// password for an account that has one, or, for accounts signed in
    /// through OAuth 2.0, the account page of the server, which ends
    /// sessions itself.
    pub(crate) async fn sign_out_devices(
        &self,
        devices: Vec<String>,
        password: Option<String>,
    ) -> Result<()> {
        let own = self.client.device_id().map(ToOwned::to_owned);
        let devices: Vec<OwnedDeviceId> = devices
            .into_iter()
            .map(OwnedDeviceId::from)
            .filter(|d| Some(d) != own.as_ref())
            .collect();
        if devices.is_empty() {
            return Ok(());
        }
        if self.client.oauth().full_session().is_some() {
            let url = account_page(&self.client, &devices[0]).await?;
            self.ctx
                .events
                .send(AccountEvent::SignOutNeeds(ResetAuth::Approve(url)));
            return Ok(());
        }
        let auth = password.map(|password| {
            let user = self
                .client
                .user_id()
                .map(ToString::to_string)
                .unwrap_or_default();
            AuthData::Password(Password::new(
                UserIdentifier::Matrix(MatrixUserIdentifier::new(user)),
                password,
            ))
        });
        let retry = auth.is_some();
        match self.client.delete_devices(&devices, auth).await {
            Ok(_) => {
                self.list_devices();
                Ok(())
            }
            Err(e) => {
                if let Some(uiaa) = e.as_uiaa_response() {
                    let password = uiaa
                        .flows
                        .iter()
                        .any(|flow| flow.stages.iter().any(|s| s.as_str() == "m.login.password"));
                    if password {
                        self.ctx
                            .events
                            .send(AccountEvent::SignOutNeeds(ResetAuth::Password { retry }));
                        return Ok(());
                    }
                    bail!(
                        "Your server wants you to confirm this in a way Anemo cannot offer. \
                         Sign the session out from another client."
                    );
                }
                Err(anyhow!("{e}")).context("signing the session out")
            }
        }
    }
}

impl Session {
    /// The password the server asks for to confirm who the user is, as
    /// user-interactive authentication (UIA) wants it.
    pub(crate) fn password_auth(&self, password: &str) -> AuthData {
        let user = self
            .client
            .user_id()
            .map(ToString::to_string)
            .unwrap_or_default();
        AuthData::Password(Password::new(
            UserIdentifier::Matrix(MatrixUserIdentifier::new(user)),
            password.to_owned(),
        ))
    }

    /// The account page of a server that manages the account through
    /// OAuth 2.0 (MSC3861), at `action`; `None` when Anemo manages it.
    async fn managed_page(
        &self,
        action: AccountManagementActionData<'_>,
    ) -> Result<Option<String>> {
        if self.client.oauth().full_session().is_none() {
            return Ok(None);
        }
        let metadata = self
            .client
            .oauth()
            .server_metadata()
            .await
            .into_anyhow()
            .context("asking the server for its account page")?;
        let url = metadata
            .account_management_url_with_action(action)
            .or(metadata.account_management_uri)
            .ok_or_else(|| anyhow!("your server has no account page"))?;
        Ok(Some(url.to_string()))
    }

    /// Tells the UI whether the account is managed on its server's page.
    pub(crate) async fn send_account_page(&self) {
        let page = self
            .managed_page(AccountManagementActionData::Profile)
            .await
            .unwrap_or_else(|e| {
                log::debug!("account page: {e:#}");
                None
            });
        self.ctx.events.send(AccountEvent::AccountPage(page));
    }

    /// Sets the account's picture from an image file, or removes it.
    pub(crate) async fn set_own_avatar(&self, path: Option<PathBuf>) -> Result<()> {
        let account = self.client.account();
        let url = match path {
            Some(path) => {
                let png = avatar_png(&path).await?;
                let url = account
                    .upload_avatar(&mime::IMAGE_PNG, png)
                    .await
                    .into_anyhow()
                    .context("setting your picture")?;
                Some(url.to_string())
            }
            None => {
                account
                    .set_avatar_url(None)
                    .await
                    .into_anyhow()
                    .context("removing your picture")?;
                None
            }
        };
        self.ctx.events.send(AccountEvent::OwnAvatar(url));
        Ok(())
    }

    /// Sets a room's picture from an image file, or removes it. The room
    /// list shows it once the change syncs.
    pub(crate) async fn set_room_avatar(
        &self,
        conversation: &caelum_core::ConversationId,
        path: Option<PathBuf>,
    ) -> Result<()> {
        let room = self.room(conversation)?;
        match path {
            Some(path) => {
                let png = avatar_png(&path).await?;
                room.upload_avatar(&mime::IMAGE_PNG, png, None)
                    .await
                    .into_anyhow()
                    .context("setting the room's picture")?;
            }
            None => {
                room.remove_avatar()
                    .await
                    .into_anyhow()
                    .context("removing the room's picture")?;
            }
        }
        Ok(())
    }

    /// Changes the password, confirmed with the current one.
    pub(crate) async fn change_password(&self, current: &str, new: &str) -> Result<()> {
        if let Some(url) = self
            .managed_page(AccountManagementActionData::Profile)
            .await?
        {
            self.ctx.events.send(AccountEvent::OpenPage(url));
            return Ok(());
        }
        let result = match self
            .client
            .account()
            .change_password(new, Some(self.password_auth(current)))
            .await
        {
            Ok(_) => Ok(()),
            Err(e) => Err(account_error(&e, "change the password")),
        };
        self.ctx.events.send(AccountEvent::PasswordChanged(result));
        Ok(())
    }

    /// Deactivates the account for good. Returns whether it is gone, so
    /// the session ends; otherwise the UI was told why not, or sent to the
    /// server's page.
    pub(crate) async fn deactivate(&self, password: &str) -> bool {
        match self
            .managed_page(AccountManagementActionData::AccountDeactivate)
            .await
        {
            Ok(Some(url)) => {
                self.ctx.events.send(AccountEvent::OpenPage(url));
                return false;
            }
            Ok(None) => {}
            Err(e) => {
                self.ctx
                    .events
                    .send(AccountEvent::DeleteFailed(format!("{e:#}")));
                return false;
            }
        }
        match self
            .client
            .account()
            .deactivate(None, Some(self.password_auth(password)), false)
            .await
        {
            Ok(_) => true,
            Err(e) => {
                let reason = account_error(&e, "close the account");
                self.ctx.events.send(AccountEvent::DeleteFailed(reason));
                false
            }
        }
    }
}

/// The side of a profile picture, in pixels.
const AVATAR_SIZE: u32 = 512;

/// A picture file made into a square PNG for a profile or a room.
pub(crate) async fn avatar_png(path: &Path) -> Result<Vec<u8>> {
    let bytes =
        caelum_core::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    caelum_image::avatar_png(&bytes, AVATAR_SIZE).await
}

/// What went wrong confirming an account change, for the user.
pub(crate) fn account_error(error: &matrix_sdk::Error, what: &str) -> String {
    use matrix_sdk::ruma::api::error::ErrorKind;
    if let Some(uiaa) = error.as_uiaa_response() {
        let password = uiaa
            .flows
            .iter()
            .any(|flow| flow.stages.iter().any(|s| s.as_str() == "m.login.password"));
        if !password {
            return format!(
                "Your server wants you to confirm this in a way Anemo cannot offer; {what} \
                 from another client."
            );
        }
        if uiaa.auth_error.is_some() {
            return "That is not your current password.".to_owned();
        }
    }
    match error.client_api_error_kind() {
        Some(ErrorKind::Forbidden) => "That is not your current password.".to_owned(),
        Some(ErrorKind::WeakPassword) => {
            "The server finds the new password too weak; choose a longer one.".to_owned()
        }
        _ => format!("Could not {what}: {error}"),
    }
}

/// The page of an OAuth 2.0 server where the user ends `device`'s session.
async fn account_page(client: &Client, device: &OwnedDeviceId) -> Result<String> {
    let metadata = client
        .oauth()
        .server_metadata()
        .await
        .into_anyhow()
        .context("asking the server for its account page")?;
    metadata
        .account_management_url_with_action(AccountManagementActionData::DeviceDelete(
            DeviceDeleteData::new(device),
        ))
        .map(|url| url.to_string())
        .ok_or_else(|| anyhow!("your server has no account page to sign sessions out on"))
}

/// The account's sessions, this one first, then the most recently active.
async fn devices(client: &Client) -> Result<Vec<Device>> {
    let response = client
        .devices()
        .await
        .into_anyhow()
        .context("listing your sessions")?;
    let own_device = client.device_id().map(ToOwned::to_owned);
    let own_user = client.user_id().map(ToOwned::to_owned);
    let mut known = HashMap::new();
    if let Some(user) = &own_user
        && let Ok(devices) = client.encryption().get_user_devices(user).await
    {
        for device in devices.devices() {
            // Signed by the account's identity, as other clients show it:
            // the SDK trusts this device locally whether or not it is.
            known.insert(
                device.device_id().to_owned(),
                device.is_cross_signed_by_owner(),
            );
        }
    }
    let mut devices: Vec<Device> = response
        .devices
        .into_iter()
        .map(|d| Device {
            current: Some(&d.device_id) == own_device.as_ref(),
            verified: known.get(&d.device_id).copied(),
            name: d.display_name.filter(|n| !n.trim().is_empty()),
            last_seen_ms: d.last_seen_ts.map(|ts| i64::from(ts.0)),
            last_seen_ip: d.last_seen_ip,
            id: d.device_id.to_string(),
        })
        .collect();
    devices.sort_by(|a, b| {
        b.current
            .cmp(&a.current)
            .then(b.last_seen_ms.cmp(&a.last_seen_ms))
    });
    Ok(devices)
}

/// Tells the UI the users ignored now, as they change.
pub(crate) fn follow_ignored(client: &Client, events: EventSink) {
    let mut ignored = client.subscribe_to_ignore_user_list_changes();
    let send = move |users: Vec<OwnedUserId>| {
        events.send(AccountEvent::IgnoredUsers(
            users.iter().map(ToString::to_string).collect(),
        ))
    };
    send(ignored.get());
    caelum_core::rt::spawn(async move {
        while let Some(users) = ignored.next().await {
            if !send(users) {
                break;
            }
        }
    });
}
