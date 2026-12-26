// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What each event a backend reports does to the state.

use caelum_core::{
    AccountEvent, AccountId, AddressStep, BackendEvent, ConversationId, EncryptionEvent,
    LinkPreviewResult, MediaEvent, ResetAuth, RoomEvent, TimelineEvent, VerificationStage,
};
use gpui::Context;

use super::{
    Account, Avatar, ChatEvent, ChatState, Connection, KeyFile, LinkPreview, Linking, Preview,
    RecoveryTask, ThreadList,
};

impl ChatState {
    pub(crate) fn apply(&mut self, id: AccountId, event: BackendEvent, cx: &mut Context<Self>) {
        let Some(account) = self.account_mut(&id) else {
            return;
        };
        match event {
            BackendEvent::Timeline(event) => self.apply_timeline(id, event, cx),
            BackendEvent::Room(event) => self.apply_room(id, event, cx),
            BackendEvent::Media(event) => self.apply_media(id, event, cx),
            BackendEvent::Encryption(event) => self.apply_encryption(id, event),
            BackendEvent::Account(event) => self.apply_account(id, event, cx),
            BackendEvent::Call(event) => self.apply_call(id, event, cx),
            BackendEvent::Status(status) => {
                // An empty status means connected and up to date.
                if status.is_empty() && matches!(account.connection, Connection::Offline(_)) {
                    account.connection = Connection::Online;
                }
                account.status = status;
            }
            BackendEvent::LoggedIn { user_id } => {
                account.user_id = user_id;
                account.connection = Connection::Online;
                if account.signing_in {
                    account.signing_in = false;
                    self.close_conversation(cx);
                    self.active_account = Some(id.clone());
                    cx.emit(ChatEvent::LoginSucceeded(id));
                }
            }
            BackendEvent::LoginFailed(reason) => {
                if account.signing_in {
                    self.remove_account(&id, cx);
                    cx.emit(ChatEvent::LoginFailed(reason));
                } else {
                    account.connection = Connection::Offline(reason.clone());
                    self.error = Some(format!("{}: {reason}", account.user_id));
                }
            }
            BackendEvent::ContinueInBrowser(url) => {
                if account.signing_in {
                    cx.emit(ChatEvent::ContinueInBrowser(url));
                }
            }
            BackendEvent::SignInCode(code) => {
                if account.signing_in {
                    cx.emit(ChatEvent::SignInCode(code));
                }
            }
            BackendEvent::SignInQr(step) => {
                if account.signing_in {
                    cx.emit(ChatEvent::SignInQr(step));
                }
            }
            BackendEvent::Disconnected(reason) => account.connection = Connection::Offline(reason),
            BackendEvent::Error(message) => {
                // A failed verification start leaves its dialog waiting.
                if account.verification == Some(VerificationStage::Waiting) {
                    account.verification = None;
                }
                self.error = Some(message);
            }
            BackendEvent::LoggedOut => self.remove_account(&id, cx),
            BackendEvent::Notify(notification) => self.notify(id, notification, cx),
            BackendEvent::Done(text) => self.set_notice(text, cx),
        }
    }

    /// What happens in the messages of conversations and threads.
    fn apply_timeline(&mut self, id: AccountId, event: TimelineEvent, cx: &mut Context<Self>) {
        let active_conversation = self.active_conversation.clone();
        let is_active = self.active_account.as_ref() == Some(&id);
        let Some(account) = self.account_mut(&id) else {
            return;
        };
        match event {
            TimelineEvent::TimelineReset {
                conversation,
                messages,
            } => {
                account.request_pictures(&messages);
                account
                    .timelines
                    .entry(conversation.clone())
                    .reset(messages);
                self.mark_new_messages_read(&id, &conversation);
                self.request_previews(&id, &conversation);
                cx.emit(ChatEvent::TimelineChanged(id, conversation));
            }
            TimelineEvent::MessagesUpserted {
                conversation,
                messages,
            } => {
                account.request_pictures(&messages);
                account
                    .timelines
                    .entry(conversation.clone())
                    .upsert(messages);
                self.mark_new_messages_read(&id, &conversation);
                self.request_previews(&id, &conversation);
                cx.emit(ChatEvent::TimelineChanged(id, conversation));
            }
            TimelineEvent::Receipt {
                conversation,
                message_id,
                state,
            } => {
                let timeline = account.timelines.entry(conversation.clone());
                if timeline.apply_receipt(&message_id, state) {
                    if is_active && active_conversation.as_ref() == Some(&conversation) {
                        self.show_receipts_in_thread(&id, &conversation);
                    }
                    cx.emit(ChatEvent::TimelineChanged(id, conversation));
                }
            }
            TimelineEvent::Typing {
                conversation,
                users,
            } => account.timelines.entry(conversation).typing = users,
            TimelineEvent::ThreadList {
                conversation,
                entries,
                more,
                error,
            } => {
                if is_active
                    && active_conversation.as_ref() == Some(&conversation)
                    && self.thread_list.is_some()
                {
                    self.thread_list = Some(ThreadList {
                        entries,
                        loading: false,
                        more,
                        error,
                    });
                }
            }
            TimelineEvent::ThreadReset {
                conversation,
                root,
                messages,
            } => {
                let open = is_active && active_conversation.as_ref() == Some(&conversation);
                account.request_pictures(&messages);
                if let Some(thread) = self.thread.as_mut().filter(|t| open && t.root == root) {
                    thread.timeline.reset(messages);
                    self.show_receipts_in_thread(&id, &conversation);
                    self.mark_new_messages_read(&id, &conversation);
                    self.request_previews(&id, &conversation);
                    cx.emit(ChatEvent::TimelineChanged(id, conversation));
                }
            }
            TimelineEvent::HistoryPageFinished {
                conversation,
                thread,
                error,
            } => {
                let timeline = match thread {
                    Some(root) => self
                        .thread
                        .as_mut()
                        .filter(|t| {
                            is_active
                                && active_conversation.as_ref() == Some(&conversation)
                                && t.root == root
                        })
                        .map(|t| &mut t.timeline),
                    None => Some(account.timelines.entry(conversation.clone())),
                };
                if let Some(timeline) = timeline {
                    timeline.loading_older = false;
                    if let Some(error) = error {
                        self.error = Some(error);
                    }
                    cx.emit(ChatEvent::TimelineChanged(id, conversation));
                }
            }
            TimelineEvent::ThreadExhausted { conversation, root } => {
                let open = is_active && active_conversation.as_ref() == Some(&conversation);
                if let Some(thread) = self.thread.as_mut().filter(|t| open && t.root == root) {
                    thread.timeline.at_start = true;
                    thread.timeline.loading_older = false;
                    cx.emit(ChatEvent::TimelineChanged(id, conversation));
                }
            }
            TimelineEvent::ThreadFollowed {
                conversation,
                root,
                followed,
            } => {
                let open = is_active && active_conversation.as_ref() == Some(&conversation);
                if let Some(thread) = self.thread.as_mut().filter(|t| open && t.root == root) {
                    thread.followed = Some(followed);
                }
            }
            TimelineEvent::LiveShares(shares) => account.live_shares = shares,
            TimelineEvent::UnreadThreads { conversation, any } => {
                match any {
                    true => account.unread_threads.insert(conversation),
                    false => account.unread_threads.remove(&conversation),
                };
            }
            TimelineEvent::HistoryExhausted(conversation) => {
                let timeline = account.timelines.entry(conversation.clone());
                timeline.at_start = true;
                timeline.loading_older = false;
                cx.emit(ChatEvent::TimelineChanged(id, conversation));
            }
            TimelineEvent::SearchResults {
                conversation,
                query,
                messages,
                note,
                error,
            } => {
                let open = is_active && active_conversation.as_ref() == Some(&conversation);
                if let Some(search) = self.search.as_mut().filter(|s| open && s.query == query) {
                    search.messages = messages;
                    search.note = note;
                    search.error = error;
                    search.loading = false;
                }
            }
            TimelineEvent::SearchedFurther {
                conversation,
                query,
                messages,
                back_to_ms,
                whole,
                done,
                error,
            } => {
                let open = is_active && active_conversation.as_ref() == Some(&conversation);
                if let Some(search) = self
                    .search
                    .as_mut()
                    .filter(|s| open && s.further && s.query == query)
                {
                    for message in messages {
                        if search.messages.iter().all(|m| m.id != message.id) {
                            search.messages.push(message);
                        }
                    }
                    search
                        .messages
                        .sort_by_key(|m| std::cmp::Reverse(m.timestamp_ms));
                    search.back_to_ms = back_to_ms.or(search.back_to_ms);
                    search.whole |= whole;
                    search.further = !done;
                    search.error = error;
                }
            }
        }
    }

    /// Changes to the conversation list, and to what is known about conversations.
    fn apply_room(&mut self, id: AccountId, event: RoomEvent, cx: &mut Context<Self>) {
        let active_conversation = self.active_conversation.clone();
        let is_active = self.active_account.as_ref() == Some(&id);
        let Some(account) = self.account_mut(&id) else {
            return;
        };
        match event {
            RoomEvent::ConversationsReset(list) => {
                account.connection = Connection::Online;
                let invited = invited(account);
                let read = read_since(account, &list);
                account.request_avatars(list.iter().filter_map(|c| c.avatar.as_ref()));
                account.conversations.reset(list);
                for (conversation, thread) in read {
                    self.dismiss_notification(&id, &conversation, thread, cx);
                }
                self.joined_from_invites(&id, invited);
                self.open_ready_conversation(cx);
            }
            RoomEvent::ConversationReady(conversation) => {
                self.open_when_listed = Some((id.clone(), conversation, None));
                self.open_ready_conversation(cx);
            }
            RoomEvent::ConversationUpserted(mut conversation) => {
                if is_active && active_conversation.as_ref() == Some(&conversation.id) {
                    conversation.unread = conversation.thread_unread.values().sum();
                }
                let invited = invited(account);
                let read = read_since(account, std::slice::from_ref(&conversation));
                account.request_avatars(conversation.avatar.as_ref());
                account.conversations.upsert(conversation);
                for (conversation, thread) in read {
                    self.dismiss_notification(&id, &conversation, thread, cx);
                }
                self.joined_from_invites(&id, invited);
                self.open_ready_conversation(cx);
            }
            RoomEvent::ConversationRemoved(conversation) => {
                account.conversations.remove(&conversation);
                if is_active && active_conversation.as_ref() == Some(&conversation) {
                    self.active_conversation = None;
                }
            }
            RoomEvent::Details(details) => {
                account
                    .details
                    .insert(details.conversation.clone(), details);
            }
            RoomEvent::MemberMatches {
                conversation,
                query,
                members,
            } => account.member_matches = Some((conversation, query, members)),
            RoomEvent::Members {
                conversation,
                members,
            } => {
                // Their pictures are asked for as they show.
                account.members.insert(conversation, members);
            }
            RoomEvent::Spaces(spaces) => {
                account.request_avatars(spaces.iter().filter_map(|s| s.avatar.as_ref()));
                account.spaces = spaces;
                if is_active
                    && let Some(space) = &self.space
                    && !self
                        .active()
                        .is_some_and(|a| a.spaces.iter().any(|s| &s.id == space))
                {
                    self.space = None;
                }
                self.open_ready_conversation(cx);
            }
            RoomEvent::SettingsForm {
                conversation,
                result,
            } => {
                if let Some(form) = self
                    .room_form
                    .as_mut()
                    .filter(|f| is_active && f.conversation == conversation && f.form.is_none())
                {
                    form.form = Some(result);
                }
            }
            RoomEvent::SettingsSaved {
                conversation,
                result,
            } => {
                let open = self
                    .room_form
                    .as_mut()
                    .filter(|f| is_active && f.conversation == conversation);
                match (open, result) {
                    (Some(form), Err(error)) => {
                        form.saving = false;
                        form.error = Some(error);
                    }
                    (Some(_), Ok(())) => self.room_form = None,
                    // Closed meanwhile: only trouble is worth telling.
                    (None, Err(error)) => {
                        self.set_notice(format!("The room did not take the settings: {error}"), cx)
                    }
                    (None, Ok(())) => {}
                }
            }
            RoomEvent::RoomPreview { target, result } => {
                if let Ok(preview) = &result {
                    account.request_avatars(preview.room.avatar.as_ref());
                }
                if let Some(previewed) = self
                    .previewed
                    .as_mut()
                    .filter(|p| is_active && p.target == target)
                {
                    previewed.result = Some(result);
                }
            }
            RoomEvent::SpaceRooms {
                space,
                rooms,
                more,
                error,
            } => {
                account.request_avatars(rooms.iter().filter_map(|r| r.avatar.as_ref()));
                if let Some(listing) = self
                    .space_rooms
                    .as_mut()
                    .filter(|l| is_active && l.space == space)
                {
                    listing.rooms = rooms;
                    listing.more = more;
                    listing.error = error;
                    listing.loading = false;
                }
            }
            RoomEvent::Pinned {
                conversation,
                messages,
            } => {
                account.pinned.insert(conversation, messages);
            }
            RoomEvent::PublicRooms {
                server,
                query,
                rooms,
                more,
                error,
            } => {
                account.request_avatars(rooms.iter().filter_map(|r| r.avatar.as_ref()));
                if let Some(directory) = self
                    .directory
                    .as_mut()
                    .filter(|d| is_active && d.server == server && d.query == query)
                {
                    directory.rooms = rooms;
                    directory.more = more;
                    directory.error = error;
                    directory.loading = false;
                }
            }
        }
    }

    /// Pictures, files and link previews that came in.
    fn apply_media(&mut self, id: AccountId, event: MediaEvent, cx: &mut Context<Self>) {
        let active_conversation = self.active_conversation.clone();
        let is_active = self.active_account.as_ref() == Some(&id);
        let Some(account) = self.account_mut(&id) else {
            return;
        };
        match event {
            MediaEvent::Media {
                conversation,
                message_id,
                whole,
                result,
                ..
            } => {
                let open = is_active && active_conversation.as_ref() == Some(&conversation);
                if open {
                    self.downloads.remove(&message_id);
                }
                if open && self.previews.contains_key(&message_id) {
                    let preview = match result.map(Preview::decode) {
                        Ok(Preview::Ready { image, size, .. }) => {
                            Preview::Ready { image, size, whole }
                        }
                        Ok(preview) => preview,
                        Err(reason) => Preview::Failed(reason),
                    };
                    self.previews.insert(message_id.clone(), preview);
                    cx.emit(ChatEvent::PreviewChanged(id, conversation, message_id));
                }
            }
            MediaEvent::DownloadProgress {
                conversation,
                message_id,
                received,
                total,
            } => {
                if is_active && active_conversation.as_ref() == Some(&conversation) {
                    self.downloads.insert(message_id, (received, total));
                }
            }
            MediaEvent::Arriving { path, file } => cx.emit(ChatEvent::Arriving(path, file)),
            MediaEvent::Saved(path) => {
                self.save_ended(&path);
                cx.emit(ChatEvent::Saved(path));
            }
            MediaEvent::SaveFailed { path, error } => {
                self.save_ended(&path);
                self.error = Some(error);
                cx.emit(ChatEvent::SaveFailed(path));
            }
            MediaEvent::Avatar { key, result } => {
                let avatar = match result.map(Preview::decode) {
                    Ok(Preview::Ready { image, .. }) => Avatar::Ready(image),
                    _ => Avatar::Failed,
                };
                account.asked_avatars.borrow_mut().remove(&key);
                account.avatars.insert(key, avatar);
            }
            MediaEvent::LinkPreview {
                conversation,
                url,
                result,
            } => {
                let preview = match result {
                    LinkPreviewResult::Ready(page) => LinkPreview::Ready {
                        url: page.url,
                        title: page.title,
                        description: page.description,
                        site: page.site,
                        image: page.image.and_then(|bytes| match Preview::decode(bytes) {
                            Preview::Ready { image, .. } => Some(image),
                            _ => None,
                        }),
                    },
                    LinkPreviewResult::AskFirst => LinkPreview::AskFirst,
                    LinkPreviewResult::Nothing => LinkPreview::None,
                    LinkPreviewResult::Failed(reason) => {
                        log::debug!("link preview of {url}: {reason}");
                        LinkPreview::None
                    }
                };
                self.link_previews
                    .insert((id.clone(), conversation.clone(), url.clone()), preview);
                cx.emit(ChatEvent::LinkPreviewChanged(id, conversation, url));
            }
            MediaEvent::ImagePacks {
                conversation,
                packs,
                can_create,
            } => {
                if can_create {
                    account.makes_packs.insert(conversation.clone());
                } else {
                    account.makes_packs.remove(&conversation);
                }
                account.request_images(packs.iter().flat_map(|pack| {
                    pack.avatar
                        .iter()
                        .chain(pack.images.iter().map(|image| &image.key))
                }));
                let adding = account.adding_pack.as_ref();
                let added = packs
                    .iter()
                    .find(|pack| Some(&pack.id) == adding)
                    .map(|pack| pack.name.clone());
                account.image_packs.insert(conversation, packs);
                if let Some(name) = added {
                    account.adding_pack = None;
                    self.set_notice(format!("Added “{name}” to your stickers."), cx);
                }
            }
            MediaEvent::PackReplaced { from, to } => {
                // Changed back, it has an id it had before.
                account.replaced_packs.remove(&to);
                account.replaced_packs.insert(from, to);
            }
            MediaEvent::PackFailed(reason) => {
                self.error = Some(format!("Could not change the pack: {reason}"));
            }
        }
    }

    /// Encryption, verification and recovery.
    fn apply_encryption(&mut self, id: AccountId, event: EncryptionEvent) {
        let Some(account) = self.account_mut(&id) else {
            return;
        };
        match event {
            EncryptionEvent::CanGrantLogin(ways) => account.grant_ways = ways,
            EncryptionEvent::LoginGrant(stage) => {
                if matches!(account.recovery, RecoveryTask::Grant(_)) {
                    account.recovery = RecoveryTask::Grant(stage);
                }
            }
            EncryptionEvent::Encryption(status) => account.encryption = Some(status),
            EncryptionEvent::Security(security) => {
                account
                    .security
                    .insert(security.conversation.clone(), security);
            }
            EncryptionEvent::VerificationWith(peer) => account.verification_with = peer,
            EncryptionEvent::Verification(stage) => {
                // The end of a flow the user already closed needs no dialog.
                if !(stage.is_finished() && account.verification.is_none()) {
                    account.verification = Some(stage);
                }
            }
            EncryptionEvent::RecoveryKey(key) => account.recovery = RecoveryTask::NewKey(key),
            EncryptionEvent::RecoveryUnlocked => account.recovery = RecoveryTask::Unlocked,
            EncryptionEvent::RecoveryFailed(reason) => {
                account.recovery = RecoveryTask::Failed(reason)
            }
            EncryptionEvent::KeysExported(result) => {
                account.key_file = Some(KeyFile::Exported(result));
            }
            EncryptionEvent::KeysImported(result) => {
                account.key_file = Some(KeyFile::Imported(result));
            }
            EncryptionEvent::ResetNeeds(ResetAuth::Password { retry }) => {
                account.recovery = RecoveryTask::ResetPassword { retry }
            }
            EncryptionEvent::ResetNeeds(ResetAuth::Approve(url)) => {
                account.recovery = RecoveryTask::ResetApproval(url)
            }
            EncryptionEvent::IdentityChanges {
                conversation,
                changes,
            } => {
                if changes.is_empty() {
                    account.identity_changes.remove(&conversation);
                } else {
                    account.identity_changes.insert(conversation, changes);
                }
            }
        }
    }

    /// The user's account, its sessions and the people it knows.
    fn apply_account(&mut self, id: AccountId, event: AccountEvent, cx: &mut Context<Self>) {
        let Some(account) = self.account_mut(&id) else {
            return;
        };
        match event {
            AccountEvent::OwnAvatar(key) => {
                account.request_avatars(key.as_ref());
                account.avatar = key;
            }
            AccountEvent::OwnName(name) => {
                account.display_name = name.filter(|n| !n.trim().is_empty());
            }
            AccountEvent::PushKey(key) => cx.emit(ChatEvent::PushKey(id, key)),
            AccountEvent::UserMatches {
                query,
                users,
                error,
            } => {
                account.request_avatars(users.iter().filter_map(|u| u.avatar.as_ref()));
                account.user_matches = Some((query, users, error));
            }
            AccountEvent::Devices(devices) => {
                account.devices = Some(devices);
                account.sign_out_needs = None;
            }
            AccountEvent::SignOutNeeds(auth) => account.sign_out_needs = Some(auth),
            AccountEvent::IgnoredUsers(users) => account.ignored = users,
            AccountEvent::MutualRooms { user, rooms } => {
                account.mutual_rooms.insert(user, rooms);
            }
            AccountEvent::OwnPresence(presence) => account.presence = Some(presence),
            AccountEvent::NotifyDefaults(defaults) => account.notify_defaults = Some(defaults),
            AccountEvent::Addresses(addresses) => account.addresses = Some(addresses),
            AccountEvent::AddressStep(step) => match step {
                AddressStep::Confirm { address, code } => {
                    account.linking = Linking::Confirm {
                        address,
                        code,
                        working: false,
                        error: None,
                    };
                }
                AddressStep::Failed(reason) => account.linking.failed(reason),
                AddressStep::Done => account.linking = Linking::default(),
            },
            AccountEvent::PrivateReceipts(private) => account.private_receipts = private,
            AccountEvent::LoadsHistory(on) => account.loads_history = on,
            AccountEvent::AccountPage(page) => account.account_page = Some(page),
            AccountEvent::OpenPage(url) => account.open_page = Some(url),
            AccountEvent::PasswordChanged(result) => account.password_changed = Some(result),
            AccountEvent::DeleteFailed(reason) => account.delete_failed = Some(reason),
        }
    }
}

/// Reading one thread elsewhere can leave the rest of its room unread.
fn read_since(
    account: &Account,
    updated: &[caelum_core::Conversation],
) -> Vec<(ConversationId, Option<String>)> {
    let mut read = Vec::new();
    for c in updated {
        let Some(old) = account.conversations.get(&c.id) else {
            continue;
        };
        for thread in caelum_core::read_between(old, c) {
            read.push((c.id.clone(), thread));
        }
    }
    read
}

fn invited(account: &Account) -> Vec<ConversationId> {
    account
        .conversations
        .items()
        .iter()
        .filter(|c| c.invite.is_some())
        .map(|c| c.id.clone())
        .collect()
}
