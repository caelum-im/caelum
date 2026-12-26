// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The state fed with events, and what it asks backends for.

use super::*;
use std::cell::RefCell;
use std::rc::Rc;

use caelum_core::{
    AccountEvent, BackendEvent, DeviceTrust, EncryptionEvent, EncryptionStatus, LinkPreviewResult,
    MediaEvent, RecoveryStatus, RoomEvent, TimelineEvent,
};
use gpui::{AppContext as _, TestAppContext};

#[gpui::test]
fn display_preferences_survive_restart_and_forget_removed_accounts(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let open = |cx: &mut TestAppContext| {
        let storage = Storage::new(dir.path(), false).unwrap();
        cx.new(|cx| ChatState::new(storage, cx))
    };
    let id = AccountId("local".into());
    open(cx).update(cx, |chat, cx| {
        assert!(!chat.compact());
        chat.toggle_compact(cx);
        chat.set_account_color(id.clone(), Some(0x3963bb), cx);
    });
    open(cx).update(cx, |chat, cx| {
        assert!(chat.compact());
        assert_eq!(chat.account_color(&id), Some(0x3963bb));
        chat.remove_account(&id, cx);
    });
    open(cx).read_with(cx, |chat, _| {
        assert!(chat.compact());
        assert_eq!(chat.account_color(&id), None);
    });
}

fn stage(chat: &ChatState, id: &AccountId) -> Option<VerificationStage> {
    chat.account(id).unwrap().verification.clone()
}

#[gpui::test]
fn verification_dialog_follows_backend_and_user(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let id = chat.add_demo_account(Protocol::Matrix, "@me:example.org", vec![], cx);
        assert_eq!(chat.account(&id).unwrap().encryption, None);
        let status = EncryptionStatus {
            device: DeviceTrust::Unverified,
            recovery: RecoveryStatus::Incomplete,
        };
        chat.apply(
            id.clone(),
            BackendEvent::Encryption(EncryptionEvent::Encryption(status)),
            cx,
        );
        assert_eq!(chat.account(&id).unwrap().encryption, Some(status));

        let incoming = VerificationStage::Incoming {
            device: "Phone".into(),
        };
        chat.apply(
            id.clone(),
            BackendEvent::Encryption(EncryptionEvent::Verification(incoming.clone())),
            cx,
        );
        assert_eq!(stage(chat, &id), Some(incoming.clone()));

        // Declining closes the dialog, and the cancellation the backend
        // then reports does not reopen it.
        chat.close_verification(&id, cx);
        assert_eq!(stage(chat, &id), None);
        let cancelled = VerificationStage::Cancelled("Verification cancelled.".into());
        chat.apply(
            id.clone(),
            BackendEvent::Encryption(EncryptionEvent::Verification(cancelled.clone())),
            cx,
        );
        assert_eq!(stage(chat, &id), None);

        // A cancellation from the other side while the dialog is open shows.
        chat.start_verification(&id, cx);
        assert_eq!(stage(chat, &id), Some(VerificationStage::Waiting));
        chat.apply(
            id.clone(),
            BackendEvent::Encryption(EncryptionEvent::Verification(cancelled.clone())),
            cx,
        );
        assert_eq!(stage(chat, &id), Some(cancelled));
        chat.close_verification(&id, cx);

        // A failed start closes the waiting dialog and shows the error.
        chat.start_verification(&id, cx);
        chat.apply(id.clone(), BackendEvent::Error("no identity".into()), cx);
        assert_eq!(stage(chat, &id), None);
        assert_eq!(chat.error.as_deref(), Some("no identity"));

        // Verifying a person names them in the dialog; verifying this
        // device again names no one.
        chat.verify_user("@bob:example.org".into(), "Bob".into(), cx);
        let account = chat.account(&id).unwrap();
        assert_eq!(account.verification, Some(VerificationStage::Waiting));
        assert_eq!(
            account.verification_with,
            VerificationPeer::User("Bob".into())
        );
        chat.close_verification(&id, cx);
        chat.start_verification(&id, cx);
        assert_eq!(
            chat.account(&id).unwrap().verification_with,
            VerificationPeer::OwnDevice
        );
        chat.close_verification(&id, cx);

        // A person's request says who they are before it shows.
        chat.apply(
            id.clone(),
            BackendEvent::Encryption(EncryptionEvent::VerificationWith(VerificationPeer::User(
                "Carol".into(),
            ))),
            cx,
        );
        chat.apply(
            id.clone(),
            BackendEvent::Encryption(EncryptionEvent::Verification(incoming.clone())),
            cx,
        );
        let account = chat.account(&id).unwrap();
        assert_eq!(account.verification, Some(incoming));
        assert_eq!(
            account.verification_with,
            VerificationPeer::User("Carol".into())
        );
    });
}

#[gpui::test]
fn messages_count_as_read_only_while_the_window_has_focus(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let juliet = ConversationId("juliet@example.net".into());
        let list = vec![caelum_core::Conversation::new(
            juliet.0.clone(),
            "Juliet",
            caelum_core::ConversationKind::Direct,
        )];
        let (id, commands) = chat.add_offline_account(
            Protocol::Xmpp,
            "me@example.net",
            vec![BackendEvent::Room(RoomEvent::ConversationsReset(list))],
            cx,
        );
        let marks = || {
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter(|c| {
                    matches!(
                        c,
                        BackendCommand::Conversation(ConversationCommand::MarkRead(_))
                    )
                })
                .count()
        };
        let message = |chat: &mut ChatState, n: u32, own: bool, cx: &mut Context<ChatState>| {
            let sender = if own {
                "me@example.net"
            } else {
                "juliet@example.net"
            };
            let mut m = caelum_core::Message::text(format!("m{n}"), sender, "hi", n.into());
            m.own = own;
            chat.apply(
                id.clone(),
                BackendEvent::Timeline(TimelineEvent::MessagesUpserted {
                    conversation: juliet.clone(),
                    messages: vec![m],
                }),
                cx,
            );
        };

        // In the background, opening a chat and receiving messages
        // marks nothing read.
        chat.set_window_active(false, cx);
        chat.open_conversation(juliet.clone(), cx);
        message(chat, 1, false, cx);
        assert_eq!(marks(), 0);

        // Focus marks what arrived meanwhile, and later messages too.
        chat.set_window_active(true, cx);
        assert_eq!(marks(), 1);
        message(chat, 2, false, cx);
        assert_eq!(marks(), 1);
        // Own messages need no marking, and regaining focus with nothing
        // new marks nothing.
        message(chat, 3, true, cx);
        chat.set_window_active(false, cx);
        chat.set_window_active(true, cx);
        assert_eq!(marks(), 0);
    });
}

#[gpui::test]
fn notifications_show_for_chats_out_of_sight_and_go_once_read(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    let seen = Rc::new(RefCell::new(Vec::<String>::new()));
    let record = seen.clone();
    cx.update(|cx| {
        cx.subscribe(&chat, move |_, event: &ChatEvent, _| match event {
            ChatEvent::Notify(_, n) => record
                .borrow_mut()
                .push(format!("show {}", n.conversation.0)),
            ChatEvent::DismissNotification(_, c, _) => {
                record.borrow_mut().push(format!("dismiss {}", c.0))
            }
            _ => {}
        })
        .detach()
    });
    let take = || std::mem::take(&mut *seen.borrow_mut());
    let juliet = ConversationId("juliet@example.net".into());
    let romeo = ConversationId("romeo@example.net".into());
    let (id, _commands) = chat.update(cx, |chat, cx| {
        chat.add_offline_account(
            Protocol::Xmpp,
            "me@example.net",
            vec![listed(&juliet.0), listed(&romeo.0)],
            cx,
        )
    });
    let notify = |cx: &mut TestAppContext, conversation: &ConversationId| {
        let n = Notification::new(conversation.clone(), "Someone", None, "hi", false);
        chat.update(cx, |chat, cx| {
            chat.apply(id.clone(), BackendEvent::Notify(n), cx)
        });
    };
    let unread = |cx: &mut TestAppContext, conversation: &ConversationId, count: u64| {
        let mut c = caelum_core::Conversation::new(
            conversation.0.clone(),
            conversation.0.clone(),
            caelum_core::ConversationKind::Direct,
        );
        c.unread = count;
        chat.update(cx, |chat, cx| {
            chat.apply(
                id.clone(),
                BackendEvent::Room(RoomEvent::ConversationUpserted(c)),
                cx,
            )
        });
    };

    // With Juliet open in front, only Romeo's message notifies.
    chat.update(cx, |chat, cx| {
        chat.set_window_active(true, cx);
        chat.open_conversation(juliet.clone(), cx);
    });
    notify(cx, &juliet);
    notify(cx, &romeo);
    assert_eq!(take(), ["show romeo@example.net"]);

    // In the background Juliet's notifies too, and focus on her chat
    // removes it.
    chat.update(cx, |chat, cx| chat.set_window_active(false, cx));
    notify(cx, &juliet);
    assert_eq!(take(), ["show juliet@example.net"]);
    chat.update(cx, |chat, cx| chat.set_window_active(true, cx));
    assert_eq!(take(), ["dismiss juliet@example.net"]);

    // Reading Romeo's chat elsewhere removes his, once.
    unread(cx, &romeo, 2);
    unread(cx, &romeo, 0);
    unread(cx, &romeo, 0);
    assert_eq!(take(), ["dismiss romeo@example.net"]);

    // Opening a notified chat with focus removes its notification.
    notify(cx, &romeo);
    chat.update(cx, |chat, cx| {
        chat.notification_opened(id.clone(), romeo.clone(), None, cx)
    });
    assert_eq!(
        take(),
        ["show romeo@example.net", "dismiss romeo@example.net"]
    );

    // Signing out removes what the account had showing.
    notify(cx, &juliet);
    chat.update(cx, |chat, cx| {
        chat.apply(id.clone(), BackendEvent::LoggedOut, cx)
    });
    assert_eq!(
        take(),
        ["show juliet@example.net", "dismiss juliet@example.net"]
    );
    chat.update(cx, |chat, _| assert!(chat.take_notified().is_empty()));
}
fn listed(jid: &str) -> BackendEvent {
    BackendEvent::Room(RoomEvent::ConversationUpserted(
        caelum_core::Conversation::new(jid, jid, caelum_core::ConversationKind::Direct),
    ))
}

#[gpui::test]
fn thread_notifications_survive_startup_and_follow_the_visible_timeline(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let (id, commands) =
            chat.add_offline_account(Protocol::Matrix, "@me:example.org", vec![], cx);
        let room = ConversationId("!room:example.org".into());
        let root = "$old".to_owned();
        chat.set_window_active(true, cx);
        chat.notification_opened(id.clone(), room.clone(), Some(root.clone()), cx);
        assert!(chat.thread.is_none());
        chat.apply(id.clone(), listed(&room.0), cx);
        assert_eq!(chat.thread_root(), Some(root.clone()));
        assert!(std::iter::from_fn(|| commands.try_recv().ok()).any(|cmd| {
            assert!(!matches!(cmd, BackendCommand::Conversation(ConversationCommand::MarkRead(_))));
            matches!(cmd, BackendCommand::Thread(ThreadCommand::OpenThread { root: r, .. }) if r == root)
        }));
        let mut reply = Notification::new(room.clone(), "Room", None, "reply", false);
        reply.thread = Some(root.clone());
        chat.notify(id.clone(), reply.clone(), cx);
        assert!(chat.notified.is_empty());
        chat.notification_opened(id.clone(), room.clone(), None, cx);
        assert!(chat.thread.is_none());
        chat.notify(id.clone(), reply, cx);
        assert_eq!(chat.notified.len(), 1);
        chat.open_thread(root, cx);
        assert!(chat.notified.is_empty());
    });
}

#[gpui::test]
fn notification_buttons_answer_without_opening_the_chat(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let (id, commands) =
            chat.add_offline_account(Protocol::Matrix, "@me:example.org", vec![], cx);
        let room = ConversationId("!room:example.org".into());
        let root = "$root".to_owned();
        let mut message = Notification::new(room.clone(), "Room", None, "hi", false);
        message.thread = Some(root.clone());
        chat.notify(id.clone(), message.clone(), cx);
        while commands.try_recv().is_ok() {}

        chat.notification_mark_read(id.clone(), room.clone(), Some(root.clone()), cx);
        assert!(chat.notified.is_empty());
        assert!(chat.active_conversation.is_none());
        assert!(matches!(
            commands.try_recv(),
            Ok(BackendCommand::Conversation(ConversationCommand::MarkNotificationRead { conversation, thread }))
                if conversation == room && thread.as_ref() == Some(&root)
        ));

        // A blank reply sends nothing; a reply goes to the thread.
        chat.notify(id.clone(), message, cx);
        chat.notification_reply(id.clone(), room.clone(), Some(root.clone()), " ".into(), cx);
        assert!(commands.try_recv().is_err());
        assert_eq!(chat.notified.len(), 1);
        chat.notification_reply(
            id.clone(),
            room.clone(),
            Some(root.clone()),
            " On my way \n".into(),
            cx,
        );
        assert!(chat.notified.is_empty());
        assert!(chat.active_conversation.is_none());
        assert!(matches!(
            commands.try_recv(),
            Ok(BackendCommand::Conversation(ConversationCommand::ReplyToNotification { conversation, thread, body }))
                if conversation == room && thread == Some(root) && body == "On my way"
        ));
    });
}

#[gpui::test]
fn a_ready_conversation_opens_once_listed(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let (id, commands) =
            chat.add_offline_account(Protocol::Xmpp, "me@example.net", vec![], cx);
        chat.add_contact("Romeo@Example.net".into());
        assert!(matches!(
            commands.try_recv(),
            Ok(BackendCommand::Account(AccountCommand::AddContact(address))) if address == "Romeo@Example.net"
        ));
        // Reported ready before it is listed: it opens once listed, and
        // another conversation changing opens nothing.
        let romeo = ConversationId("romeo@example.net".into());
        chat.apply(
            id.clone(),
            BackendEvent::Room(RoomEvent::ConversationReady(romeo.clone())),
            cx,
        );
        assert_eq!(chat.active_conversation, None);
        chat.apply(id.clone(), listed("juliet@example.net"), cx);
        assert_eq!(chat.active_conversation, None);
        chat.apply(id.clone(), listed("romeo@example.net"), cx);
        assert_eq!(chat.active_conversation, Some(romeo.clone()));
        // Once only.
        chat.close_conversation(cx);
        chat.apply(id.clone(), listed("romeo@example.net"), cx);
        assert_eq!(chat.active_conversation, None);
        // Ready when listed already: it opens at once.
        let juliet = ConversationId("juliet@example.net".into());
        chat.apply(
            id.clone(),
            BackendEvent::Room(RoomEvent::ConversationReady(juliet.clone())),
            cx,
        );
        assert_eq!(chat.active_conversation, Some(juliet.clone()));

        while commands.try_recv().is_ok() {}
        chat.answer_contact_request(true);
        assert!(matches!(
            commands.try_recv(),
            Ok(BackendCommand::Account(AccountCommand::AnswerContactRequest { conversation, accept: true }))
                if conversation == juliet
        ));
        chat.answer_invite(false);
        assert!(matches!(
            commands.try_recv(),
            Ok(BackendCommand::Conversation(ConversationCommand::AnswerInvite { conversation, accept: false }))
                if conversation == juliet
        ));
    });
}

#[gpui::test]
fn a_joined_invitation_loads_its_history(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let room = ConversationId("!room:example.org".into());
        let mut invited = caelum_core::Conversation::new(
            room.0.clone(),
            "Room",
            caelum_core::ConversationKind::Group,
        );
        invited.invite = Some(caelum_core::Invite {
            inviter: Some("Ana".into()),
            inviter_address: None,
        });
        let (id, commands) = chat.add_offline_account(
            Protocol::Matrix,
            "@me:example.org",
            vec![BackendEvent::Room(RoomEvent::ConversationsReset(vec![
                invited.clone(),
            ]))],
            cx,
        );
        chat.open_conversation(room.clone(), cx);
        // What the backend answers for an invitation.
        chat.apply(
            id.clone(),
            BackendEvent::Timeline(TimelineEvent::HistoryExhausted(room.clone())),
            cx,
        );
        while commands.try_recv().is_ok() {}

        let mut joined = invited;
        joined.invite = None;
        chat.apply(
            id.clone(),
            BackendEvent::Room(RoomEvent::ConversationsReset(vec![joined])),
            cx,
        );
        let timeline = chat.account(&id).unwrap().timelines.get(&room).unwrap();
        assert!(!timeline.at_start && timeline.loading_older);
        assert!(matches!(
            commands.try_recv(),
            Ok(BackendCommand::Conversation(ConversationCommand::LoadOlder(c))) if c == room
        ));
    });
}

#[gpui::test]
fn recovery_progress_is_tracked(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let id = chat.add_demo_account(Protocol::Matrix, "@me:example.org", vec![], cx);
        let recovery = |chat: &ChatState| chat.account(&id).unwrap().recovery.clone();
        chat.recover(&id, "key".into(), cx);
        assert_eq!(recovery(chat), RecoveryTask::Unlocking);
        chat.apply(
            id.clone(),
            BackendEvent::Encryption(EncryptionEvent::RecoveryFailed("wrong".into())),
            cx,
        );
        assert_eq!(recovery(chat), RecoveryTask::Failed("wrong".into()));
        chat.recover(&id, "key".into(), cx);
        chat.apply(
            id.clone(),
            BackendEvent::Encryption(EncryptionEvent::RecoveryUnlocked),
            cx,
        );
        assert_eq!(recovery(chat), RecoveryTask::Unlocked);
        chat.enable_recovery(&id, None, cx);
        assert_eq!(recovery(chat), RecoveryTask::Enabling);
        chat.apply(
            id.clone(),
            BackendEvent::Encryption(EncryptionEvent::RecoveryKey("EsT".into())),
            cx,
        );
        assert_eq!(recovery(chat), RecoveryTask::NewKey("EsT".into()));
        // Resetting a lost key, with the password, then in the browser.
        chat.reset_recovery(&id, None, None, cx);
        assert_eq!(recovery(chat), RecoveryTask::Resetting);
        let needs = |auth| BackendEvent::Encryption(EncryptionEvent::ResetNeeds(auth));
        chat.apply(id.clone(), needs(ResetAuth::Password { retry: false }), cx);
        assert_eq!(recovery(chat), RecoveryTask::ResetPassword { retry: false });
        chat.reset_recovery(&id, Some("pw".into()), None, cx);
        assert_eq!(recovery(chat), RecoveryTask::Resetting);
        let url = "https://auth.example.org/approve";
        chat.apply(id.clone(), needs(ResetAuth::Approve(url.into())), cx);
        assert_eq!(recovery(chat), RecoveryTask::ResetApproval(url.into()));
        chat.apply(
            id.clone(),
            BackendEvent::Encryption(EncryptionEvent::RecoveryKey("EsU".into())),
            cx,
        );
        assert_eq!(recovery(chat), RecoveryTask::NewKey("EsU".into()));
        chat.clear_recovery(&id, cx);
        assert_eq!(recovery(chat), RecoveryTask::Idle);
    });
}

#[gpui::test]
fn details_belong_to_the_open_conversation_and_changes_go_to_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let room = ConversationId("garden@rooms.example.net".into());
        let (id, commands) =
            chat.add_offline_account(Protocol::Xmpp, "me@example.net", vec![listed(&room.0)], cx);
        chat.create_room(
            "Garden".into(),
            true,
            vec!["romeo@example.net".into()],
            None,
        );
        assert!(matches!(
            commands.try_recv(),
            Ok(BackendCommand::Room(RoomCommand::CreateRoom { name, private: true, invite, space: None }))
                if name == "Garden" && invite == ["romeo@example.net"]
        ));
        let details = ConversationDetails {
            conversation: room.clone(),
            topic: Some("Beans".into()),
            can_rename: true,
            can_set_topic: true,
            can_set_avatar: true,
            can_invite: true,
            can_remove: false,
            can_configure: false,
            can_destroy: false,
            nickname: None,
            voice: Default::default(),
            room: None,
        };
        chat.apply(
            id.clone(),
            BackendEvent::Room(RoomEvent::Details(details.clone())),
            cx,
        );
        assert_eq!(chat.open_details(), None);
        chat.open_conversation(room.clone(), cx);
        assert_eq!(chat.open_details(), Some(&details));

        while commands.try_recv().is_ok() {}
        chat.rename("Allotment".into());
        chat.set_topic("Tomatoes".into());
        chat.invite("juliet@example.net".into());
        let sent: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(matches!(
            &sent[..],
            [
                BackendCommand::Room(RoomCommand::Rename { conversation: a, name }),
                BackendCommand::Room(RoomCommand::SetTopic { conversation: b, topic }),
                BackendCommand::Room(RoomCommand::Invite { conversation: c, address }),
            ] if [a, b, c].iter().all(|c| **c == room)
                && name == "Allotment"
                && topic == "Tomatoes"
                && address == "juliet@example.net"
        ));
    });
}

#[gpui::test]
fn identity_changes_show_in_their_conversation_until_cleared(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let room = ConversationId("!room:example.org".into());
        let (id, commands) = chat.add_offline_account(
            Protocol::Matrix,
            "@me:example.org",
            vec![listed(&room.0)],
            cx,
        );
        chat.open_conversation(room.clone(), cx);
        let change = IdentityChange {
            user_id: "@ann:example.org".into(),
            name: "Ann".into(),
            verified_before: false,
        };
        let report = |changes| BackendEvent::Encryption(EncryptionEvent::IdentityChanges {
            conversation: room.clone(),
            changes,
        });
        chat.apply(id.clone(), report(vec![change.clone()]), cx);
        assert_eq!(chat.open_identity_changes(), std::slice::from_ref(&change));
        while commands.try_recv().is_ok() {}
        chat.accept_identity(change.user_id.clone());
        assert!(matches!(
            commands.try_recv(),
            Ok(BackendCommand::Encryption(EncryptionCommand::AcceptIdentity(user))) if user == change.user_id
        ));
        chat.apply(id.clone(), report(Vec::new()), cx);
        assert!(chat.open_identity_changes().is_empty());
    });
}

#[gpui::test]
fn member_matches_answer_the_open_conversation_and_query(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let room = ConversationId("!room:example.org".into());
        let (id, commands) = chat.add_offline_account(
            Protocol::Matrix,
            "@me:example.org",
            vec![listed(&room.0), listed("!other:example.org")],
            cx,
        );
        chat.open_conversation(room.clone(), cx);
        while commands.try_recv().is_ok() {}
        chat.find_members("an".into());
        assert!(matches!(
            commands.try_recv(),
            Ok(BackendCommand::Room(RoomCommand::FindMembers { conversation, query }))
                if conversation == room && query == "an"
        ));
        let ann = Member::new("@ann:example.org", "Ann");
        let found = |conversation: &str, query: &str| {
            BackendEvent::Room(RoomEvent::MemberMatches {
                conversation: ConversationId(conversation.into()),
                query: query.into(),
                members: vec![ann.clone()],
            })
        };
        chat.apply(id.clone(), found("!other:example.org", "an"), cx);
        assert!(chat.member_matches("an").is_empty());
        chat.apply(id.clone(), found(&room.0, "an"), cx);
        assert_eq!(chat.member_matches("an"), std::slice::from_ref(&ann));
        // A stale answer for what the user typed before shows nothing.
        assert!(chat.member_matches("ann").is_empty());
    });
}

/// A 1×1 PNG: enough for the header GPUI and the decoder read.
const PIXEL: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

fn fetched(commands: &async_channel::Receiver<BackendCommand>) -> Vec<String> {
    std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|c| match c {
            BackendCommand::Media(MediaCommand::FetchAvatar(key)) => Some(key),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn avatars_are_fetched_once_and_shown_when_they_decode(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let (id, commands) =
            chat.add_offline_account(Protocol::Matrix, "@me:example.org", vec![], cx);
        while commands.try_recv().is_ok() {}
        let mut room = Conversation::new(
            "!room:example.org",
            "Room",
            caelum_core::ConversationKind::Group,
        );
        room.avatar = Some("mxc://example.org/room".into());
        chat.apply(
            id.clone(),
            BackendEvent::Room(RoomEvent::ConversationUpserted(room.clone())),
            cx,
        );
        chat.apply(
            id.clone(),
            BackendEvent::Room(RoomEvent::ConversationUpserted(room)),
            cx,
        );
        chat.apply(
            id.clone(),
            BackendEvent::Account(AccountEvent::OwnAvatar(Some("mxc://example.org/me".into()))),
            cx,
        );
        assert_eq!(
            fetched(&commands),
            ["mxc://example.org/room", "mxc://example.org/me"]
        );
        let account = chat.account(&id).unwrap();
        assert!(
            account
                .avatar_image(Some("mxc://example.org/room"))
                .is_none()
        );
        chat.apply(
            id.clone(),
            BackendEvent::Media(MediaEvent::Avatar {
                key: "mxc://example.org/room".into(),
                result: Ok(Arc::new(PIXEL.to_vec())),
            }),
            cx,
        );
        chat.apply(
            id.clone(),
            BackendEvent::Media(MediaEvent::Avatar {
                key: "mxc://example.org/me".into(),
                result: Err("gone".into()),
            }),
            cx,
        );
        let account = chat.account(&id).unwrap();
        assert!(
            account
                .avatar_image(Some("mxc://example.org/room"))
                .is_some()
        );
        // Initials stand in, and the picture is not asked for again.
        assert!(account.avatar_image(account.avatar.as_deref()).is_none());
        chat.apply(
            id.clone(),
            BackendEvent::Account(AccountEvent::OwnAvatar(Some("mxc://example.org/me".into()))),
            cx,
        );
        assert!(fetched(&commands).is_empty());
    });
}

/// The pictures asked for whole, as custom emoji and stickers are.
fn fetched_images(commands: &async_channel::Receiver<BackendCommand>) -> Vec<String> {
    std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|c| match c {
            BackendCommand::Media(MediaCommand::FetchImage(key)) => Some(key),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn custom_emoji_are_fetched_for_the_picker_messages_and_reactions(cx: &mut TestAppContext) {
    use caelum_core::markup::{Block, BlockKind, Rich, Span, Style};
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let (id, commands) =
            chat.add_offline_account(Protocol::Matrix, "@me:example.org", vec![], cx);
        let room = ConversationId("!room:example.org".into());
        chat.apply(
            id.clone(),
            BackendEvent::Room(RoomEvent::ConversationUpserted(Conversation::new(
                &room.0,
                "Room",
                caelum_core::ConversationKind::Group,
            ))),
            cx,
        );
        chat.open_conversation(room.clone(), cx);
        while commands.try_recv().is_ok() {}

        chat.list_image_packs();
        assert!(matches!(
            commands.try_recv(),
            Ok(BackendCommand::Media(MediaCommand::ListImagePacks(c))) if c == room
        ));
        let pack = ImagePack {
            id: "!room:example.org/".into(),
            name: "Blobs".into(),
            avatar: Some("mxc://example.org/pack".into()),
            images: vec![caelum_core::PackImage {
                shortcode: "blob".into(),
                body: "blob".into(),
                key: "mxc://example.org/blob".into(),
                emoticon: true,
                sticker: true,
            }],
            can_edit: false,
            everywhere: Some(false),
        };
        chat.apply(
            id.clone(),
            BackendEvent::Media(MediaEvent::ImagePacks {
                conversation: room.clone(),
                packs: vec![pack.clone()],
                can_create: false,
            }),
            cx,
        );
        assert_eq!(chat.image_packs(), std::slice::from_ref(&pack));
        assert_eq!(
            fetched_images(&commands),
            ["mxc://example.org/pack", "mxc://example.org/blob"]
        );

        let mut message = Message::text("1", "@ann:example.org", ":cat: :blob:", 1);
        let mut block = Block::new(BlockKind::Paragraph, ":cat: :blob:");
        for (range, key) in [(0..5, "cat"), (6..12, "blob")] {
            block.spans.push(Span {
                range,
                style: Style::Emoticon(format!("mxc://example.org/{key}")),
            });
        }
        message.formatted = Some(Rich {
            blocks: vec![block],
        });
        message.reactions = vec![
            caelum_core::Reaction {
                key: "mxc://example.org/party".into(),
                count: 1,
                own: false,
            },
            caelum_core::Reaction {
                key: "👍".into(),
                count: 1,
                own: false,
            },
        ];
        chat.apply(
            id.clone(),
            BackendEvent::Timeline(TimelineEvent::TimelineReset {
                conversation: room.clone(),
                messages: vec![message],
            }),
            cx,
        );
        // The blob was asked for already.
        assert_eq!(
            fetched_images(&commands),
            ["mxc://example.org/cat", "mxc://example.org/party"]
        );

        chat.send_sticker(pack.id.clone(), "blob".into());
        assert!(matches!(
            commands.try_recv(),
            Ok(BackendCommand::Message(MessageCommand::SendSticker { conversation, pack, shortcode, thread: None }))
                if conversation == room && pack == "!room:example.org/" && shortcode == "blob"
        ));
    });
}

#[gpui::test]
fn a_chosen_space_lists_only_its_rooms_while_it_exists(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let (id, commands) = chat.add_offline_account(
            Protocol::Matrix,
            "@me:example.org",
            vec![listed("!a:example.org"), listed("!b:example.org")],
            cx,
        );
        let space = ConversationId("!space:example.org".into());
        let spaces = BackendEvent::Room(RoomEvent::Spaces(vec![Space {
            id: space.clone(),
            name: "Space".into(),
            avatar: None,
            level: 0,
            rooms: vec![ConversationId("!b:example.org".into())],
            ..Default::default()
        }]));
        chat.apply(id.clone(), spaces, cx);
        assert_eq!(chat.listed().count(), 2);
        chat.select_space(Some(space.clone()), cx);
        let names: Vec<&str> = chat.listed().map(|c| c.id.0.as_str()).collect();
        assert_eq!(names, ["!b:example.org"]);

        while commands.try_recv().is_ok() {}
        chat.browse_space(space.clone(), cx);
        assert!(matches!(
            commands.try_recv(),
            Ok(BackendCommand::Room(RoomCommand::ListSpaceRooms { space: s, more: false })) if s == space
        ));
        let child = SpaceChild {
            id: ConversationId("!c:example.org".into()),
            name: "C".into(),
            topic: None,
            avatar: None,
            members: 3,
            joined: false,
            space: false,
            suggested: false,
            alias: None,
        };
        chat.apply(
            id.clone(),
            BackendEvent::Room(RoomEvent::SpaceRooms {
                space: space.clone(),
                rooms: vec![child.clone()],
                more: true,
                error: None,
            }),
            cx,
        );
        let listing = chat.space_rooms.as_ref().unwrap();
        assert_eq!(listing.rooms, [child]);
        assert!(listing.more && !listing.loading);

        // Leaving the space shows every conversation again.
        chat.apply(id.clone(), BackendEvent::Room(RoomEvent::Spaces(Vec::new())), cx);
        assert_eq!(chat.space, None);
        assert_eq!(chat.listed().count(), 2);
    });
}

#[gpui::test]
fn search_results_answer_the_open_conversation_and_query(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let room = ConversationId("!room:example.org".into());
        let (id, commands) = chat.add_offline_account(
            Protocol::Matrix,
            "@me:example.org",
            vec![listed(&room.0)],
            cx,
        );
        chat.open_conversation(room.clone(), cx);
        chat.open_search(cx);
        while commands.try_recv().is_ok() {}
        chat.search(" lunch ".into(), cx);
        assert!(matches!(
            commands.try_recv(),
            Ok(BackendCommand::Conversation(ConversationCommand::Search { conversation, query }))
                if conversation == room && query == "lunch"
        ));
        assert!(chat.search.as_ref().unwrap().loading);
        let results = |query: &str| {
            BackendEvent::Timeline(TimelineEvent::SearchResults {
                conversation: room.clone(),
                query: query.into(),
                messages: vec![Message::text("1", "@ann:example.org", "lunch?", 1)],
                note: Some("Only loaded messages.".into()),
                error: None,
            })
        };
        chat.apply(id.clone(), results("dinner"), cx);
        assert!(chat.search.as_ref().unwrap().messages.is_empty());
        chat.apply(id.clone(), results("lunch"), cx);
        let search = chat.search.as_ref().unwrap();
        assert_eq!(search.messages.len(), 1);
        assert!(!search.loading);
        assert_eq!(search.note.as_deref(), Some("Only loaded messages."));
        chat.close_conversation(cx);
        assert!(chat.search.is_none());
    });
}

#[gpui::test]
fn a_search_goes_on_through_older_history(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let room = ConversationId("!room:example.org".into());
        let (id, commands) = chat.add_offline_account(
            Protocol::Matrix,
            "@me:example.org",
            vec![listed(&room.0)],
            cx,
        );
        chat.open_conversation(room.clone(), cx);
        chat.open_search(cx);
        chat.search("lunch".into(), cx);
        // Not before the first answer.
        chat.search_further(cx);
        assert!(!chat.search.as_ref().unwrap().further);
        let found = |id: &str, ms| Message::text(id, "@ann:example.org", "lunch?", ms);
        chat.apply(
            id.clone(),
            BackendEvent::Timeline(TimelineEvent::SearchResults {
                conversation: room.clone(),
                query: "lunch".into(),
                messages: vec![found("new", 9)],
                note: Some("Only loaded messages.".into()),
                error: None,
            }),
            cx,
        );
        while commands.try_recv().is_ok() {}
        chat.search_further(cx);
        assert!(matches!(
            commands.try_recv(),
            Ok(BackendCommand::Conversation(ConversationCommand::SearchFurther {
                conversation, query, known,
            })) if conversation == room && query == "lunch" && known == ["new"]
        ));
        let further = |messages, back_to_ms, done| {
            BackendEvent::Timeline(TimelineEvent::SearchedFurther {
                conversation: room.clone(),
                query: "lunch".into(),
                messages,
                back_to_ms: Some(back_to_ms),
                whole: done,
                done,
                error: None,
            })
        };
        let first = vec![found("oldest", 1), found("new", 9), found("old", 4)];
        chat.apply(id.clone(), further(first, 1, false), cx);
        let ids = |chat: &ChatState| {
            let search = chat.search.as_ref().unwrap();
            search
                .messages
                .iter()
                .map(|m| m.id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(chat), ["new", "old", "oldest"]);
        assert_eq!(chat.search.as_ref().unwrap().back_to_ms, Some(1));
        chat.stop_searching(cx);
        assert!(matches!(
            commands.try_recv(),
            Ok(BackendCommand::Conversation(ConversationCommand::StopSearch(c))) if c == room
        ));
        // One that was on its way.
        chat.apply(id.clone(), further(vec![found("late", 0)], 0, false), cx);
        assert_eq!(ids(chat).len(), 3);
        chat.search_further(cx);
        chat.apply(id.clone(), further(Vec::new(), 0, true), cx);
        let search = chat.search.as_ref().unwrap();
        assert!(search.whole && !search.further);
        // Another search starts over.
        chat.search("dinner".into(), cx);
        assert!(!chat.search.as_ref().unwrap().whole);
    });
}

#[gpui::test]
fn rooms_in_common_leave_out_the_open_chat(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let direct = ConversationId("!direct:example.org".into());
        let garden = ConversationId("!garden:example.org".into());
        let (id, commands) = chat.add_offline_account(
            Protocol::Matrix,
            "@me:example.org",
            vec![listed(&direct.0), listed(&garden.0)],
            cx,
        );
        chat.open_conversation(direct.clone(), cx);
        while commands.try_recv().is_ok() {}
        let ann = "@ann:example.org";
        chat.list_mutual_rooms(ann.into());
        assert!(matches!(
            commands.try_recv(),
            Ok(BackendCommand::Account(AccountCommand::ListMutualRooms(user))) if user == ann
        ));
        assert!(chat.mutual_rooms(ann).is_none());
        // A room not in the list, such as one the user left, is not shown.
        let gone = ConversationId("!gone:example.org".into());
        chat.apply(
            id.clone(),
            BackendEvent::Account(AccountEvent::MutualRooms {
                user: ann.into(),
                rooms: Some(vec![direct.clone(), garden.clone(), gone]),
            }),
            cx,
        );
        let shown: Vec<ConversationId> = chat
            .mutual_rooms(ann)
            .unwrap()
            .into_iter()
            .map(|c| c.id.clone())
            .collect();
        assert_eq!(shown, [garden]);
        // Where the server can't tell, nothing shows.
        chat.apply(
            id,
            BackendEvent::Account(AccountEvent::MutualRooms {
                user: ann.into(),
                rooms: None,
            }),
            cx,
        );
        assert!(chat.mutual_rooms(ann).is_none());
    });
}

#[gpui::test]
fn downloads_show_until_the_file_is_saved(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let room = ConversationId("!room:example.org".into());
        let other = ConversationId("!other:example.org".into());
        let (id, _commands) = chat.add_offline_account(
            Protocol::Matrix,
            "@me:example.org",
            vec![listed(&room.0), listed(&other.0)],
            cx,
        );
        chat.open_conversation(room.clone(), cx);
        let path = dir.path().join("report.pdf.part");
        chat.save_media("1".into(), path.clone(), false);
        let progress = |conversation: &ConversationId, received| {
            BackendEvent::Media(MediaEvent::DownloadProgress {
                conversation: conversation.clone(),
                message_id: "1".into(),
                received,
                total: Some(1000),
            })
        };
        chat.apply(id.clone(), progress(&room, 250), cx);
        assert_eq!(chat.download("1"), Some((250, Some(1000))));
        // Another conversation's download is not this one's.
        chat.apply(id.clone(), progress(&other, 900), cx);
        assert_eq!(chat.download("1"), Some((250, Some(1000))));
        chat.apply(id.clone(), BackendEvent::Media(MediaEvent::Saved(path)), cx);
        assert_eq!(chat.download("1"), None);
    });
}

#[gpui::test]
fn link_previews_are_asked_for_and_can_wait_for_the_user(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let room = ConversationId("!room:example.org".into());
        let (id, commands) = chat.add_offline_account(
            Protocol::Matrix,
            "@me:example.org",
            vec![listed(&room.0)],
            cx,
        );
        chat.open_conversation(room.clone(), cx);
        while commands.try_recv().is_ok() {}
        let url = "https://example.org/page";
        chat.apply(
            id.clone(),
            BackendEvent::Timeline(TimelineEvent::TimelineReset {
                conversation: room.clone(),
                messages: vec![
                    Message::text("1", "@ann:example.org", format!("see {url}."), 1),
                    Message::text("2", "@ann:example.org", format!("again {url}"), 2),
                ],
            }),
            cx,
        );
        let asked: Vec<(String, bool)> = std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|c| match c {
                BackendCommand::Media(MediaCommand::FetchLinkPreview { url, asked, .. }) => Some((url, asked)),
                _ => None,
            })
            .collect();
        assert_eq!(asked, [(url.to_owned(), false)]);
        assert!(matches!(chat.link_preview(url), Some(LinkPreview::Loading)));
        chat.apply(
            id.clone(),
            BackendEvent::Media(MediaEvent::LinkPreview {
                conversation: room.clone(),
                url: url.into(),
                result: LinkPreviewResult::AskFirst,
            }),
            cx,
        );
        assert!(matches!(
            chat.link_preview(url),
            Some(LinkPreview::AskFirst)
        ));
        chat.show_link_preview(url.into());
        assert!(matches!(
            commands.try_recv(),
            Ok(BackendCommand::Media(MediaCommand::FetchLinkPreview { url: u, asked: true, .. })) if u == url
        ));
        assert!(matches!(chat.link_preview(url), Some(LinkPreview::Loading)));
    });
}

fn room(id: &str, change: impl FnOnce(&mut Conversation)) -> BackendEvent {
    let mut conversation = Conversation::new(id, id, caelum_core::ConversationKind::Group);
    change(&mut conversation);
    BackendEvent::Room(RoomEvent::ConversationUpserted(conversation))
}

#[gpui::test]
fn the_list_puts_favourites_first_and_low_priority_last_and_filters(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        chat.add_offline_account(
            Protocol::Matrix,
            "@me:example.org",
            vec![
                room("!low:x", |c| c.low_priority = true),
                room("!plain:x", |_| {}),
                room("!fav:x", |c| {
                    c.favourite = true;
                    c.tags = vec!["Work".into()];
                }),
                room("!unread:x", |c| c.marked_unread = true),
            ],
            cx,
        );
        let ids =
            |chat: &ChatState| -> Vec<String> { chat.listed().map(|c| c.id.0.clone()).collect() };
        let all = ids(chat);
        assert_eq!(all.first().map(String::as_str), Some("!fav:x"));
        assert_eq!(all.last().map(String::as_str), Some("!low:x"));
        assert_eq!(all.len(), 4);
        chat.set_list_filter(ListFilter::Unread, cx);
        assert_eq!(ids(chat), ["!unread:x"]);
        chat.set_list_filter(ListFilter::Tag("Work".into()), cx);
        assert_eq!(ids(chat), ["!fav:x"]);
        chat.set_list_filter(ListFilter::LowPriority, cx);
        assert_eq!(ids(chat), ["!low:x"]);
        assert_eq!(chat.tags(), ["Work"]);
    });
}

#[gpui::test]
fn opening_a_conversation_marked_unread_clears_the_mark(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let id = ConversationId("!r:x".into());
        let (account, commands) = chat.add_offline_account(
            Protocol::Matrix,
            "@me:example.org",
            vec![room(&id.0, |c| c.marked_unread = true)],
            cx,
        );
        chat.open_conversation(id.clone(), cx);
        let sent: Vec<BackendCommand> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(sent.iter().any(|c| matches!(
            c,
            BackendCommand::Conversation(ConversationCommand::SetMarkedUnread { conversation, unread: false }) if *conversation == id
        )));
        let listed = chat.account(&account).unwrap().conversations.get(&id).unwrap();
        assert!(!listed.marked_unread);
    });
}

#[gpui::test]
fn pins_directory_and_people_found_land_where_the_ui_reads_them(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    chat.update(cx, |chat, cx| {
        let id = ConversationId("!r:x".into());
        let (account, commands) = chat.add_offline_account(
            Protocol::Matrix,
            "@me:example.org",
            vec![room(&id.0, |_| {})],
            cx,
        );
        chat.open_conversation(id.clone(), cx);
        let mut pinned = Message::text("$p", "@a:x", "Pinned text", 0);
        pinned.event_id = Some("$p".into());
        chat.apply(
            account.clone(),
            BackendEvent::Room(RoomEvent::Pinned {
                conversation: id.clone(),
                messages: vec![pinned],
            }),
            cx,
        );
        assert_eq!(chat.open_pinned().len(), 1);

        while commands.try_recv().is_ok() {}
        chat.browse_directory(Some(" ".into()), "garden ".into(), cx);
        assert!(
            std::iter::from_fn(|| commands.try_recv().ok()).any(|command| matches!(
                command,
                BackendCommand::Room(RoomCommand::ListPublicRooms { server: None, query, more: false })
                    if query == "garden"
            ))
        );
        // It takes the place of the conversation, and gives it back.
        assert!(chat.page_open() && chat.active_conversation.is_none());
        let found = SpaceChild {
            id: ConversationId("!g:x".into()),
            name: "Garden".into(),
            members: 4,
            alias: Some("#garden:x".into()),
            ..Default::default()
        };
        chat.apply(
            account.clone(),
            BackendEvent::Room(RoomEvent::PublicRooms {
                server: None,
                query: "garden".into(),
                rooms: vec![found.clone()],
                more: true,
                error: None,
            }),
            cx,
        );
        let directory = chat.directory.as_ref().unwrap();
        assert_eq!(directory.rooms, [found]);
        assert!(directory.more && !directory.loading);
        // An answer to another search is not this one's.
        chat.apply(
            account.clone(),
            BackendEvent::Room(RoomEvent::PublicRooms {
                server: None,
                query: "other".into(),
                rooms: Vec::new(),
                more: false,
                error: None,
            }),
            cx,
        );
        assert_eq!(chat.directory.as_ref().unwrap().rooms.len(), 1);

        chat.search_users("a".into());
        assert!(commands.try_recv().is_err(), "one letter is too little");
        chat.search_users("ali".into());
        assert!(
            matches!(commands.try_recv(), Ok(BackendCommand::Account(AccountCommand::SearchUsers(q))) if q == "ali")
        );
        chat.apply(
            account.clone(),
            BackendEvent::Account(AccountEvent::UserMatches {
                query: "ali".into(),
                users: vec![Member::new("@alice:x", "Alice")],
                error: None,
            }),
            cx,
        );
        assert_eq!(chat.user_matches("ali").len(), 1);
        assert!(chat.user_matches("alic").is_empty());
        chat.search_users("ali".into());
        assert!(commands.try_recv().is_err(), "asked already");
    });
}

#[gpui::test]
fn a_camera_plugged_in_later_is_noticed(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    let there = std::sync::Arc::new(AtomicBool::new(false));
    let camera = there.clone();
    let check: crate::CameraCheck = std::sync::Arc::new(move || camera.load(Ordering::Relaxed));
    chat.update(cx, |chat, cx| chat.follow_camera(check, cx));
    cx.run_until_parked();
    assert!(!chat.read_with(cx, |chat, _| chat.can_scan_qr()));
    for plugged in [true, false] {
        there.store(plugged, Ordering::Relaxed);
        chat.update(cx, |chat, cx| chat.look_for_camera(cx));
        cx.run_until_parked();
        assert_eq!(chat.read_with(cx, |chat, _| chat.can_scan_qr()), plugged);
    }
}

/// Notes what it is asked for.
#[derive(Default)]
struct Bell(RefCell<Vec<String>>, RefCell<Option<crate::InCall>>);

impl crate::CallDevice for Bell {
    fn devices(&self) -> caelum_call::Devices {
        caelum_call::testing::devices(Default::default())
    }

    fn ring(&self, on: bool) {
        let mut told = self.0.borrow_mut();
        let now = if on { "ring" } else { "quiet" };
        if told.last().map(String::as_str) != Some(now) {
            told.push(now.into());
        }
    }

    fn in_call(&self, call: Option<crate::InCall>) {
        *self.1.borrow_mut() = call;
    }
}

#[gpui::test]
fn a_call_taken_on_a_locked_device_opens_no_chat(cx: &mut TestAppContext) {
    use caelum_core::{CallCommand, CallEvent, CallId, IncomingCall, Voucher};

    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    let bell = Rc::new(Bell::default());
    let juliet = ConversationId("juliet@example.net".into());
    chat.update(cx, |chat, cx| {
        let (id, commands) = chat.add_offline_account(
            Protocol::Xmpp,
            "me@example.net",
            vec![listed(&juliet.0)],
            cx,
        );
        chat.set_call_device(Some(bell.clone()));
        chat.set_window_active(false, cx);
        let call = CallId("a".into());
        let thread = Some(caelum_core::call_thread(&call));
        // The app only starts, so it does not ring here yet.
        chat.notification_taken(thread.clone(), cx);
        assert!(bell.1.borrow().is_none());
        let event = CallEvent::Incoming(IncomingCall {
            call: call.clone(),
            conversation: juliet.clone(),
            from: "Juliet".into(),
            video: false,
            group: false,
            replaces: None,
        });
        chat.apply(id.clone(), BackendEvent::Call(event), cx);
        let accepts = |c: BackendCommand| matches!(c, BackendCommand::Call(CallCommand::Accept(_)));
        assert!(std::iter::from_fn(|| commands.try_recv().ok()).any(accepts));
        assert!(chat.active_conversation.is_none(), "nobody unlocked it");
        let shown = || bell.1.borrow().clone().unwrap();
        assert!(!shown().muted && !shown().talks && shown().warning.is_none());

        chat.notification_muted(
            Some(caelum_core::call_thread(&CallId("b".into()))),
            true,
            cx,
        );
        assert!(!shown().muted, "another call");
        chat.notification_muted(thread.clone(), true, cx);
        assert!(shown().muted);
        let by = Voucher::Servers;
        let event = CallEvent::Vouched {
            call: call.clone(),
            by,
        };
        chat.apply(id.clone(), BackendEvent::Call(event), cx);
        assert!(shown().warning.is_some());
        chat.engine_says(&call, caelum_call::Event::Connected, cx);
        assert!(shown().talks);
        chat.notification_declined(thread, cx);
        assert!(bell.1.borrow().is_none());
    });
}

#[gpui::test]
fn calls_ring_are_answered_and_replace_each_other(cx: &mut TestAppContext) {
    use caelum_core::{CallCommand, CallEnd, CallEvent, CallId, IncomingCall};

    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    let bell = Rc::new(Bell::default());
    let told = Rc::new(RefCell::new(Vec::<String>::new()));
    let record = told.clone();
    cx.update(|cx| {
        cx.subscribe(&chat, move |_, event: &ChatEvent, _| match event {
            ChatEvent::Notify(_, n) => record
                .borrow_mut()
                .push(format!("{} {} {}", n.title, n.text, n.call)),
            ChatEvent::DismissNotification(..) => record.borrow_mut().push("gone".into()),
            _ => {}
        })
        .detach()
    });
    let juliet = ConversationId("juliet@example.net".into());
    chat.update(cx, |chat, cx| {
        let (id, commands) = chat.add_offline_account(
            Protocol::Xmpp,
            "me@example.net",
            vec![listed(&juliet.0)],
            cx,
        );
        let sent = || {
            let calls = std::iter::from_fn(|| commands.try_recv().ok());
            calls
                .filter_map(|c| match c {
                    BackendCommand::Call(c) => Some(c),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let call = |name: &str| CallId(name.into());
        let comes = |chat: &mut ChatState, name: &str, replaces: Option<&str>, cx: &mut _| {
            let event = CallEvent::Incoming(IncomingCall {
                call: call(name),
                conversation: juliet.clone(),
                from: "Juliet".into(),
                video: false,
                group: false,
                replaces: replaces.map(call),
            });
            chat.apply(id.clone(), BackendEvent::Call(event), cx);
        };
        chat.open_conversation(juliet.clone(), cx);
        assert!(!chat.can_call(&id, &juliet), "nothing to call with");
        chat.set_call_device(Some(bell.clone()));
        assert!(chat.can_call(&id, &juliet));

        // One that nobody answers.
        chat.set_window_active(false, cx);
        comes(chat, "a", None, cx);
        assert_eq!(chat.calls.ringing.len(), 1);
        assert_eq!(bell.0.borrow().last().unwrap(), "ring");
        let missed = CallEvent::Ended {
            call: call("a"),
            reason: CallEnd::Missed,
        };
        chat.apply(id.clone(), BackendEvent::Call(missed), cx);
        assert_eq!(bell.0.borrow().last().unwrap(), "quiet");
        assert!(chat.calls.ringing.is_empty());

        // One that the user takes.
        comes(chat, "b", None, cx);
        let filming = CallEvent::Sending {
            call: call("b"),
            sound: true,
            pictures: true,
            screen: false,
        };
        chat.apply(id.clone(), BackendEvent::Call(filming), cx);
        chat.answer_call(&call("b"), true, cx);
        assert_eq!(bell.0.borrow().last().unwrap(), "quiet");
        assert_eq!(
            sent(),
            [
                CallCommand::Accept(call("b")),
                CallCommand::SetSending {
                    call: call("b"),
                    sound: true,
                    pictures: false,
                    screen: false,
                }
            ],
            "the camera is not on yet"
        );
        assert_eq!(chat.in_call()[0].name, "juliet@example.net");
        assert!(chat.in_call()[0].pictures, "said while it rang");
        let vouched = CallEvent::Vouched {
            call: call("b"),
            by: caelum_core::Voucher::Servers,
        };
        chat.apply(id.clone(), BackendEvent::Call(vouched), cx);
        let current = chat.calls.current.as_ref().unwrap();
        assert_eq!(current.vouched, Some(caelum_core::Voucher::Servers));
        // Another shows, without a ring.
        comes(chat, "c", None, cx);
        assert_eq!(bell.0.borrow().last().unwrap(), "quiet");
        chat.decline_call(&call("c"), cx);
        chat.start_call(false, false, cx);
        assert_eq!(sent(), [CallCommand::Decline(call("c"))], "one at a time");
        chat.hang_up(cx);
        assert!(chat.calls.current.is_none());
        assert_eq!(sent().len(), 1);

        // Both call each other at once.
        chat.start_call(false, false, cx);
        let own = chat.calls.current.as_ref().unwrap().id.0.clone();
        chat.set_muted(true, cx);
        sent();
        comes(chat, "d", Some(&own), cx);
        assert_eq!(sent()[0], CallCommand::Accept(call("d")));
        assert!(chat.calls.ringing.is_empty());
        assert!(chat.calls.current.as_ref().unwrap().muted);
        let declined = CallEvent::Ended {
            call: call("d"),
            reason: CallEnd::Declined,
        };
        chat.apply(id.clone(), BackendEvent::Call(declined), cx);
        assert!(chat.calls.current.is_none());
        assert_eq!(
            chat.notice.as_deref(),
            Some("juliet@example.net declined the call.")
        );

        // Taken from a notification of before the app started.
        sent();
        let thread = Some(caelum_core::call_thread(&call("early")));
        chat.notification_answered(id.clone(), juliet.clone(), thread, cx);
        assert!(chat.calls.current.is_none());
        comes(chat, "early", None, cx);
        assert!(chat.calls.ringing.is_empty());
        assert!(sent().contains(&CallCommand::Accept(call("early"))));
        // Hung up from the notification of the call.
        let thread = Some(caelum_core::call_thread(&call("early")));
        chat.notification_declined(thread, cx);
        assert!(chat.calls.current.is_none());

        // Signing out ends all of it.
        comes(chat, "e", None, cx);
        chat.start_call(false, false, cx);
        chat.remove_account(&id, cx);
        assert!(chat.calls.current.is_none() && chat.calls.ringing.is_empty());
        assert_eq!(bell.0.borrow().last().unwrap(), "quiet");
    });
    cx.run_until_parked();
    assert_eq!(
        told.borrow()[..4],
        [
            "Juliet Voice call true",
            "gone",
            "juliet@example.net Missed call false",
            "Juliet Voice call true"
        ]
    );
}

#[gpui::test]
fn the_chosen_kind_of_call_is_started(cx: &mut TestAppContext) {
    use caelum_core::CallCommand;

    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    let ann = ConversationId("!ann:example.org".into());
    chat.update(cx, |chat, cx| {
        let known = vec![listed(&ann.0)];
        let (_, commands) =
            chat.add_offline_account(Protocol::Matrix, "@me:example.org", known, cx);
        chat.set_call_device(Some(Rc::new(Bell::default())));
        chat.open_conversation(ann, cx);
        for kind in [(false, false), (true, false), (false, true), (true, true)] {
            chat.start_call(kind.0, kind.1, cx);
            let started = std::iter::from_fn(|| commands.try_recv().ok()).find_map(|c| match c {
                BackendCommand::Call(CallCommand::Start { video, legacy, .. }) => {
                    Some((video, legacy))
                }
                _ => None,
            });
            assert_eq!(started, Some(kind));
            chat.hang_up(cx);
        }
    });
}

#[gpui::test]
fn a_group_call_is_joined_and_goes_on_alone(cx: &mut TestAppContext) {
    use caelum_core::{CallCommand, CallEvent, CallKey, CallMember};
    use calls::Phase;

    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    let friends = ConversationId("!friends:example.org".into());
    let ann = ConversationId("!ann:example.org".into());
    let member = |name: &str, own| CallMember {
        identities: vec![format!("hash of {name}"), name.to_owned()],
        address: format!("@{name}:example.org"),
        name: name.to_owned(),
        avatar: None,
        own,
    };
    let names = |chat: &ChatState| -> Vec<String> {
        chat.in_call().iter().map(|p| p.name.clone()).collect()
    };
    chat.update(cx, |chat, cx| {
        let group = BackendEvent::Room(RoomEvent::ConversationUpserted(
            caelum_core::Conversation::new(
                friends.0.clone(),
                "Friends",
                caelum_core::ConversationKind::Group,
            ),
        ));
        let (id, commands) = chat.add_offline_account(
            Protocol::Matrix,
            "@me:example.org",
            vec![group, listed(&ann.0)],
            cx,
        );
        chat.set_call_device(Some(Rc::new(Bell::default())));
        let ongoing = |names: &[&str]| CallEvent::Ongoing {
            conversation: friends.clone(),
            names: names.iter().map(|name| (*name).to_owned()).collect(),
        };
        let say = |chat: &mut ChatState, event, cx: &mut _| {
            chat.apply(id.clone(), BackendEvent::Call(event), cx);
        };
        say(chat, ongoing(&["ann"]), cx);
        chat.open_conversation(ann.clone(), cx);
        assert!(chat.ongoing_call().is_empty());
        chat.open_conversation(friends.clone(), cx);
        assert_eq!(chat.ongoing_call(), ["ann"]);

        // Joined, it is offered no more.
        chat.start_call(false, false, cx);
        assert!(chat.ongoing_call().is_empty());
        let call = std::iter::from_fn(|| commands.try_recv().ok())
            .find_map(|command| match command {
                BackendCommand::Call(CallCommand::Start { call, .. }) => Some(call),
                _ => None,
            })
            .expect("no call was started");
        let phase = |chat: &ChatState| chat.calls.current.as_ref().unwrap().phase;
        assert_eq!(phase(chat), Phase::Connecting);
        assert_eq!(names(chat), Vec::<String>::new());
        let members = |others: &[&str]| CallEvent::Members {
            call: call.clone(),
            members: std::iter::once(member("me", true))
                .chain(others.iter().map(|name| member(name, false)))
                .collect(),
        };
        say(chat, members(&["ann", "bo"]), cx);
        assert_eq!(names(chat), ["ann", "bo"]);
        let key = CallKey {
            identity: "me".into(),
            own: true,
            index: 0,
            key: vec![1; 32],
        };
        let call_id = call.clone();
        say(chat, CallEvent::Key { call: call_id, key }, cx);
        chat.engine_says(&call, caelum_call::Event::Connected, cx);
        assert_eq!(phase(chat), Phase::On);
        // The others leave, and the call is still there for who comes.
        say(chat, members(&[]), cx);
        assert_eq!(phase(chat), Phase::On);
        assert_eq!(names(chat), Vec::<String>::new());
        chat.hang_up(cx);
        assert_eq!(chat.ongoing_call(), ["ann"]);
        say(chat, ongoing(&[]), cx);
        assert!(chat.ongoing_call().is_empty());

        // Between two it only starts once the other one is there.
        chat.open_conversation(ann.clone(), cx);
        chat.start_call(false, false, cx);
        let call = chat.calls.current.as_ref().unwrap().id.clone();
        say(
            chat,
            CallEvent::Members {
                call: call.clone(),
                members: vec![member("me", true)],
            },
            cx,
        );
        let key = CallKey {
            identity: "me".into(),
            own: true,
            index: 0,
            key: vec![1; 32],
        };
        let call_id = call.clone();
        say(chat, CallEvent::Key { call: call_id, key }, cx);
        say(chat, CallEvent::Ringing(call.clone()), cx);
        chat.engine_says(&call, caelum_call::Event::Connected, cx);
        assert_eq!(phase(chat), Phase::Ringing);
        assert_eq!(names(chat), [ann.0.as_str()]);
        let members = vec![member("me", true), member("ann", false)];
        let call = call.clone();
        say(chat, CallEvent::Members { call, members }, cx);
        assert_eq!(phase(chat), Phase::On);
        assert_eq!(names(chat), ["ann"]);
        chat.hang_up(cx);
    });
}

/// Two accounts whose server is this test: what one says about a call, the
/// other hears.
#[gpui::test]
async fn two_people_talk_and_see_each_other(cx: &mut TestAppContext) {
    use caelum_core::{CallCommand, CallEnd, CallEvent, IncomingCall};
    use calls::{Phase, Shows};

    // The connection is a real one, on this machine.
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let mut sides = Vec::new();
    for (n, other) in ["bo@example.net", "ann@example.net"].iter().enumerate() {
        let storage = Storage::new(dir.path().join(n.to_string()), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        let (id, commands) = chat.update(cx, |chat, cx| {
            chat.set_call_device(Some(Rc::new(Bell::default())));
            let listed = vec![listed(other)];
            let account = chat.add_offline_account(Protocol::Xmpp, "me@example.net", listed, cx);
            chat.active_account = Some(account.0.clone());
            chat.open_conversation(ConversationId((*other).into()), cx);
            account
        });
        sides.push((chat, id, commands));
    }
    let beside = std::cell::Cell::new(false);
    let deliver = |cx: &mut TestAppContext| {
        for side in 0..2 {
            while let Ok(command) = sides[side].2.try_recv() {
                let BackendCommand::Call(command) = command else {
                    continue;
                };
                let connect = |call| CallEvent::Connect {
                    call,
                    servers: Vec::new(),
                };
                let (here, there) = match command {
                    CallCommand::Start { .. } => panic!("a second call"),
                    CallCommand::Accept(call) => (Some(connect(call)), None),
                    CallCommand::Describe { call, description } => {
                        (None, Some(CallEvent::Described { call, description }))
                    }
                    CallCommand::Candidates {
                        call, candidates, ..
                    } => (None, Some(CallEvent::Candidates { call, candidates })),
                    CallCommand::SetSending {
                        call,
                        sound,
                        pictures,
                        screen,
                    } => (
                        None,
                        Some(CallEvent::Sending {
                            call,
                            sound,
                            pictures: pictures || (screen && !beside.get()),
                            screen: screen && beside.get(),
                        }),
                    ),
                    CallCommand::HangUp { call, .. } | CallCommand::Decline(call) => (
                        None,
                        Some(CallEvent::Ended {
                            call,
                            reason: CallEnd::HungUp,
                        }),
                    ),
                };
                for (at, event) in [(side, here), (1 - side, there)] {
                    let Some(event) = event else { continue };
                    let (chat, id, _) = &sides[at];
                    chat.update(cx, |chat, cx| {
                        chat.apply(id.clone(), BackendEvent::Call(event), cx)
                    });
                }
            }
        }
    };
    let until = |what: &str, cx: &mut TestAppContext, done: &dyn Fn(&[&ChatState]) -> bool| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            cx.run_until_parked();
            deliver(cx);
            let ready = cx.read(|cx| done(&[sides[0].0.read(cx), sides[1].0.read(cx)]));
            if ready {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "no {what}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };
    let phase = |chat: &ChatState| chat.calls.current.as_ref().map(|c| c.phase);

    // Bo answers before the offer comes, which backends wait for.
    sides[0]
        .0
        .update(cx, |chat, cx| chat.start_call(false, false, cx));
    let call = std::iter::from_fn(|| sides[0].2.try_recv().ok())
        .find_map(|command| match command {
            BackendCommand::Call(CallCommand::Start { call, .. }) => Some(call),
            _ => None,
        })
        .expect("no call was started");
    let (ann, bo) = (&sides[0], &sides[1]);
    let say = |side: &(gpui::Entity<ChatState>, AccountId, _), event, cx: &mut TestAppContext| {
        let _: &async_channel::Receiver<BackendCommand> = &side.2;
        side.0.update(cx, |chat, cx| {
            chat.apply(side.1.clone(), BackendEvent::Call(event), cx)
        });
    };
    let incoming = CallEvent::Incoming(IncomingCall {
        call: call.clone(),
        conversation: ConversationId("ann@example.net".into()),
        from: "Ann".into(),
        video: false,
        group: false,
        replaces: None,
    });
    let connect = CallEvent::Connect {
        call: call.clone(),
        servers: Vec::new(),
    };
    say(bo, incoming, cx);
    say(ann, connect, cx);
    bo.0.update(cx, |chat, cx| chat.answer_call(&call, false, cx));
    until("connection", cx, &|chats| {
        chats.iter().all(|chat| phase(chat) == Some(Phase::On))
    });
    until("voice", cx, &|chats| {
        chats.iter().all(|chat| chat.in_call()[0].level > 0.05)
    });

    bo.0.update(cx, |chat, cx| {
        chat.set_camera(true, cx);
        chat.set_muted(true, cx);
    });
    until("picture", cx, &|chats| {
        let bo = &chats[0].in_call()[0];
        let picture = bo.view.as_ref().and_then(|view| view.take());
        bo.pictures && bo.muted && picture.is_some_and(|p| p.width > 0)
    });
    cx.read(|cx| {
        let chat = bo.0.read(cx);
        let own = chat.calls.current.as_ref().unwrap();
        assert_eq!(own.camera, Shows::On);
        assert!(own.own_view().is_some());
    });

    // Their screen, which is blue, shows instead for as long as they share it.
    bo.0.update(cx, |chat, cx| chat.set_screen(true, cx));
    let shows = |chat: &ChatState| {
        let own = chat.calls.current.as_ref().unwrap();
        (own.screen, own.camera)
    };
    until("screen", cx, &|chats| {
        let bo = &chats[0].in_call()[0];
        let picture = bo.view.as_ref().and_then(|view| view.take());
        let blue = picture.is_some_and(|p| p.bgra[0] > 150 && p.bgra[2] < 100);
        blue && bo.pictures && shows(chats[1]) == (Shows::On, Shows::Off)
    });
    bo.0.update(cx, |chat, cx| chat.set_screen(false, cx));
    until("camera again", cx, &|chats| {
        shows(chats[1]) == (Shows::Off, Shows::On) && chats[0].in_call()[0].pictures
    });

    // Once it is known that Ann's side takes both, both show, and what the
    // screen plays is heard though Bo is muted.
    beside.set(true);
    say(bo, CallEvent::TakesScreen(call.clone()), cx);
    bo.0.update(cx, |chat, cx| chat.set_screen(true, cx));
    let screen = std::cell::Cell::new(false);
    until("screen beside the camera", cx, &|chats| {
        let bo = &chats[0].in_call()[0];
        let picture = bo.screen.as_ref().and_then(|view| view.take());
        let blue = picture.is_some_and(|p| p.bgra[0] > 150 && p.bgra[2] < 100);
        screen.set(screen.get() || blue);
        let both = shows(chats[1]) == (Shows::On, Shows::On);
        screen.get() && bo.pictures && !bo.muted && both && bo.level > 0.05
    });
    bo.0.update(cx, |chat, cx| chat.set_screen(false, cx));
    until("camera alone", cx, &|chats| {
        let bo = &chats[0].in_call()[0];
        bo.pictures && bo.screen.is_none() && bo.muted
    });
    ann.0.update(cx, |chat, cx| chat.hang_up(cx));
    until("end", cx, &|chats| {
        chats.iter().all(|chat| chat.calls.current.is_none())
    });
}

#[gpui::test]
fn the_chosen_theme_outlasts_the_systems_and_a_restart(cx: &mut TestAppContext) {
    use crate::theme::ThemeChoice;
    use gpui::WindowAppearance;
    cx.update(gpui_base::init);
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let dark =
        |cx: &mut TestAppContext| cx.update(|cx| crate::theme::Palette::get(cx).background.l < 0.5);
    let system = |cx: &mut TestAppContext, appearance| {
        cx.update(|cx| crate::set_appearance(appearance, cx));
    };
    let chat = cx.new(|cx| ChatState::new(storage.clone(), cx));
    system(cx, WindowAppearance::Dark);
    assert!(dark(cx));
    chat.update(cx, |chat, cx| chat.set_theme(ThemeChoice::Light, cx));
    assert!(!dark(cx));
    system(cx, WindowAppearance::Dark);
    assert!(!dark(cx), "the system no longer decides");

    // As in a new process, which knows only what was saved.
    cx.update(|cx| crate::theme::choose(ThemeChoice::System, cx));
    assert!(dark(cx));
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    assert_eq!(
        chat.read_with(cx, |chat, _| chat.theme()),
        ThemeChoice::Light
    );
    assert!(!dark(cx));
    chat.update(cx, |chat, cx| chat.set_theme(ThemeChoice::System, cx));
    assert!(dark(cx));
}
