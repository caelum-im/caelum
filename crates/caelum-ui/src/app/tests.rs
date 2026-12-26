// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The main window as a whole, driven through a test window.

use std::rc::Rc;

use super::conversation::typing_line;
use super::navigation::BackTarget;
use super::open::SideTab;
use super::room_settings::RoomPage;
use super::spaces::SpaceChange;
use super::*;
use caelum_core::MessageState;
use caelum_core::{
    AccountId, Attachment, AttachmentKind, BackendCommand, BackendEvent, Conversation,
    ConversationCommand, ConversationId, ConversationKind, JoinRule, Location, MediaCommand,
    MediaEvent, Message, MessageCommand, PackChange, Protocol, RoomCommand, RoomEvent, RoomPreview,
    SettingsField, SettingsForm, SettingsInput, SettingsOption, Space, SpaceChild, Storage,
    ThreadCommand, TimelineEvent,
};
use gpui::{AppContext as _, Focusable as _, TestAppContext, VisualTestContext};

#[gpui::test]
fn system_back_unwinds_one_layer_at_a_time(cx: &mut TestAppContext) {
    cx.update(gpui_base::init);
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    let (press, requested) = async_channel::unbounded();
    let (enabled, changes) = async_channel::unbounded();
    let hooks = PlatformHooks {
        back: Some(crate::BackHooks {
            requested,
            set_enabled: Rc::new(move |on| enabled.try_send(on).unwrap()),
        }),
        ..Default::default()
    };
    let mut view = None;
    let window = cx.add_window(|window, cx| {
        let app = cx.new(|cx| CaelumApp::new(chat.clone(), hooks, window, cx));
        view = Some(app.clone());
        gpui_base::Root::new(app, window, cx)
    });
    let app = view.unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    let draw = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    };
    let back = |cx: &mut VisualTestContext| {
        press.try_send(()).unwrap();
        draw(cx);
    };
    draw(&mut cx);
    assert!(changes.is_empty(), "initial sign-in is a root screen");

    let room = Conversation::new("!room:example.org", "Room", ConversationKind::Group);
    let id = room.id.clone();
    chat.update(&mut cx, |chat, cx| {
        chat.add_demo_account(
            Protocol::Matrix,
            "@me:example.org",
            vec![BackendEvent::Room(RoomEvent::ConversationUpserted(room))],
            cx,
        );
    });
    draw(&mut cx);
    assert!(changes.is_empty(), "the conversation list is a root screen");
    app.update_in(&mut cx, |app, window, cx| {
        app.open_conversation(id.clone(), cx);
        app.open_thread("$root".into(), window, cx);
        app.open.panel = Some(Panel::Notify);
    });
    draw(&mut cx);
    assert!(changes.try_recv().unwrap());
    back(&mut cx);
    assert!(!app.read_with(&cx, |app, _| app.open.shows(Panel::Notify)));
    assert!(chat.read_with(&cx, |chat, _| chat.thread.is_some()));
    back(&mut cx);
    chat.read_with(&cx, |chat, _| {
        assert!(chat.thread.is_none());
        assert_eq!(chat.active_conversation.as_ref(), Some(&id));
    });
    chat.update(&mut cx, |chat, cx| chat.list_threads(false, cx));
    back(&mut cx);
    chat.read_with(&cx, |chat, _| {
        assert!(chat.thread_list.is_none());
        assert_eq!(chat.active_conversation.as_ref(), Some(&id));
    });
    assert!(changes.is_empty(), "Back stays enabled inside the chat");
    back(&mut cx);
    assert!(chat.read_with(&cx, |chat, _| chat.active_conversation.is_none()));
    assert!(!changes.try_recv().unwrap());

    app.update_in(&mut cx, |app, window, cx| {
        app.start_adding_account(window, cx)
    });
    draw(&mut cx);
    assert!(changes.try_recv().unwrap());
    back(&mut cx);
    assert!(!app.read_with(&cx, |app, _| app.adding_account));
    assert!(!changes.try_recv().unwrap());

    app.update_in(&mut cx, |app, window, cx| {
        let account = chat.read(cx).active_account.clone().unwrap();
        app.security
            .update(cx, |panel, cx| panel.open(&account, window, cx));
    });
    draw(&mut cx);
    assert!(changes.try_recv().unwrap());
    back(&mut cx);
    assert!(!changes.try_recv().unwrap());

    chat.update(&mut cx, |chat, cx| {
        chat.accounts[0].recovery = crate::state::RecoveryTask::NewKey("test key".into());
        cx.notify();
    });
    draw(&mut cx);
    assert!(changes.try_recv().unwrap());
    back(&mut cx);
    assert!(chat.read_with(&cx, |chat, _| matches!(
        chat.accounts[0].recovery,
        crate::state::RecoveryTask::NewKey(_)
    )));
    assert!(changes.is_empty());
}

#[gpui::test]
fn each_conversation_keeps_its_own_draft(cx: &mut TestAppContext) {
    cx.update(gpui_base::init);
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    let mut view = None;
    let window = cx.add_window(|window, cx| {
        let app = cx.new(|cx| CaelumApp::new(chat.clone(), PlatformHooks::default(), window, cx));
        view = Some(app.clone());
        gpui_base::Root::new(app, window, cx)
    });
    let app = view.unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    let ana = Conversation::new("ana@example.net", "Ana", ConversationKind::Direct);
    let bo = Conversation::new("bo@example.net", "Bo", ConversationKind::Direct);
    let (a, b) = (ana.id.clone(), bo.id.clone());
    chat.update(&mut cx, |chat, cx| {
        chat.add_demo_account(
            Protocol::Xmpp,
            "me@example.net",
            vec![
                BackendEvent::Room(RoomEvent::ConversationUpserted(ana)),
                BackendEvent::Room(RoomEvent::ConversationUpserted(bo)),
            ],
            cx,
        );
    });
    let write = |cx: &mut VisualTestContext, text: &str| {
        app.update_in(cx, |app, window, cx| {
            app.composer
                .update(cx, |s, cx| s.set_value(text.to_owned(), window, cx))
        });
    };
    let open = |cx: &mut VisualTestContext, id: &caelum_core::ConversationId| {
        app.update(cx, |app, cx| app.open_conversation(id.clone(), cx));
        cx.run_until_parked();
    };
    let written = |cx: &mut VisualTestContext| {
        app.read_with(cx, |app, cx| app.composer.read(cx).value().to_string())
    };

    open(&mut cx, &a);
    write(&mut cx, "for Ana");
    open(&mut cx, &b);
    assert_eq!(
        written(&mut cx),
        "",
        "Ana's text does not follow into Bo's chat"
    );
    write(&mut cx, "for Bo");
    open(&mut cx, &a);
    assert_eq!(written(&mut cx), "for Ana");

    // Editing a message borrows the composer; leaving keeps the draft
    // from before the edit, not the edited text.
    let mut own = Message::text("m1", "me@example.net", "sent earlier", 1);
    own.own = true;
    app.update_in(&mut cx, |app, window, cx| {
        app.start_editing(&own, window, cx)
    });
    assert_eq!(written(&mut cx), "sent earlier");
    open(&mut cx, &b);
    assert_eq!(written(&mut cx), "for Bo");
    open(&mut cx, &a);
    assert_eq!(written(&mut cx), "for Ana");

    // Drafts outlive the app.
    chat.read_with(&cx, |chat, _| {
        let account = chat.active_account.clone().unwrap();
        let reloaded = crate::drafts::Drafts::load(dir.path().join("drafts.json"));
        assert_eq!(reloaded.get(&(account, b.clone(), None)), Some("for Bo"));
    });
}

#[test]
fn typing_line_names_up_to_three() {
    let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(typing_line(&[]), None);
    assert_eq!(typing_line(&names(&["Ana"])).unwrap(), "Ana is typing…");
    assert_eq!(
        typing_line(&names(&["Ana", "Kofi"])).unwrap(),
        "Ana and Kofi are typing…"
    );
    assert_eq!(
        typing_line(&names(&["A", "B", "C", "D"])).unwrap(),
        "Several people are typing…"
    );
}

/// A player whose sound, of 4 seconds, moves only when told.
#[derive(Default)]
struct DummyAudio(std::cell::Cell<Option<crate::PlaybackStatus>>);

impl DummyAudio {
    fn change(&self, change: impl FnOnce(&mut crate::PlaybackStatus)) {
        let mut status = self.0.get();
        status.as_mut().map(change);
        self.0.set(status);
    }
}

impl crate::AudioDevice for DummyAudio {
    fn play(&self, _: &std::path::Path) -> Result<(), String> {
        self.0.set(Some(crate::PlaybackStatus {
            position_ms: 0,
            duration_ms: Some(4000),
            playing: true,
            finished: false,
        }));
        Ok(())
    }
    fn pause(&self) {
        self.change(|s| s.playing = false);
    }
    fn resume(&self) {
        self.change(|s| s.playing = true);
    }
    fn stop(&self) {
        self.0.set(None);
    }
    fn seek(&self, ms: u64) {
        self.change(|s| s.position_ms = ms);
    }
    fn status(&self) -> Option<crate::PlaybackStatus> {
        self.0.get()
    }
    fn recording_extension(&self) -> String {
        "ogg".into()
    }
    fn start_recording(&self, _: &std::path::Path) -> crate::AudioTask<()> {
        Box::pin(std::future::ready(Ok(())))
    }
    fn level(&self) -> f32 {
        0.7
    }
    fn finish_recording(&self) -> crate::AudioTask<u64> {
        Box::pin(std::future::ready(Ok(2400)))
    }
    fn cancel_recording(&self) {}
}

/// A player whose video, 16 × 8 for 4 seconds, moves only when told.
#[derive(Default)]
struct DummyVideo {
    /// What it was asked to do.
    asked: std::cell::RefCell<Vec<String>>,
    state: std::cell::RefCell<Option<crate::VideoStatus>>,
    new_frame: std::cell::Cell<bool>,
}

impl DummyVideo {
    fn ask(&self, what: impl Into<String>, change: impl FnOnce(&mut crate::VideoStatus)) {
        self.asked.borrow_mut().push(what.into());
        change(self.state.borrow_mut().as_mut().unwrap());
    }

    fn asked(&self) -> Vec<String> {
        self.asked.take()
    }
}

struct DummyDevice {
    video: Rc<DummyVideo>,
    early: bool,
}

impl crate::VideoDevice for DummyDevice {
    fn open(
        &self,
        path: &std::path::Path,
        mime: &str,
    ) -> Result<Rc<dyn crate::VideoPlayer>, String> {
        assert!(path.is_file());
        Ok(self.start(format!("open {mime}")))
    }

    fn plays_early(&self) -> bool {
        self.early
    }

    fn open_arriving(
        &self,
        _: std::sync::Arc<caelum_core::Arriving>,
        mime: &str,
    ) -> Result<Rc<dyn crate::VideoPlayer>, String> {
        Ok(self.start(format!("open early {mime}")))
    }
}

impl DummyDevice {
    fn start(&self, how: String) -> Rc<DummyVideo> {
        self.video.state.replace(Some(crate::VideoStatus {
            playback: crate::PlaybackStatus {
                position_ms: 0,
                duration_ms: Some(4000),
                playing: true,
                finished: false,
            },
            loading: false,
            muted: false,
            size: Some((16, 8)),
            error: None,
        }));
        self.video.new_frame.set(true);
        self.video.ask(how, |_| {});
        self.video.clone()
    }
}

impl crate::VideoPlayer for DummyVideo {
    fn play(&self) {
        self.ask("play", |s| s.playback.playing = true);
    }
    fn pause(&self) {
        self.ask("pause", |s| s.playback.playing = false);
    }
    fn seek(&self, ms: u64) {
        self.ask(format!("seek {ms}"), |s| s.playback.position_ms = ms);
    }
    fn set_muted(&self, muted: bool) {
        self.ask(format!("mute {muted}"), |s| s.muted = muted);
    }
    fn status(&self) -> crate::VideoStatus {
        self.state.borrow().clone().unwrap()
    }
    fn frame(&self, _: (u32, u32)) -> Option<crate::VideoFrame> {
        self.new_frame.take().then(|| crate::VideoFrame {
            width: 16,
            height: 8,
            bgra: vec![255; 16 * 8 * 4],
        })
    }
}

#[allow(clippy::type_complexity)]
fn chat_fixture(
    cx: &mut TestAppContext,
) -> (
    VisualTestContext,
    Entity<CaelumApp>,
    Entity<ChatState>,
    async_channel::Receiver<BackendCommand>,
    tempfile::TempDir,
    AccountId,
) {
    cx.update(gpui_base::init);
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    let mut view = None;
    let window = cx.add_window(|window, cx| {
        let app = cx.new(|cx| {
            CaelumApp::new(
                chat.clone(),
                PlatformHooks {
                    audio: Some(Rc::new(DummyAudio::default())),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        view = Some(app.clone());
        gpui_base::Root::new(app, window, cx)
    });
    let app = view.unwrap();
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    let (id, rx) = chat.update(&mut vcx, |chat, cx| {
        chat.add_offline_account(
            Protocol::Matrix,
            "@me:example.org",
            vec![
                BackendEvent::Room(RoomEvent::ConversationUpserted(Conversation::new(
                    "!a:example.org",
                    "A",
                    ConversationKind::Group,
                ))),
                BackendEvent::Room(RoomEvent::ConversationUpserted(Conversation::new(
                    "!b:example.org",
                    "B",
                    ConversationKind::Group,
                ))),
            ],
            cx,
        )
    });
    app.update(&mut vcx, |app, cx| {
        app.open_conversation(ConversationId("!a:example.org".into()), cx)
    });
    vcx.run_until_parked();
    while rx.try_recv().is_ok() {}
    (vcx, app, chat, rx, dir, id)
}

fn photo() -> Message {
    let mut m = Message::text("42", "@bo:example.org", "", 100);
    m.attachment = Some(Attachment {
        kind: AttachmentKind::Image,
        name: "photo.jpg".into(),
        mime: Some("image/jpeg".into()),
        ..Default::default()
    });
    m
}

/// A voice message goes on in another conversation, under a bar that leads
/// back to it, even though Matrix numbers its messages anew by then.
#[gpui::test]
fn audio_goes_on_in_another_conversation(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let voice = |number: &str| {
        let mut m = Message::text(number, "@bo:example.org", "", 100);
        m.event_id = Some("$voice".into());
        m.sender_name = "Bo".into();
        m.attachment = Some(Attachment {
            kind: AttachmentKind::Audio,
            name: "voice.ogg".into(),
            mime: Some("audio/ogg".into()),
            voice: true,
            ..Default::default()
        });
        m
    };
    let load = |cx: &mut VisualTestContext, messages: Vec<Message>| {
        chat.update(cx, |chat, cx| {
            let conversation = ConversationId("!a:example.org".into());
            let reset = TimelineEvent::TimelineReset {
                conversation: conversation.clone(),
                messages,
            };
            let page = TimelineEvent::HistoryPageFinished {
                conversation,
                thread: None,
                error: None,
            };
            for event in [reset, page] {
                chat.apply_test_event(id.clone(), BackendEvent::Timeline(event), cx);
            }
        });
        cx.run_until_parked();
    };
    let audio = app.read_with(&cx, |app, _| app.hooks.audio.clone().unwrap());
    load(&mut cx, vec![voice("1")]);
    app.update(&mut cx, |app, cx| app.toggle_play(&voice("1"), cx));
    // The download ends once the conversation is no longer open.
    let other = ConversationId("!b:example.org".into());
    app.update(&mut cx, |app, cx| app.open_conversation(other, cx));
    cx.run_until_parked();
    let path = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|command| match command {
            BackendCommand::Media(MediaCommand::SaveMedia { path, .. }) => Some(path),
            _ => None,
        })
        .unwrap();
    std::fs::write(&path, b"sound").unwrap();
    chat.update(&mut cx, |chat, cx| {
        chat.apply_test_event(id.clone(), BackendEvent::Media(MediaEvent::Saved(path)), cx)
    });
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    let playing = || audio.status().is_some_and(|s| s.playing);
    assert!(playing());

    let bar =
        |cx: &VisualTestContext| app.read_with(cx, |app, cx| app.playing_elsewhere(cx).is_some());
    assert!(bar(&cx));
    app.update(&mut cx, |app, cx| app.toggle_playing(cx));
    assert!(!playing() && audio.status().is_some());
    app.update(&mut cx, |app, cx| app.toggle_playing(cx));
    assert!(playing());

    app.update_in(&mut cx, |app, window, cx| app.show_playing(window, cx));
    cx.run_until_parked();
    load(&mut cx, vec![voice("7")]);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.open.jumped.as_deref(), Some("7"));
    });
    assert!(!bar(&cx));
    // The message's own button is the one that steers it.
    app.update(&mut cx, |app, cx| app.toggle_play(&voice("7"), cx));
    assert!(!playing() && audio.status().is_some());

    let other = ConversationId("!b:example.org".into());
    app.update(&mut cx, |app, cx| app.open_conversation(other, cx));
    cx.run_until_parked();
    assert!(bar(&cx));
    app.update(&mut cx, |app, cx| app.stop_audio(cx));
    assert!(audio.status().is_none() && !bar(&cx));
}

#[gpui::test]
fn failed_download_preserves_existing_file(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, dir, id) = chat_fixture(cx);
    let p = dir.path().join("photo.jpg");
    std::fs::write(&p, b"original").unwrap();
    app.update(&mut cx, |app, cx| app.save(&photo(), cx));
    cx.simulate_new_path_selection(|_| Some(p.clone()));
    cx.run_until_parked();
    let mut failed = false;
    while let Ok(cmd) = rx.try_recv() {
        if let BackendCommand::Media(MediaCommand::SaveMedia { path, .. }) = cmd {
            assert_eq!(path, p);
            failed = true;
            chat.update(&mut cx, |chat, cx| {
                chat.apply_test_event(
                    id.clone(),
                    BackendEvent::Media(MediaEvent::SaveFailed {
                        path,
                        error: "download failed".into(),
                    }),
                    cx,
                )
            });
        }
    }
    cx.run_until_parked();
    assert!(failed);
    assert_eq!(
        std::fs::read(&p).ok().as_deref(),
        Some(b"original".as_slice()),
        "original file should survive download failure"
    );
}

#[gpui::test]
fn changing_conversation_cancels_pending_file_picker(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, dir, id) = chat_fixture(cx);
    app.update(&mut cx, |app, cx| app.attach(cx));
    assert!(cx.did_prompt_for_paths());
    chat.update(&mut cx, |chat, cx| {
        chat.notification_opened(id, ConversationId("!b:example.org".into()), None, cx)
    });
    cx.run_until_parked();
    cx.simulate_path_prompt_response(|_| Some(vec![dir.path().join("photo.jpg")]));
    cx.run_until_parked();
    assert!(
        !std::iter::from_fn(|| rx.try_recv().ok()).any(|cmd| matches!(
            cmd,
            BackendCommand::Message(MessageCommand::SendFile { .. })
        ))
    );
}

#[gpui::test]
fn changing_threads_cancels_pending_save_as(cx: &mut TestAppContext) {
    let (mut cx, app, _chat, rx, dir, _id) = chat_fixture(cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.open_thread("$one".into(), window, cx);
        app.save(&photo(), cx);
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.open_thread("$two".into(), window, cx);
    });
    cx.simulate_new_path_selection(|_| Some(dir.path().join("photo.jpg")));
    cx.run_until_parked();
    assert!(
        !std::iter::from_fn(|| rx.try_recv().ok())
            .any(|cmd| matches!(cmd, BackendCommand::Media(MediaCommand::SaveMedia { .. })))
    );
}

#[gpui::test]
fn leaving_thread_cancels_recording(cx: &mut TestAppContext) {
    let (mut cx, app, _chat, rx, _dir, _id) = chat_fixture(cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.open_thread("$one".into(), window, cx)
    });
    app.update(&mut cx, |app, cx| app.start_recording(cx));
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(2));
    assert!(app.read_with(&cx, |app, _| app.media.recording()));
    app.update_in(&mut cx, |app, window, cx| app.back(window, cx));
    cx.executor().advance_clock(Duration::from_secs(1));
    assert!(!app.read_with(&cx, |app, _| app.media.recording()));
    assert!(
        !std::iter::from_fn(|| rx.try_recv().ok()).any(|cmd| matches!(
            cmd,
            BackendCommand::Message(MessageCommand::SendVoice { .. })
        ))
    );
}

#[gpui::test]
fn a_recording_goes_where_it_was_made(cx: &mut TestAppContext) {
    let (mut cx, app, _chat, rx, _dir, _id) = chat_fixture(cx);
    let room = app.read_with(&cx, |app, cx| {
        app.chat.read(cx).active_conversation.clone().unwrap()
    });
    app.update(&mut cx, |app, cx| {
        app.start_recording(cx);
        // The microphone is not open yet.
        app.send_recording(cx);
        assert!(app.media.recording());
    });
    cx.run_until_parked();
    app.update(&mut cx, |app, cx| {
        app.send_recording(cx);
        // Its file may take until after the user went elsewhere.
        app.open_conversation(ConversationId("!b:example.org".into()), cx);
    });
    cx.run_until_parked();
    let sent = std::iter::from_fn(|| rx.try_recv().ok()).find_map(|cmd| match cmd {
        BackendCommand::Message(MessageCommand::SendVoice {
            conversation,
            duration_ms,
            ..
        }) => Some((conversation, duration_ms)),
        _ => None,
    });
    assert_eq!(sent, Some((room, 2400)));
}

#[gpui::test]
fn reopening_room_restarts_history_pagination(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let room = ConversationId("!a:example.org".into());
    let page = |start| {
        BackendEvent::Timeline(TimelineEvent::TimelineReset {
            conversation: room.clone(),
            messages: (start..60)
                .map(|n| Message::text(n.to_string(), "@bo:example.org", "text", n))
                .collect(),
        })
    };
    chat.update(&mut cx, |chat, cx| {
        chat.apply_test_event(id.clone(), page(0), cx);
        chat.apply_test_event(
            id.clone(),
            BackendEvent::Timeline(TimelineEvent::HistoryExhausted(room.clone())),
            cx,
        );
    });
    app.update(&mut cx, |app, cx| {
        app.open_conversation(ConversationId("!b:example.org".into()), cx)
    });
    while rx.try_recv().is_ok() {}
    app.update(&mut cx, |app, cx| app.open_conversation(room.clone(), cx));
    chat.update(&mut cx, |chat, cx| {
        chat.apply_test_event(id, page(40), cx);
        chat.load_older(cx);
        assert_eq!(chat.active_timeline().unwrap().len(), 20);
    });
    let mut loaded = false;
    while let Ok(cmd) = rx.try_recv() {
        if matches!(cmd, BackendCommand::Conversation(ConversationCommand::LoadOlder(ref r)) if r == &room)
        {
            loaded = true
        }
    }
    assert!(
        loaded,
        "reopening room with shorter timeline prevented automatic and manual pagination"
    );
}

#[gpui::test]
fn reselecting_room_preserves_edit(cx: &mut TestAppContext) {
    let (mut cx, app, _chat, rx, _dir, _id) = chat_fixture(cx);
    let mut m = Message::text("m1", "@me:example.org", "sent earlier", 1);
    m.own = true;
    app.update_in(&mut cx, |app, window, cx| {
        app.set_composer("saved draft".into(), window, cx);
        app.start_editing(&m, window, cx);
        app.set_composer("edited".into(), window, cx);
    });
    app.update(&mut cx, |app, cx| {
        app.open_conversation(ConversationId("!a:example.org".into()), cx)
    });
    cx.run_until_parked();
    app.update_in(&mut cx, |app, window, cx| app.send(window, cx));
    assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(|cmd| {
        matches!(cmd, BackendCommand::Message(MessageCommand::EditMessage { message_id, body, .. })
            if message_id == "m1" && body == "edited")
    }));
}

#[gpui::test]
fn logging_out_discards_unsaved_draft(cx: &mut TestAppContext) {
    let (mut cx, app, chat, _rx, dir, id) = chat_fixture(cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.set_composer("unsubmitted".into(), window, cx)
    });
    chat.update(&mut cx, |chat, cx| {
        chat.apply_test_event(id.clone(), BackendEvent::LoggedOut, cx);
        cx.notify();
    });
    cx.run_until_parked();
    let reloaded = crate::drafts::Drafts::load(dir.path().join("drafts.json"));
    assert_eq!(
        reloaded.get(&(id, ConversationId("!a:example.org".into()), None)),
        None
    );
}

#[gpui::test]
fn thread_media_cache_distinguishes_events(cx: &mut TestAppContext) {
    use std::sync::{Arc, Mutex};
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let opened = Arc::new(Mutex::new(Vec::new()));
    app.update(&mut cx, |app, _| {
        let record = opened.clone();
        app.hooks.open_file = Some(Arc::new(move |p, _| {
            record.lock().unwrap().push(std::fs::read(p).unwrap());
            Ok(())
        }));
    });
    for (root, event, bytes) in [("$one", "$photo1", "first"), ("$two", "$photo2", "second")] {
        let mut m = photo();
        m.id = "thread-1".into();
        m.event_id = Some(event.into());
        app.update_in(&mut cx, |app, window, cx| {
            app.open_thread(root.into(), window, cx)
        });
        chat.update(&mut cx, |chat, cx| {
            chat.apply_test_event(
                id.clone(),
                BackendEvent::Timeline(TimelineEvent::ThreadReset {
                    conversation: ConversationId("!a:example.org".into()),
                    root: root.into(),
                    messages: vec![m.clone()],
                }),
                cx,
            )
        });
        app.update(&mut cx, |app, cx| app.open_media(&m, cx));
        while let Ok(cmd) = rx.try_recv() {
            if let BackendCommand::Media(MediaCommand::SaveMedia { path, .. }) = cmd {
                std::fs::write(&path, bytes).unwrap();
                chat.update(&mut cx, |chat, cx| {
                    chat.apply_test_event(
                        id.clone(),
                        BackendEvent::Media(MediaEvent::Saved(path)),
                        cx,
                    )
                });
            }
        }
        cx.run_until_parked();
        app.update_in(&mut cx, |app, window, cx| app.back(window, cx));
    }
    let seen = opened
        .lock()
        .unwrap()
        .iter()
        .map(|s| String::from_utf8_lossy(s).to_string())
        .collect::<Vec<_>>();
    assert_eq!(seen, vec!["first", "second"]);
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::RgbaImage::from_pixel(width, height, image::Rgba([40, 120, 200, 255]))
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    bytes
}

fn saves(rx: &async_channel::Receiver<BackendCommand>) -> Vec<std::path::PathBuf> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|cmd| match cmd {
            BackendCommand::Media(MediaCommand::SaveMedia { path, .. }) => Some(path),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn a_viewed_picture_downloads_once_and_back_closes_it(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let m = photo();
    chat.update(&mut cx, |chat, cx| {
        chat.apply_test_event(
            id.clone(),
            BackendEvent::Timeline(TimelineEvent::TimelineReset {
                conversation: ConversationId("!a:example.org".into()),
                messages: vec![m.clone()],
            }),
            cx,
        )
    });
    cx.run_until_parked();
    while rx.try_recv().is_ok() {}
    // Two quick taps share one download.
    app.update_in(&mut cx, |app, window, cx| {
        app.view_media(&m, window, cx);
        app.view_media(&m, window, cx);
    });
    let saved = saves(&rx);
    assert_eq!(saved.len(), 1, "{saved:?}");
    assert!(app.read_with(&cx, |app, _| app.viewing()));
    assert_eq!(app.read_with(&cx, |app, _| app.viewed_pixels()), None);
    std::fs::write(&saved[0], png(6, 4)).unwrap();
    chat.update(&mut cx, |chat, cx| {
        chat.apply_test_event(
            id.clone(),
            BackendEvent::Media(MediaEvent::Saved(saved[0].clone())),
            cx,
        )
    });
    cx.run_until_parked();
    assert_eq!(
        app.read_with(&cx, |app, _| app.viewed_pixels()),
        Some((6, 4))
    );
    // Viewed again, it comes from the cache.
    app.update_in(&mut cx, |app, window, cx| app.view_media(&m, window, cx));
    cx.run_until_parked();
    assert_eq!(saves(&rx), Vec::<std::path::PathBuf>::new());
    assert_eq!(
        app.read_with(&cx, |app, _| app.viewed_pixels()),
        Some((6, 4))
    );
    app.update_in(&mut cx, |app, window, cx| app.system_back(window, cx));
    assert!(!app.read_with(&cx, |app, _| app.viewing()));
}

#[gpui::test]
fn a_whole_preview_is_viewed_without_downloading(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let m = photo();
    let conversation = ConversationId("!a:example.org".into());
    chat.update(&mut cx, |chat, cx| {
        chat.apply_test_event(
            id.clone(),
            BackendEvent::Timeline(TimelineEvent::TimelineReset {
                conversation: conversation.clone(),
                messages: vec![m.clone()],
            }),
            cx,
        );
        chat.load_media(m.id.clone());
        // As XMPP sends every preview.
        chat.apply_test_event(
            id.clone(),
            BackendEvent::Media(MediaEvent::Media {
                conversation,
                message_id: m.id.clone(),
                thumbnail: true,
                whole: true,
                result: Ok(std::sync::Arc::new(png(5, 3))),
            }),
            cx,
        );
    });
    cx.run_until_parked();
    while rx.try_recv().is_ok() {}
    app.update_in(&mut cx, |app, window, cx| app.view_media(&m, window, cx));
    cx.run_until_parked();
    assert_eq!(saves(&rx), Vec::<std::path::PathBuf>::new());
    assert_eq!(
        app.read_with(&cx, |app, _| app.viewed_pixels()),
        Some((5, 3))
    );
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
}

/// The viewer open on the first of two pictures, 1200 × 900, whose
/// previews are whole.
fn viewing_two_pictures(
    cx: &mut TestAppContext,
) -> (
    VisualTestContext,
    Entity<CaelumApp>,
    Vec<Message>,
    tempfile::TempDir,
) {
    cx.update(bind_keys);
    let (mut cx, app, chat, _rx, dir, id) = chat_fixture(cx);
    let conversation = ConversationId("!a:example.org".into());
    let pictures: Vec<Message> = ["p1", "p2"]
        .into_iter()
        .map(|name| {
            let mut m = photo();
            m.id = name.into();
            m
        })
        .collect();
    chat.update(&mut cx, |chat, cx| {
        chat.apply_test_event(
            id.clone(),
            BackendEvent::Timeline(TimelineEvent::TimelineReset {
                conversation: conversation.clone(),
                messages: pictures.clone(),
            }),
            cx,
        );
        for m in &pictures {
            chat.load_media(m.id.clone());
            chat.apply_test_event(
                id.clone(),
                BackendEvent::Media(MediaEvent::Media {
                    conversation: conversation.clone(),
                    message_id: m.id.clone(),
                    thumbnail: true,
                    whole: true,
                    result: Ok(std::sync::Arc::new(png(1200, 900))),
                }),
                cx,
            );
        }
    });
    draw(&mut cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.view_media(&pictures[0], window, cx)
    });
    draw(&mut cx);
    (cx, app, pictures, dir)
}

#[gpui::test]
fn a_large_picture_shows_all_its_detail_zoomed_in(cx: &mut TestAppContext) {
    let (mut cx, app, chat, _rx, _dir, id) = chat_fixture(cx);
    let conversation = ConversationId("!a:example.org".into());
    let m = photo();
    chat.update(&mut cx, |chat, cx| {
        let event = TimelineEvent::TimelineReset {
            conversation: conversation.clone(),
            messages: vec![m.clone()],
        };
        chat.apply_test_event(id.clone(), BackendEvent::Timeline(event), cx);
        chat.load_media(m.id.clone());
        let event = MediaEvent::Media {
            conversation,
            message_id: m.id.clone(),
            thumbnail: true,
            whole: true,
            result: Ok(std::sync::Arc::new(png(5000, 1500))),
        };
        chat.apply_test_event(id, BackendEvent::Media(event), cx);
    });
    draw(&mut cx);
    app.update_in(&mut cx, |app, window, cx| app.view_media(&m, window, cx));
    draw(&mut cx);
    let shown = |cx: &VisualTestContext| {
        app.read_with(cx, |app, _| (app.viewed_pixels(), app.viewed_tiles()))
    };
    assert_eq!(shown(&cx), (Some((5000, 1500)), 0));
    app.update_in(&mut cx, |app, window, cx| app.zoom_viewed(100., window, cx));
    draw(&mut cx);
    assert_eq!(shown(&cx), (Some((5000, 1500)), 10));
    app.update_in(&mut cx, |app, window, cx| app.zoom_viewed(0., window, cx));
    draw(&mut cx);
    assert_eq!(shown(&cx), (Some((5000, 1500)), 0));
}

#[gpui::test]
fn the_files_of_one_message_show_and_step_as_pictures(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let conversation = ConversationId("!a:example.org".into());
    let mut message = photo();
    message.more_files = vec![message.attachment.clone().unwrap(); 2];
    while rx.try_recv().is_ok() {}
    chat.update(&mut cx, |chat, cx| {
        let event = TimelineEvent::TimelineReset {
            conversation: conversation.clone(),
            messages: vec![message.clone()],
        };
        chat.apply_test_event(id.clone(), BackendEvent::Timeline(event), cx);
    });
    let mut asked = Vec::new();
    while let Ok(command) = rx.try_recv() {
        if let BackendCommand::Media(MediaCommand::FetchMedia { message_id, .. }) = command {
            asked.push(message_id);
        }
    }
    let files: Vec<Message> = message.further_files().collect();
    assert_eq!(asked, ["42", &files[0].id, &files[1].id]);
    chat.update(&mut cx, |chat, cx| {
        for message_id in asked {
            let event = MediaEvent::Media {
                conversation: conversation.clone(),
                message_id,
                thumbnail: true,
                whole: true,
                result: Ok(std::sync::Arc::new(png(300, 200))),
            };
            chat.apply_test_event(id.clone(), BackendEvent::Media(event), cx);
        }
    });
    draw(&mut cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.view_media(&message, window, cx);
        for expected in [&files[0].id, &files[1].id, &files[1].id] {
            app.show_neighbor(1, window, cx);
            assert_eq!(&app.viewer.as_ref().unwrap().key.message_id, expected);
        }
        app.show_neighbor(-1, window, cx);
        app.show_neighbor(-1, window, cx);
        assert_eq!(app.viewer.as_ref().unwrap().key.message_id, "42");
    });
    draw(&mut cx);
}

fn clip(id: &str) -> Message {
    let mut m = Message::text(id, "@bo:example.org", "", 100);
    m.attachment = Some(Attachment {
        kind: AttachmentKind::Video,
        name: "clip.mp4".into(),
        mime: Some("video/mp4".into()),
        ..Default::default()
    });
    m
}

#[gpui::test]
fn a_video_plays_while_it_downloads(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let video = Rc::new(DummyVideo::default());
    let device = Rc::new(DummyDevice {
        video: video.clone(),
        early: true,
    });
    app.update(&mut cx, |app, _| app.hooks.video = Some(device));
    let clip = clip("v1");
    let apply = |event, cx: &mut VisualTestContext| {
        chat.update(cx, |chat, cx| chat.apply_test_event(id.clone(), event, cx));
        draw(cx);
    };
    let reset = TimelineEvent::TimelineReset {
        conversation: ConversationId("!a:example.org".into()),
        messages: vec![clip.clone()],
    };
    apply(BackendEvent::Timeline(reset), &mut cx);
    while rx.try_recv().is_ok() {}
    app.update_in(&mut cx, |app, window, cx| {
        app.open_attachment(&clip, window, cx)
    });
    draw(&mut cx);
    let asked = std::iter::from_fn(|| rx.try_recv().ok()).find_map(|command| match command {
        BackendCommand::Media(MediaCommand::SaveMedia { path, early, .. }) => Some((path, early)),
        _ => None,
    });
    let (path, true) = asked.unwrap() else {
        panic!("not asked for early");
    };
    let (file, sender) = caelum_core::Arriving::new(None);
    let arriving = MediaEvent::Arriving {
        path: path.clone(),
        file,
    };
    apply(BackendEvent::Media(arriving), &mut cx);
    assert_eq!(video.asked(), ["open early video/mp4"]);
    // Once it is all here, it just goes on.
    std::fs::write(&path, &*sender.finish()).unwrap();
    apply(BackendEvent::Media(MediaEvent::Saved(path)), &mut cx);
    assert_eq!(video.asked(), Vec::<String>::new());
    assert!(app.read_with(&cx, |app, _| app.film_status()).is_some());
}

#[gpui::test]
fn a_video_plays_in_the_viewer(cx: &mut TestAppContext) {
    cx.update(bind_keys);
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let video = Rc::new(DummyVideo::default());
    let device = Rc::new(DummyDevice {
        video: video.clone(),
        early: false,
    });
    app.update(&mut cx, |app, _| app.hooks.video = Some(device));
    let conversation = ConversationId("!a:example.org".into());
    let clips = [clip("v1"), clip("v2")];
    chat.update(&mut cx, |chat, cx| {
        chat.apply_test_event(
            id.clone(),
            BackendEvent::Timeline(TimelineEvent::TimelineReset {
                conversation: conversation.clone(),
                messages: clips.to_vec(),
            }),
            cx,
        );
    });
    draw(&mut cx);
    while rx.try_recv().is_ok() {}

    app.update_in(&mut cx, |app, window, cx| {
        app.open_attachment(&clips[0], window, cx)
    });
    draw(&mut cx);
    assert!(app.read_with(&cx, |app, _| app.viewing()));
    assert_eq!(app.read_with(&cx, |app, _| app.film_status()), None);
    let saved = saves(&rx);
    assert_eq!(saved.len(), 1, "{saved:?}");
    std::fs::write(&saved[0], b"a video").unwrap();
    chat.update(&mut cx, |chat, cx| {
        chat.apply_test_event(
            id.clone(),
            BackendEvent::Media(MediaEvent::Saved(saved[0].clone())),
            cx,
        )
    });
    draw(&mut cx);
    assert_eq!(video.asked(), ["open video/mp4"]);

    // The space bar and a click on the picture pause it and go on.
    cx.simulate_keystrokes("space");
    draw(&mut cx);
    let middle = app.update_in(&mut cx, |app, window, cx| app.viewer_middle(window, cx));
    cx.simulate_click(middle, gpui::Modifiers::default());
    draw(&mut cx);
    cx.simulate_keystrokes("m");
    assert_eq!(video.asked(), ["pause", "play", "mute true"]);

    // What the player says shows a tick later.
    video
        .state
        .borrow_mut()
        .as_mut()
        .unwrap()
        .playback
        .position_ms = 2500;
    cx.executor().advance_clock(Duration::from_millis(20));
    draw(&mut cx);
    let status = app.read_with(&cx, |app, _| app.film_status()).unwrap();
    assert_eq!(status.playback.position_ms, 2500);

    // Dragging the slider pauses, and lets it play on after.
    app.update(&mut cx, |app, cx| {
        app.drag_film(1., cx);
        app.drag_film(2., cx);
        app.drop_film(3., cx);
    });
    assert_eq!(
        video.asked(),
        ["pause", "seek 1000", "seek 2000", "seek 3000", "play"]
    );

    // One that turns out not to be playable stops, and stays so: its
    // sound would play alone.
    video.state.borrow_mut().as_mut().unwrap().error = Some("no decoder".into());
    cx.executor().advance_clock(Duration::from_millis(20));
    draw(&mut cx);
    cx.simulate_keystrokes("space");
    assert_eq!(video.asked(), ["pause"]);

    // The next one stops this one, and closing the viewer both.
    cx.simulate_keystrokes("right");
    draw(&mut cx);
    assert_eq!(Rc::strong_count(&video), 2, "the test's and the device's");
    assert_eq!(saves(&rx).len(), 1);
    cx.simulate_keystrokes("escape");
    draw(&mut cx);
    assert!(!app.read_with(&cx, |app, _| app.viewing()));
}

#[gpui::test]
fn a_video_opens_in_another_app_without_a_player(cx: &mut TestAppContext) {
    let (mut cx, app, _chat, rx, _dir, _id) = chat_fixture(cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.open_attachment(&clip("v1"), window, cx)
    });
    assert!(!app.read_with(&cx, |app, _| app.viewing()));
    assert_eq!(saves(&rx).len(), 1);
}

#[gpui::test]
fn the_viewer_answers_keys_the_wheel_pinches_drags_and_clicks(cx: &mut TestAppContext) {
    use gpui::{
        Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PinchEvent, ScrollDelta, ScrollEvent,
        TouchPhase, point, px,
    };
    let (mut cx, app, pictures, _dir) = viewing_two_pictures(cx);
    let state = |cx: &mut VisualTestContext| {
        app.read_with(cx, |app, _| app.viewer_state())
            .expect("viewing")
    };
    let zoom = |cx: &mut VisualTestContext| state(cx).1;
    let middle = app.update_in(&mut cx, |app, window, cx| app.viewer_middle(window, cx));

    cx.simulate_keystrokes("=");
    draw(&mut cx);
    assert!((zoom(&mut cx) - 1.5).abs() < 1e-4, "{:?}", state(&mut cx));
    cx.simulate_keystrokes("0");
    draw(&mut cx);
    assert_eq!(zoom(&mut cx), 1.);

    cx.simulate_event(ScrollEvent {
        position: middle,
        delta: ScrollDelta::Lines(point(0., 1.)),
        ..Default::default()
    });
    draw(&mut cx);
    assert_ne!(zoom(&mut cx), 1., "the wheel zooms");
    cx.simulate_keystrokes("0");
    draw(&mut cx);

    for (delta, phase) in [
        (0., TouchPhase::Started),
        (0.5, TouchPhase::Moved),
        (0., TouchPhase::Ended),
    ] {
        cx.simulate_event(PinchEvent {
            position: middle,
            delta,
            modifiers: Modifiers::default(),
            phase,
        });
    }
    draw(&mut cx);
    assert!((zoom(&mut cx) - 1.5).abs() < 1e-4, "{:?}", state(&mut cx));

    // The test window is 1920 wide at scale 2: zoomed in all the way,
    // two of its pixels to one of the picture's, it is 2400 wide.
    cx.simulate_keystrokes("0 = =");
    draw(&mut cx);
    assert_eq!(state(&mut cx).2, (0., 0.));
    let to = middle + point(px(-100.), px(-50.));
    cx.simulate_mouse_down(middle, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    draw(&mut cx);
    assert_eq!(state(&mut cx).2, (-100., -50.));

    // A double click shows the whole picture again.
    for click_count in [1, 2] {
        cx.simulate_event(MouseDownEvent {
            position: middle,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            position: middle,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count,
        });
    }
    draw(&mut cx);
    assert_eq!((zoom(&mut cx), state(&mut cx).2), (1., (0., 0.)));

    cx.simulate_keystrokes("right");
    draw(&mut cx);
    assert_eq!(state(&mut cx).0, "p2");
    cx.simulate_keystrokes("right");
    draw(&mut cx);
    assert_eq!(state(&mut cx).0, "p2", "nothing after the last");
    cx.simulate_keystrokes("left");
    draw(&mut cx);
    assert_eq!(state(&mut cx).0, "p1");

    // A click on the picture leaves it; one beside it closes.
    cx.simulate_click(middle, Modifiers::default());
    draw(&mut cx);
    assert!(app.read_with(&cx, |app, _| app.viewing()));
    cx.simulate_click(middle - point(px(700.), px(0.)), Modifiers::default());
    draw(&mut cx);
    assert!(!app.read_with(&cx, |app, _| app.viewing()));

    app.update_in(&mut cx, |app, window, cx| {
        app.view_media(&pictures[1], window, cx)
    });
    draw(&mut cx);
    cx.simulate_keystrokes("escape");
    draw(&mut cx);
    assert!(!app.read_with(&cx, |app, _| app.viewing()));
}

#[gpui::test]
fn the_viewer_follows_a_finger(cx: &mut TestAppContext) {
    use gpui::{Pixels, Point, TouchDragEvent, TouchPhase, point, px};
    let (mut cx, app, _pictures, _dir) = viewing_two_pictures(cx);
    let state = |cx: &mut VisualTestContext| app.read_with(cx, |app, _| app.viewer_state());
    let middle = app.update_in(&mut cx, |app, window, cx| app.viewer_middle(window, cx));
    // A finger from `from` moved by `by`, in four steps, then lifted.
    let slide = |cx: &mut VisualTestContext, from: Point<Pixels>, by: Point<Pixels>| {
        let event = |phase, position| TouchDragEvent {
            phase,
            start_position: from,
            position,
        };
        cx.simulate_event(event(TouchPhase::Started, from));
        for step in 1..=4 {
            cx.simulate_event(event(TouchPhase::Moved, from + by * (step as f32 / 4.)));
        }
        cx.simulate_event(event(TouchPhase::Ended, from + by));
        draw(cx);
    };

    // Past a fifth of the width, a swipe steps; at the end, nothing.
    slide(&mut cx, middle, point(px(-600.), px(0.)));
    assert_eq!(state(&mut cx).unwrap().0, "p2");
    slide(&mut cx, middle, point(px(-600.), px(0.)));
    assert_eq!(state(&mut cx).unwrap().0, "p2");
    slide(&mut cx, middle, point(px(200.), px(0.)));
    assert_eq!(state(&mut cx).unwrap().0, "p2", "too short to step");
    slide(&mut cx, middle, point(px(600.), px(0.)));
    assert_eq!(state(&mut cx).unwrap(), ("p1".into(), 1., (0., 0.)));

    // A double tap zooms in; then the finger moves the picture.
    slide(&mut cx, middle, Point::default());
    slide(&mut cx, middle, Point::default());
    assert_eq!(state(&mut cx).unwrap().1, 2.);
    slide(&mut cx, middle, point(px(-100.), px(-50.)));
    assert_eq!(state(&mut cx).unwrap().2, (-100., -50.));
    slide(&mut cx, middle, Point::default());
    slide(&mut cx, middle, Point::default());
    assert_eq!(state(&mut cx).unwrap().1, 1.);

    // Pulled a little, it stays; pulled further, it goes.
    slide(&mut cx, middle, point(px(0.), px(60.)));
    assert!(state(&mut cx).is_some());
    slide(&mut cx, middle, point(px(0.), px(200.)));
    assert_eq!(state(&mut cx), None);
}

#[gpui::test]
fn failed_history_request_can_be_retried(cx: &mut TestAppContext) {
    let (mut cx, _app, chat, rx, _dir, id) = chat_fixture(cx);
    let room = ConversationId("!a:example.org".into());
    chat.update(&mut cx, |chat, cx| {
        chat.apply_test_event(
            id.clone(),
            BackendEvent::Timeline(TimelineEvent::TimelineReset {
                conversation: room.clone(),
                messages: vec![Message::text("42", "@someone:example.org", "Hi", 42)],
            }),
            cx,
        );
        chat.load_older(cx);
        assert!(chat.active_timeline().unwrap().loading_older);
        while rx.try_recv().is_ok() {}
        chat.apply_test_event(
            id,
            BackendEvent::Timeline(TimelineEvent::HistoryPageFinished {
                conversation: room.clone(),
                thread: None,
                error: Some("Loading history failed: timeout".to_string()),
            }),
            cx,
        );
        chat.load_older(cx);
    });
    assert!(
        matches!(
            rx.try_recv(),
            Ok(BackendCommand::Conversation(
                ConversationCommand::LoadOlder(_)
            ))
        ),
        "cannot retry loading history after error"
    );
}

#[gpui::test]
fn history_completion_only_releases_its_own_timeline(cx: &mut TestAppContext) {
    let (mut cx, _app, chat, rx, _dir, id) = chat_fixture(cx);
    let room = ConversationId("!a:example.org".into());
    chat.update(&mut cx, |chat, cx| {
        chat.open_thread("$current".into(), cx);
        while rx.try_recv().is_ok() {}
        for thread in [
            None,
            Some("$previous".to_string()),
            Some("$current".to_string()),
        ] {
            let current = thread.as_deref() == Some("$current");
            chat.apply_test_event(
                id.clone(),
                BackendEvent::Timeline(TimelineEvent::HistoryPageFinished {
                    conversation: room.clone(),
                    thread,
                    error: Some("timeout".into()),
                }),
                cx,
            );
            assert_eq!(chat.active_timeline().unwrap().loading_older, !current);
            chat.load_older(cx);
            if !current {
                assert!(rx.is_empty());
            }
        }
    });
    assert!(
        matches!(rx.try_recv(), Ok(BackendCommand::Thread(ThreadCommand::LoadOlderInThread(c))) if c == room)
    );
}

#[gpui::test]
fn reselecting_active_account_preserves_conversation(cx: &mut TestAppContext) {
    let (mut cx, app, chat, _rx, _dir, id) = chat_fixture(cx);
    let room = ConversationId("!a:example.org".into());
    chat.update(&mut cx, |chat, cx| {
        chat.apply_test_event(
            id.clone(),
            BackendEvent::Timeline(TimelineEvent::TimelineReset {
                conversation: room.clone(),
                messages: vec![Message::text("42", "@someone:example.org", "Hi", 42)],
            }),
            cx,
        );
        cx.notify();
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert!(window.viewport_size().width >= px(WIDE_LAYOUT));
        let _ = window.draw(cx);
    });
    assert_eq!(app.read_with(&cx, |app, _| app.messages.shown.len()), 1);
    cx.simulate_click(gpui::point(px(32.), px(36.)), gpui::Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    assert_eq!(
        chat.read_with(&cx, |chat, _| chat.active_timeline().map(|t| t.len())),
        Some(1)
    );
    assert_eq!(
        app.read_with(&cx, |app, _| app.messages.shown.len()),
        1,
        "reselecting active account hides the timeline"
    );
}

/// The messages the app asked to send, in order.
fn sent(rx: &async_channel::Receiver<BackendCommand>) -> Vec<MessageCommand> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|command| match command {
            BackendCommand::Message(command) => Some(command),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn an_attached_file_goes_with_the_text_as_its_caption(cx: &mut TestAppContext) {
    let (mut cx, app, _chat, rx, dir, _id) = chat_fixture(cx);
    let paths = ["one.txt", "two.txt"].map(|name| dir.path().join(name));
    for path in &paths {
        std::fs::write(path, "x").unwrap();
    }
    app.update_in(&mut cx, |app, window, cx| {
        app.attach_paths(&paths, cx);
        app.set_composer("both".into(), window, cx);
    });
    assert!(sent(&rx).is_empty(), "nothing goes before it is sent");
    app.update_in(&mut cx, |app, window, cx| app.send(window, cx));
    let captions: Vec<(PathBuf, String)> = sent(&rx)
        .into_iter()
        .map(|command| match command {
            MessageCommand::SendFile { path, caption, .. } => (path, caption),
            other => panic!("{other:?}"),
        })
        .collect();
    let [one, two] = paths;
    assert_eq!(captions, [(one, String::new()), (two, "both".into())]);
    app.read_with(&cx, |app, cx| {
        assert!(app.open.attached.is_empty() && app.written(cx).is_empty());
    });
}

#[gpui::test]
fn the_send_button_leaves_the_composer_as_it_was(cx: &mut TestAppContext) {
    let (mut cx, app, _chat, rx, _dir, _id) = chat_fixture(cx);
    for typing in [true, false] {
        app.update_in(&mut cx, |app, window, cx| {
            app.set_composer("hello".into(), window, cx);
            if typing {
                app.composer.update(cx, |s, cx| s.focus(window, cx));
            } else {
                window.blur(cx);
            }
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let button = cx.debug_bounds("send").expect("there is something to send");
        cx.simulate_click(button.center(), gpui::Modifiers::default());
        assert_eq!(sent(&rx).len(), 1);
        app.update_in(&mut cx, |app, window, cx| {
            let focus = app.composer.read(cx).focus_handle(cx);
            assert_eq!(focus.is_focused(window), typing);
        });
    }
}

#[gpui::test]
fn a_press_beside_the_composers_text_focuses_it(cx: &mut TestAppContext) {
    let (mut cx, app, _chat, _rx, _dir, _id) = chat_fixture(cx);
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.blur(cx);
        let _ = window.draw(cx);
    });
    // The row's padding, just above the buttons.
    let button = cx.debug_bounds("composer-emoji").unwrap();
    let beside = gpui::point(button.center().x, button.top() - gpui::px(2.));
    cx.simulate_click(beside, gpui::Modifiers::default());
    app.update_in(&mut cx, |app, window, cx| {
        assert!(app.composer.read(cx).focus_handle(cx).is_focused(window));
    });
}

#[gpui::test]
fn attached_files_stay_out_of_other_conversations(cx: &mut TestAppContext) {
    let (mut cx, app, chat, _rx, dir, id) = chat_fixture(cx);
    let path = dir.path().join("one.txt");
    std::fs::write(&path, "x").unwrap();
    cx.run_until_parked();
    app.update(&mut cx, |app, cx| app.attach_paths(&[path], cx));
    chat.update(&mut cx, |chat, cx| {
        chat.notification_opened(id, ConversationId("!b:example.org".into()), None, cx)
    });
    cx.run_until_parked();
    assert!(app.read_with(&cx, |app, _| app.open.attached.is_empty()));
}

#[gpui::test]
fn a_conversation_asks_for_its_members_once_however_it_opens(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let asked = || {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|cmd| match cmd {
                BackendCommand::Room(RoomCommand::ListMembers(room)) => Some(room.0),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    chat.update(&mut cx, |chat, cx| {
        chat.notification_opened(id, ConversationId("!b:example.org".into()), None, cx)
    });
    cx.run_until_parked();
    assert_eq!(asked(), ["!b:example.org"]);
    app.update(&mut cx, |app, cx| {
        app.open_conversation(ConversationId("!a:example.org".into()), cx)
    });
    cx.run_until_parked();
    assert_eq!(asked(), ["!a:example.org"]);
}

#[gpui::test]
fn a_poll_starts_once_it_has_a_question_and_answers(cx: &mut TestAppContext) {
    let (mut cx, app, _chat, rx, _dir, _id) = chat_fixture(cx);
    let write = |cx: &mut VisualTestContext, field: usize, text: &'static str| {
        app.update_in(cx, |app, window, cx| {
            let poll = app.open.poll.as_ref().unwrap();
            let field = match field {
                0 => poll.question.clone(),
                ix => poll.answers[ix - 1].clone(),
            };
            field.update(cx, |s, cx| s.set_value(text, window, cx));
        });
    };
    app.update_in(&mut cx, |app, window, cx| app.start_poll(window, cx));
    write(&mut cx, 0, "Lunch?");
    write(&mut cx, 1, "Soup");
    app.update(&mut cx, |app, cx| app.submit_poll(cx));
    assert!(sent(&rx).is_empty(), "one answer is not a choice");
    write(&mut cx, 2, "Rice");
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    app.update(&mut cx, |app, cx| app.submit_poll(cx));
    let sent = sent(&rx);
    let [MessageCommand::CreatePoll { poll, .. }] = &sent[..] else {
        panic!("{sent:?}");
    };
    assert_eq!(poll.answers, ["Soup", "Rice"]);
    assert!(poll.disclosed && poll.max_selections == 1);
    assert!(app.read_with(&cx, |app, _| app.open.poll.is_none()));
}

#[gpui::test]
fn a_poll_is_changed_from_what_it_was(cx: &mut TestAppContext) {
    let (mut cx, app, _chat, rx, _dir, _id) = chat_fixture(cx);
    let answer = |text: &str| caelum_core::PollAnswer {
        id: text.into(),
        text: text.into(),
        votes: 0,
        own: false,
    };
    let mut message = Message::text("m", "@me:example.org", "", 1);
    message.poll = Some(caelum_core::Poll {
        question: "Lunch?".into(),
        answers: ["Soup", "Rice", "Bread"].map(answer).to_vec(),
        max_selections: 2,
        disclosed: false,
        ended: false,
        voters: 0,
    });
    app.update_in(&mut cx, |app, window, cx| {
        app.change_poll(&message, window, cx);
        let question = app.open.poll.as_ref().unwrap().question.clone();
        question.update(cx, |s, cx| s.set_value("Dinner?", window, cx));
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| app.submit_poll(cx));
    let sent = sent(&rx);
    let [
        MessageCommand::EditPoll {
            message_id, poll, ..
        },
    ] = &sent[..]
    else {
        panic!("{sent:?}");
    };
    assert_eq!(
        (message_id.as_str(), poll.question.as_str()),
        ("m", "Dinner?")
    );
    assert_eq!(poll.answers, ["Soup", "Rice", "Bread"]);
    assert!(!poll.disclosed && poll.max_selections == 2);
}

#[gpui::test]
fn a_place_is_shared_from_coordinates_or_the_device(cx: &mut TestAppContext) {
    let (mut cx, app, _chat, rx, _dir, _id) = chat_fixture(cx);
    app.update(&mut cx, |app, _| {
        app.hooks.locate = Some(std::sync::Arc::new(|| {
            let (sender, found) = async_channel::bounded(1);
            let here = Location::new(48.2, 16.37).map(|here| Location {
                accuracy: Some(12.),
                ..here
            });
            sender.try_send(Ok(here.unwrap())).unwrap();
            found
        }))
    });
    let write = |cx: &mut VisualTestContext, text: &'static str| {
        app.update_in(cx, |app, window, cx| {
            let place = app.open.location.as_ref().unwrap().place.clone();
            place.update(cx, |s, cx| s.set_value(text, window, cx));
        });
    };
    app.update_in(&mut cx, |app, window, cx| app.start_location(window, cx));
    write(&mut cx, "Berlin");
    app.update(&mut cx, |app, cx| app.submit_location(cx));
    draw(&mut cx);
    assert!(sent(&rx).is_empty(), "nobody knows where that is");
    write(&mut cx, "52.5, 13.4");
    app.update(&mut cx, |app, cx| app.submit_location(cx));

    app.update_in(&mut cx, |app, window, cx| {
        app.start_location(window, cx);
        app.locate(window, cx);
    });
    cx.run_until_parked();
    app.update(&mut cx, |app, cx| app.submit_location(cx));
    let sent: Vec<_> = sent(&rx)
        .into_iter()
        .map(|command| match command {
            MessageCommand::SendLocation { location, own, .. } => (location.uri(), own),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        sent,
        [
            ("geo:52.5,13.4".to_owned(), false),
            ("geo:48.2,16.37;u=12".to_owned(), true)
        ]
    );
}

#[gpui::test]
fn a_live_location_is_shared_for_a_while_and_stopped(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    app.update(&mut cx, |app, _| {
        app.hooks.follow_location = Some(std::sync::Arc::new(|| {
            let (_, places) = async_channel::bounded(1);
            caelum_core::Following::new(places, || {})
        }))
    });
    app.update_in(&mut cx, |app, window, cx| app.start_location(window, cx));
    draw(&mut cx);
    app.update(&mut cx, |app, cx| app.start_live_location(900_000, cx));
    assert!(app.read_with(&cx, |app, _| app.open.location.is_none()));
    let conversation = ConversationId("!a:example.org".into());
    let shares = |cx: &mut VisualTestContext, shares| {
        chat.update(cx, |chat, cx| {
            chat.apply(id.clone(), TimelineEvent::LiveShares(shares).into(), cx)
        });
        draw(cx);
        chat.read_with(cx, |chat, _| chat.open_live_share().is_some())
    };
    let share = |conversation: &ConversationId| caelum_core::LiveShare {
        conversation: conversation.clone(),
        until_ms: Some(1_900_000_000_000),
    };
    assert!(shares(&mut cx, vec![share(&conversation)]));
    // Where the app can't look once closed, the notice offers to let it.
    let mut background = crate::BackgroundState::default();
    let mut begun = share(&conversation);
    let ends = super::location::ends_with_the_app;
    assert!(ends(&begun, &background));
    background.follows = true;
    assert!(!ends(&begun, &background));
    background.follows = false;
    begun.until_ms = None;
    assert!(
        !ends(&begun, &background),
        "asking before it is known where"
    );
    chat.update(&mut cx, |chat, _| chat.stop_live_location());
    assert!(!shares(
        &mut cx,
        vec![share(&ConversationId("!b:example.org".into()))]
    ));
    let sent = sent(&rx);
    assert!(
        matches!(
            &sent[..],
            [
                MessageCommand::StartLiveLocation { conversation: started, duration_ms: 900_000 },
                MessageCommand::StopLiveLocation(stopped),
            ] if *started == conversation && *stopped == conversation
        ),
        "{sent:?}"
    );
}

/// XMPP messages in a thread show in the conversation as well.
#[gpui::test]
fn a_message_opens_the_thread_it_is_in(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let conversation = ConversationId("!a:example.org".into());
    let own = |message: &str, at| Message {
        own: true,
        ..Message::text(message, "@me:example.org", message, at)
    };
    let root = Message {
        thread: Some(caelum_core::ThreadSummary {
            replies: 1,
            latest: Some(("Me".into(), "sure".into())),
        }),
        ..own("question", 1)
    };
    let reply = Message {
        in_thread: Some("question".into()),
        ..own("sure", 2)
    };
    let show = |cx: &mut VisualTestContext, event| {
        chat.update(cx, |chat, cx| {
            chat.apply_test_event(id.clone(), BackendEvent::Timeline(event), cx)
        });
        cx.run_until_parked();
    };
    show(
        &mut cx,
        TimelineEvent::TimelineReset {
            conversation: conversation.clone(),
            messages: vec![root.clone(), reply.clone(), own("later", 3)],
        },
    );
    draw(&mut cx);
    app.update_in(&mut cx, |app, window, cx| {
        assert_eq!(super::message::thread_root(&reply), "question");
        assert_eq!(super::message::thread_root(&root), "question");
        app.open_thread("question".into(), window, cx);
    });
    let opened = std::iter::from_fn(|| rx.try_recv().ok()).any(|command| {
        matches!(command, BackendCommand::Thread(ThreadCommand::OpenThread { root, .. })
            if root == "question")
    });
    assert!(opened);
    // Receipts come for the conversation, and show in the thread too.
    show(
        &mut cx,
        TimelineEvent::ThreadReset {
            conversation: conversation.clone(),
            root: "question".into(),
            messages: vec![root.clone(), reply.clone()],
        },
    );
    show(
        &mut cx,
        TimelineEvent::Receipt {
            conversation: conversation.clone(),
            message_id: "later".into(),
            state: MessageState::Read,
        },
    );
    draw(&mut cx);
    let states = |cx: &VisualTestContext| {
        chat.read_with(cx, |chat, _| {
            let timeline = chat.active_timeline().unwrap();
            timeline
                .messages()
                .iter()
                .map(|m| m.state)
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(states(&cx), [MessageState::Read; 2]);
    show(
        &mut cx,
        TimelineEvent::ThreadReset {
            conversation,
            root: "question".into(),
            messages: vec![root, reply],
        },
    );
    assert_eq!(states(&cx), [MessageState::Read; 2]);
}

#[gpui::test]
fn an_older_message_is_loaded_to_be_shown(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let conversation = ConversationId("!a:example.org".into());
    let message = |event: &str| {
        let mut m = Message::text(event, "@bo:example.org", "hi", 100);
        m.event_id = Some(event.into());
        m
    };
    let load = |cx: &mut VisualTestContext, messages: Vec<Message>, end: bool| {
        let conversation = conversation.clone();
        chat.update(cx, |chat, cx| {
            let reset = TimelineEvent::TimelineReset {
                conversation: conversation.clone(),
                messages,
            };
            let page = match end {
                true => TimelineEvent::HistoryExhausted(conversation),
                false => TimelineEvent::HistoryPageFinished {
                    conversation,
                    thread: None,
                    error: None,
                },
            };
            for event in [reset, page] {
                chat.apply_test_event(id.clone(), BackendEvent::Timeline(event), cx);
            }
        });
        cx.run_until_parked();
    };
    let asked = |rx: &async_channel::Receiver<BackendCommand>| {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter(|command| {
                matches!(
                    command,
                    BackendCommand::Conversation(ConversationCommand::LoadOlder(_))
                )
            })
            .count()
    };
    load(&mut cx, vec![message("$3")], false);
    asked(&rx);
    app.update(&mut cx, |app, cx| app.go_to(&message("$1"), cx));
    assert_eq!(asked(&rx), 1);
    load(&mut cx, vec![message("$2"), message("$3")], false);
    assert_eq!(asked(&rx), 1, "goes on while the message is not there");
    load(&mut cx, ["$1", "$2", "$3"].map(message).to_vec(), false);
    assert_eq!(asked(&rx), 0);
    app.read_with(&cx, |app, _| {
        assert_eq!(app.open.jumped.as_deref(), Some("$1"));
        assert!(app.open.seeking.is_none());
    });
    // XMPP messages have no event ID.
    load(&mut cx, vec![message("$3")], false);
    let plain = Message {
        event_id: None,
        ..message("$1")
    };
    app.update(&mut cx, |app, cx| app.go_to(&plain, cx));
    assert_eq!(asked(&rx), 1);
    load(&mut cx, vec![plain, message("$3")], false);
    assert!(app.read_with(&cx, |app, _| app.open.seeking.is_none()));
    // One that is gone ends the search with the history.
    app.update(&mut cx, |app, cx| app.go_to(&message("$0"), cx));
    load(&mut cx, ["$1", "$2", "$3"].map(message).to_vec(), true);
    assert!(app.read_with(&cx, |app, _| app.open.seeking.is_none()));
}

/// The commands about rooms the app sent, in order.
fn room_commands(rx: &async_channel::Receiver<BackendCommand>) -> Vec<RoomCommand> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|command| match command {
            BackendCommand::Room(command) => Some(command),
            _ => None,
        })
        .collect()
}

/// A space the user may change, holding `rooms`.
fn own_space(rooms: &[&str]) -> Space {
    Space {
        id: ConversationId("!space:example.org".into()),
        name: "Space".into(),
        rooms: rooms.iter().map(|r| ConversationId((*r).into())).collect(),
        can_edit: true,
        can_rename: true,
        can_invite: true,
        can_set_topic: true,
        can_set_avatar: true,
        ..Default::default()
    }
}

#[gpui::test]
fn a_room_is_shown_before_it_is_joined(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let target = "#cats:example.org".to_owned();
    app.update_in(&mut cx, |app, window, cx| {
        app.open_add_box(AddBox::Room, window, cx);
        app.fields
            .join
            .update(cx, |s, cx| s.set_value(target.clone(), window, cx));
        app.submit_add_box(window, cx);
    });
    assert!(matches!(
        &room_commands(&rx)[..],
        [RoomCommand::PreviewRoom(asked)] if *asked == target
    ));
    let answer = |cx: &mut VisualTestContext, target: &str| {
        let preview = RoomPreview {
            room: SpaceChild {
                id: ConversationId("!cats:example.org".into()),
                name: "Cats".into(),
                topic: Some("Pictures".into()),
                avatar: None,
                members: 3,
                joined: false,
                space: false,
                suggested: false,
                alias: Some(target.to_owned()),
            },
            join_rule: Some(JoinRule::Public),
            world_readable: true,
        };
        chat.update(cx, |chat, cx| {
            let event = RoomEvent::RoomPreview {
                target: target.to_owned(),
                result: Ok(preview),
            };
            chat.apply_test_event(id.clone(), BackendEvent::Room(event), cx);
        });
    };
    let answered = |cx: &VisualTestContext| {
        chat.read_with(cx, |chat, _| {
            chat.previewed.as_ref().is_some_and(|p| p.result.is_some())
        })
    };
    answer(&mut cx, "#dogs:example.org");
    assert!(!answered(&cx), "an answer about another room is not shown");
    answer(&mut cx, &target);
    assert!(answered(&cx));
    draw(&mut cx);
    assert!(room_commands(&rx).is_empty(), "looking does not join");
}

#[gpui::test]
fn who_may_join_can_go_by_a_space(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let spaces = |cx: &mut VisualTestContext, rooms: &[&str]| {
        chat.update(cx, |chat, cx| {
            let event = RoomEvent::Spaces(vec![own_space(rooms)]);
            chat.apply_test_event(id.clone(), BackendEvent::Room(event), cx);
        });
    };
    // The room is in no space, so the user has to say which.
    spaces(&mut cx, &[]);
    app.update(&mut cx, |app, cx| {
        app.pick_join_rule(JoinRule::Restricted, cx);
        assert_eq!(app.open.restricting, Some(JoinRule::Restricted));
    });
    assert!(room_commands(&rx).is_empty());
    // In one, that one is taken.
    spaces(&mut cx, &["!a:example.org"]);
    app.update(&mut cx, |app, cx| {
        app.pick_join_rule(JoinRule::Restricted, cx);
        assert_eq!(app.open.restricting, None);
    });
    assert!(matches!(
        &room_commands(&rx)[..],
        [RoomCommand::SetJoinRule { rule: JoinRule::Restricted, spaces, .. }]
            if *spaces == [own_space(&[]).id]
    ));
}

#[gpui::test]
fn a_space_takes_new_rooms_and_changes(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let space = own_space(&["!a:example.org"]);
    chat.update(&mut cx, |chat, cx| {
        let event = RoomEvent::Spaces(vec![space.clone()]);
        chat.apply_test_event(id.clone(), BackendEvent::Room(event), cx);
        chat.select_space(Some(space.id.clone()), cx);
        chat.browse_space(space.id.clone(), cx);
        let event = RoomEvent::SpaceRooms {
            space: space.id.clone(),
            rooms: vec![SpaceChild {
                id: ConversationId("!a:example.org".into()),
                name: "A".into(),
                topic: None,
                avatar: None,
                members: 1,
                joined: true,
                space: false,
                suggested: false,
                alias: None,
            }],
            more: false,
            error: None,
        };
        chat.apply_test_event(id.clone(), BackendEvent::Room(event), cx);
        let outside = chat.rooms_outside_space();
        assert_eq!(
            outside,
            [(ConversationId("!b:example.org".into()), "B".into())]
        );
    });
    room_commands(&rx);
    app.update_in(&mut cx, |app, window, cx| {
        app.start_space_edit(crate::state::SpaceEdit::Settings, window, cx);
        assert_eq!(app.rooms.space_name.read(cx).value().as_ref(), "Space");
        app.rooms
            .space_name
            .update(cx, |s, cx| s.set_value("Garden", window, cx));
        app.rooms
            .space_topic
            .update(cx, |s, cx| s.set_value("What grows", window, cx));
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.submit_space_change(SpaceChange::Name, cx)
    });
    assert!(matches!(
        &room_commands(&rx)[..],
        [RoomCommand::Rename { conversation, name }]
            if *conversation == space.id && name == "Garden"
    ));
    // The rest that was typed is still there to save.
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.submit_space_change(SpaceChange::Topic, cx)
    });
    assert!(matches!(
        &room_commands(&rx)[..],
        [RoomCommand::SetTopic { conversation, topic }]
            if *conversation == space.id && topic == "What grows"
    ));
    // Its rooms move past each other, and not past the ends.
    let [a, b] = ["!a:example.org", "!b:example.org"].map(|id| ConversationId(id.into()));
    app.update_in(&mut cx, |app, window, cx| {
        app.start_space_edit(crate::state::SpaceEdit::Order, window, cx);
    });
    chat.update(&mut cx, |chat, cx| {
        let listing = chat.space_rooms.as_mut().unwrap();
        listing.rooms.push(SpaceChild {
            id: b.clone(),
            name: "B".into(),
            ..Default::default()
        });
        chat.move_space_room(&b, false, cx);
        chat.move_space_room(&b, true, cx);
        chat.move_space_room(&b, true, cx);
        chat.move_space_room(&b, false, cx);
        chat.suggest_space_room(&b, true, cx);
        let listing = chat.space_rooms.as_ref().unwrap();
        assert!(listing.rooms[1].id == b && listing.rooms[1].suggested);
    });
    draw(&mut cx);
    assert!(matches!(
        &room_commands(&rx)[..],
        [
            RoomCommand::MoveInSpace { room: first, after: None, .. },
            RoomCommand::MoveInSpace { room: second, after: Some(after), .. },
            RoomCommand::SetSuggested { room: third, suggested: true, .. },
        ] if [first, second, third] == [&b; 3] && *after == a
    ));
    // A group chat created while the space shows goes in it, unless unticked.
    for (ticked, expected) in [(true, Some(space.id.clone())), (false, None)] {
        app.update_in(&mut cx, |app, window, cx| {
            app.open_add_box(AddBox::Create, window, cx);
            app.create_in_space = ticked;
            app.fields
                .create_name
                .update(cx, |s, cx| s.set_value("New", window, cx));
            app.submit_create(window, cx);
        });
        assert!(matches!(
            &room_commands(&rx)[..],
            [RoomCommand::CreateRoom { space, .. }] if *space == expected
        ));
    }
    // A subspace always goes in the space being browsed, a space in none.
    for (kind, expected) in [
        (AddBox::Subspace, Some(space.id.clone())),
        (AddBox::Space, None),
    ] {
        app.update_in(&mut cx, |app, window, cx| {
            app.open_add_box(kind, window, cx);
            app.create_in_space = false;
        });
        draw(&mut cx);
        app.update_in(&mut cx, |app, window, cx| {
            app.fields
                .create_name
                .update(cx, |s, cx| s.set_value("Beds", window, cx));
            app.submit_create(window, cx);
        });
        assert!(matches!(
            &room_commands(&rx)[..],
            [RoomCommand::CreateSpace { name, space, .. }]
                if name == "Beds" && *space == expected
        ));
    }
}

#[gpui::test]
fn each_space_inside_the_open_one_has_a_heading_that_opens_it(cx: &mut TestAppContext) {
    use super::sidebar::SidebarRow;

    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let nested = |name: &str, level, rooms: &[&str]| Space {
        id: ConversationId(format!("!{name}:example.org")),
        name: name.into(),
        level,
        ..own_space(rooms)
    };
    let deep = nested("deep", 2, &["!deep:example.org", "!a:example.org"]);
    let spaces = vec![
        nested("top", 0, &["!inner:example.org", "!other:example.org"]),
        nested(
            "inner",
            1,
            &[
                "!inner:example.org",
                "!b:example.org",
                "!deep:example.org",
                "!a:example.org",
            ],
        ),
        nested("other", 1, &["!other:example.org"]),
        deep.clone(),
        // Inside none of them.
        nested("bare", 2, &["!bare:example.org"]),
    ];
    chat.update(&mut cx, |chat, cx| {
        let top = spaces[0].id.clone();
        let event = RoomEvent::Spaces(spaces);
        chat.apply_test_event(id.clone(), BackendEvent::Room(event), cx);
        chat.select_space(Some(top), cx);
    });
    let rows = |cx: &mut VisualTestContext| {
        app.update(cx, |app, cx| {
            app.sidebar_rows(cx)
                .into_iter()
                .map(|row| match row {
                    SidebarRow::Space { name, within, .. } => within
                        .into_iter()
                        .chain([name])
                        .collect::<Vec<_>>()
                        .join("/"),
                    SidebarRow::Section { label, .. } => label,
                    SidebarRow::Conversation(id) => id.0,
                })
                .collect::<Vec<_>>()
        })
    };
    // Each room is under the innermost space that holds it, and one without
    // rooms has its heading too. A space of
    // another tree has no heading here.
    assert_eq!(
        rows(&mut cx),
        [
            "inner",
            "!b:example.org",
            "inner/deep",
            "!a:example.org",
            "other"
        ]
    );
    draw(&mut cx);
    room_commands(&rx);
    let heading = shown(&mut cx, "section-!deep:example.org").expect("a heading");
    cx.simulate_click(heading.center(), gpui::Modifiers::none());
    assert!(matches!(
        &room_commands(&rx)[..],
        [RoomCommand::ListSpaceRooms { space, .. }] if *space == deep.id
    ));
    // Only the headings over what matches stay while something is typed.
    app.update_in(&mut cx, |app, window, cx| {
        let filter = app.fields.list_filter.clone();
        filter.update(cx, |s, cx| s.set_value("!a:", window, cx));
    });
    assert_eq!(rows(&mut cx), ["inner/deep", "!a:example.org"]);
}

#[gpui::test]
fn a_space_three_levels_down_opens_as_a_space(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let nested = |name: &str, level, rooms: &[&str]| Space {
        id: ConversationId(format!("!{name}:example.org")),
        name: name.into(),
        level,
        ..own_space(rooms)
    };
    let top = nested("top", 0, &["!inner:example.org"]);
    let below = ["!inner:example.org", "!deep:example.org", "!a:example.org"];
    let inner = nested("inner", 1, &below);
    let deep = nested("deep", 2, &["!deep:example.org", "!a:example.org"]);
    chat.update(&mut cx, |chat, cx| {
        let event = RoomEvent::Spaces(vec![top, inner, deep.clone()]);
        chat.apply_test_event(id.clone(), BackendEvent::Room(event), cx);
        chat.select_space(Some(deep.id.clone()), cx);
    });
    room_commands(&rx);
    app.update_in(&mut cx, |app, window, cx| {
        // The sidebar shows the space at the top that it is in: its room is
        // there, once, and the room outside it is not.
        let shown = app.shown_conversations(cx);
        assert_eq!(shown, [ConversationId("!a:example.org".into())]);
        app.open_known(deep.id.clone(), window, cx);
        let chat = app.chat.read(cx);
        assert_eq!(chat.space_rooms.as_ref().unwrap().space, deep.id);
        assert_eq!(chat.active_conversation, None);
    });
    assert!(matches!(
        &room_commands(&rx)[..],
        [RoomCommand::ListSpaceRooms { space, .. }] if *space == deep.id
    ));
    draw(&mut cx);
}

#[gpui::test]
fn a_room_to_read_only_and_to_close_draws(cx: &mut TestAppContext) {
    let (mut cx, app, chat, _rx, _dir, id) = chat_fixture(cx);
    let room = ConversationId("!a:example.org".into());
    chat.update(&mut cx, |chat, cx| {
        chat.open_conversation(room.clone(), cx);
        let details = caelum_core::ConversationDetails {
            conversation: room.clone(),
            can_destroy: true,
            voice: caelum_core::Voice::Missing,
            room: Some(caelum_core::RoomSettings::default()),
            ..Default::default()
        };
        let event = BackendEvent::Room(RoomEvent::Details(details));
        chat.apply_test_event(id.clone(), event, cx);
    });
    draw(&mut cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.toggle_details(window, cx);
        app.open.confirm = Some(super::rooms::Confirm::Destroy);
    });
    draw(&mut cx);
    app.update(&mut cx, |app, _| {
        assert!(app.open.close_in_details());
        assert_eq!(app.open.confirm, None);
    });
}

#[gpui::test]
fn only_changed_room_settings_are_saved(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let room = ConversationId("!a:example.org".into());
    let event = |cx: &mut VisualTestContext, event: RoomEvent| {
        chat.update(cx, |chat, cx| {
            chat.apply_test_event(id.clone(), BackendEvent::Room(event), cx);
        });
        draw(cx);
    };
    let field = |name: &str, input: SettingsInput| SettingsField {
        name: name.into(),
        label: name.into(),
        help: Some("What it does".into()),
        input,
    };
    let option = |value: &str| SettingsOption {
        value: value.into(),
        label: value.into(),
    };
    let form = SettingsForm {
        instructions: Some("Set the room up".into()),
        fields: vec![
            field("heading", SettingsInput::Note),
            field("listed", SettingsInput::Switch(true)),
            field("title", SettingsInput::Text("Old".into())),
            field("password", SettingsInput::Secret(String::new())),
            field("admins", SettingsInput::Lines(vec!["ana".into()])),
            field(
                "whois",
                SettingsInput::One {
                    chosen: Some("anyone".into()),
                    options: vec![option("anyone"), option("moderators")],
                },
            ),
            field(
                "roles",
                SettingsInput::Several {
                    chosen: vec!["member".into()],
                    options: vec![option("member"), option("visitor")],
                },
            ),
        ],
    };
    chat.update(&mut cx, |chat, cx| chat.open_room_form(cx));
    assert!(matches!(
        &room_commands(&rx)[..],
        [RoomCommand::FetchSettingsForm(asked)] if *asked == room
    ));
    event(
        &mut cx,
        RoomEvent::SettingsForm {
            conversation: room.clone(),
            result: Ok(form),
        },
    );
    app.update_in(&mut cx, |app, window, cx| {
        app.set_room_test_text(2, "New", window, cx);
        app.save_room_form(cx);
    });
    let sent = room_commands(&rx);
    let [RoomCommand::SaveSettingsForm { changes, .. }] = &sent[..] else {
        panic!("{sent:?}");
    };
    assert_eq!(changes[..], [("title".to_owned(), vec!["New".to_owned()])]);

    // Refused, they stay to be corrected; taken, the dialog goes.
    let saved = |result: Result<(), String>| RoomEvent::SettingsSaved {
        conversation: room.clone(),
        result,
    };
    event(&mut cx, saved(Err("Too long".into())));
    app.update(&mut cx, |app, cx| app.save_room_form(cx));
    assert_eq!(room_commands(&rx).len(), 1);
    event(&mut cx, saved(Ok(())));
    assert!(chat.read_with(&cx, |chat, _| chat.room_form.is_none()));
    assert!(app.read_with(&cx, |app, _| app.rooms.form.is_none()));
}

#[gpui::test]
fn levels_are_set_up_to_ones_own(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let room = ConversationId("!a:example.org".into());
    let ana = "@ana:example.org";
    let event = |cx: &mut VisualTestContext, event: RoomEvent| {
        chat.update(cx, |chat, cx| {
            chat.apply_test_event(id.clone(), BackendEvent::Room(event), cx);
        });
        draw(cx);
    };
    // The room's levels: what the user may not change has no field.
    let field = |name: &str, input: SettingsInput| SettingsField {
        name: name.into(),
        label: name.into(),
        help: None,
        input,
    };
    let form = |fields| RoomEvent::SettingsForm {
        conversation: room.clone(),
        result: Ok(SettingsForm {
            instructions: None,
            fields,
        }),
    };
    chat.update(&mut cx, |chat, cx| chat.open_room_form(cx));
    event(
        &mut cx,
        form(vec![
            field("ban", SettingsInput::Fixed("100".into())),
            field("kick", SettingsInput::Level(50)),
            field("invite", SettingsInput::Level(0)),
        ]),
    );
    room_commands(&rx);
    app.update_in(&mut cx, |app, window, cx| {
        app.set_room_test_text(1, " 50 ", window, cx);
        app.set_room_test_text(2, "25", window, cx);
        app.save_room_form(cx);
    });
    let sent = room_commands(&rx);
    let [RoomCommand::SaveSettingsForm { changes, .. }] = &sent[..] else {
        panic!("{sent:?}");
    };
    assert_eq!(changes[..], [("invite".to_owned(), vec!["25".to_owned()])]);
    chat.update(&mut cx, |chat, cx| chat.close_room_form(cx));

    // A member's own level.
    event(
        &mut cx,
        RoomEvent::Details(caelum_core::ConversationDetails {
            conversation: room.clone(),
            topic: None,
            can_rename: true,
            can_set_topic: true,
            can_set_avatar: true,
            can_invite: true,
            can_remove: false,
            can_configure: true,
            can_destroy: false,
            nickname: None,
            voice: Default::default(),
            room: Some(caelum_core::RoomSettings {
                own_power: 50,
                change_power: 50,
                ..Default::default()
            }),
        }),
    );
    let mut type_level = |level: &'static str| {
        app.update_in(&mut cx, |app, window, cx| {
            app.open.confirm = Some(rooms::Confirm::SetLevel { user: ana.into() });
            app.rooms
                .level
                .update(cx, |input, cx| input.set_value(level, window, cx));
            app.set_member_level(cx);
            app.open.confirm.is_none()
        })
    };
    for wrong in ["", "some", "51"] {
        assert!(!type_level(wrong), "{wrong}");
    }
    assert!(type_level("30"));
    assert!(matches!(
        &room_commands(&rx)[..],
        [RoomCommand::SetPowerLevel { user, level: 30, .. }] if user == ana
    ));
}

/// Staying connected is asked about once, and only where nothing else wakes
/// the app.
#[gpui::test]
fn staying_connected_is_asked_once(cx: &mut TestAppContext) {
    cx.update(gpui_base::init);
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    let state = std::sync::Arc::new(std::sync::Mutex::new(crate::BackgroundState::default()));
    let (read, write) = (state.clone(), state.clone());
    let hooks = PlatformHooks {
        background: Some(crate::BackgroundHooks {
            state: std::sync::Arc::new(move || read.lock().unwrap().clone()),
            set: std::sync::Arc::new(move |on| {
                let mut state = write.lock().unwrap();
                state.stay_connected = on;
                state.decided = true;
            }),
            ask_unrestricted: std::sync::Arc::new(|| {}),
            ask_to_follow: std::sync::Arc::new(|| {}),
        }),
        ..Default::default()
    };
    let window = cx.add_window(|window, cx| {
        let app = cx.new(|cx| CaelumApp::new(chat.clone(), hooks.clone(), window, cx));
        gpui_base::Root::new(app, window, cx)
    });
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    chat.update(&mut cx, |chat, cx| {
        chat.add_demo_account(Protocol::Xmpp, "me@example.org", Vec::new(), cx);
    });
    draw(&mut cx);
    let asks = |cx: &VisualTestContext| {
        chat.read_with(cx, |chat, _| {
            chat.background
                .as_ref()
                .is_some_and(crate::app::sidebar::asks_to_stay_connected)
        })
    };
    assert!(asks(&cx));
    // A push service on the device wakes the app instead.
    state.lock().unwrap().push = true;
    cx.update(|_, cx| hooks.update_background(&chat, cx));
    assert!(!asks(&cx));
    state.lock().unwrap().push = false;
    cx.update(|_, cx| hooks.stay_connected(false, &chat, cx));
    draw(&mut cx);
    assert!(!asks(&cx), "the user said no");
}

/// The labels of the open message menu.
fn menu_labels(app: &Entity<CaelumApp>, cx: &mut VisualTestContext) -> Vec<String> {
    app.update(cx, |app, cx| labels(app.message_menu(cx)))
}

fn labels(items: Vec<crate::widgets::MenuItem>) -> Vec<String> {
    items
        .into_iter()
        .filter_map(|item| match item {
            crate::widgets::MenuItem::Action { label, .. } => Some(label.to_string()),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn the_call_button_offers_what_works_there(cx: &mut TestAppContext) {
    let (mut cx, app, chat, _rx, _dir, _id) = chat_fixture(cx);
    let modern = ["Voice call", "Video call"];
    let all = [
        "Voice call",
        "Video call",
        "Legacy voice call",
        "Legacy video call",
    ];
    use ConversationKind::{Direct, Group};
    for (protocol, address, id, kind, offered) in [
        (
            Protocol::Matrix,
            "@ann:example.org",
            "!bob:example.org",
            Direct,
            &all[..],
        ),
        (
            Protocol::Matrix,
            "@cat:example.org",
            "!all:example.org",
            Group,
            &modern,
        ),
        (
            Protocol::Xmpp,
            "ann@example.net",
            "bob@example.net",
            Direct,
            &modern,
        ),
    ] {
        let with = Conversation::new(id, "Bob", kind);
        let open = with.id.clone();
        let upserted = BackendEvent::Room(RoomEvent::ConversationUpserted(with));
        chat.update(&mut cx, |chat, cx| {
            let (account, _) = chat.add_offline_account(protocol, address, vec![upserted], cx);
            chat.select_account(account, cx);
        });
        app.update(&mut cx, |app, cx| {
            app.open_conversation(open, cx);
            assert_eq!(labels(app.call_menu(cx)), offered);
        });
    }
}

#[gpui::test]
fn own_sticker_packs_are_added_sent_and_removed(cx: &mut TestAppContext) {
    let (mut cx, app, chat, _rx, _dir, _id) = chat_fixture(cx);
    let ana = Conversation::new("ana@example.net", "Ana", ConversationKind::Direct);
    let conversation = ana.id.clone();
    let (account, rx) = chat.update(&mut cx, |chat, cx| {
        let upserted = BackendEvent::Room(RoomEvent::ConversationUpserted(ana));
        chat.add_offline_account(Protocol::Xmpp, "me@example.net", vec![upserted], cx)
    });
    chat.update(&mut cx, |chat, cx| chat.select_account(account.clone(), cx));
    app.update(&mut cx, |app, cx| {
        app.open_conversation(conversation.clone(), cx)
    });
    let mut message = Message::text("m1", "ana@example.net", "", 1);
    message.attachment = Some(Attachment {
        kind: AttachmentKind::Image,
        name: "👋".into(),
        sticker: true,
        sticker_pack: Some("p1".into()),
        ..Default::default()
    });
    chat.update(&mut cx, |chat, cx| {
        chat.apply_test_event(
            account.clone(),
            BackendEvent::Timeline(TimelineEvent::MessagesUpserted {
                conversation: conversation.clone(),
                messages: vec![message],
            }),
            cx,
        )
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| {
        app.open_message_menu("m1".into(), gpui::Point::default(), cx)
    });
    assert!(menu_labels(&app, &mut cx).contains(&"Add sticker pack".to_owned()));
    chat.update(&mut cx, |chat, _| {
        chat.add_sticker_pack("m1".into(), "p1".into())
    });

    // The pack arrives: that is said, and it is not offered again.
    let packs = |packs| {
        BackendEvent::Media(MediaEvent::ImagePacks {
            conversation: conversation.clone(),
            packs,
            can_create: true,
        })
    };
    let pack = caelum_core::ImagePack {
        id: "p1".into(),
        name: "Cats".into(),
        avatar: None,
        images: vec![caelum_core::PackImage {
            shortcode: "👋".into(),
            body: "👋".into(),
            key: "sticker-00".into(),
            emoticon: false,
            sticker: true,
        }],
        can_edit: true,
        everywhere: None,
    };
    let mut renamed = pack.clone();
    renamed.id = "p2".into();
    renamed.name = "Dogs".into();
    chat.update(&mut cx, |chat, cx| {
        chat.apply_test_event(account.clone(), packs(vec![pack]), cx);
        assert_eq!(
            chat.notice.as_deref(),
            Some("Added “Cats” to your stickers.")
        );
    });
    draw(&mut cx);
    assert!(!menu_labels(&app, &mut cx).contains(&"Add sticker pack".to_owned()));

    app.update_in(&mut cx, |app, window, cx| {
        app.toggle_emoji(super::emoji::EmojiTarget::Composer, window, cx);
        app.toggle_stickers(window, cx);
        assert_eq!(app.picker.rows.len(), 2);
        let packs = app.picker.packs.clone();
        app.edit_pack(packs.first(), window, cx);
    });
    draw(&mut cx);
    // The editor stays with the pack as its id changes with its name.
    chat.update(&mut cx, |chat, cx| {
        let replaced = MediaEvent::PackReplaced {
            from: "p1".into(),
            to: "p2".into(),
        };
        chat.apply_test_event(account.clone(), BackendEvent::Media(replaced), cx);
        chat.apply_test_event(account.clone(), packs(vec![renamed]), cx);
    });
    draw(&mut cx);
    app.update_in(&mut cx, |app, window, cx| {
        let editor = app.picker.editor.as_ref().expect("still open");
        assert_eq!(editor.pack.as_deref(), Some("p2"));
        app.start_renaming_picture("👋".into(), window, cx);
        let (_, field) = app
            .picker
            .editor
            .as_ref()
            .unwrap()
            .renaming
            .clone()
            .unwrap();
        field.update(cx, |field, cx| field.set_value("wave", window, cx));
    });
    draw(&mut cx);
    app.update(&mut cx, |app, cx| app.rename_picture(cx));
    draw(&mut cx);
    chat.update(&mut cx, |chat, _| {
        chat.send_sticker("p1".into(), "👋".into());
    });
    let media: Vec<BackendCommand> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    assert!(media.iter().any(|c| matches!(
        c,
        BackendCommand::Media(MediaCommand::AddStickerPack { message_id, .. }) if message_id == "m1"
    )));
    assert!(media.iter().any(|c| matches!(
        c,
        BackendCommand::Message(MessageCommand::SendSticker { pack, .. }) if pack == "p1"
    )));
    assert!(media.iter().any(|c| matches!(
        c,
        BackendCommand::Media(MediaCommand::ChangePack {
            pack,
            change: PackChange::RenamePicture { shortcode, to },
            ..
        }) if pack == "p2" && shortcode == "👋" && to == "wave"
    )));
    // Without packs the tab stays, to add some.
    chat.update(&mut cx, |chat, cx| {
        chat.apply_test_event(account.clone(), packs(Vec::new()), cx)
    });
    draw(&mut cx);
    app.update(&mut cx, |app, _| {
        assert!(app.picker.stickers && app.picker.rows.is_empty());
        assert!(app.picker.editor.is_none(), "its pack is gone");
    });
    app.update_in(&mut cx, |app, window, cx| app.edit_pack(None, window, cx));
    draw(&mut cx);
}

#[gpui::test]
fn a_passphrase_locks_the_accounts_from_the_settings(cx: &mut TestAppContext) {
    cx.update(gpui_base::init);
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage.clone(), cx));
    let told = Rc::new(std::cell::Cell::new(0));
    let hooks = PlatformHooks {
        passphrase_changed: Some(Rc::new({
            let told = told.clone();
            move || told.set(told.get() + 1)
        })),
        ..Default::default()
    };
    let (account, _rx) = chat.update(cx, |chat, cx| {
        chat.add_offline_account(Protocol::Xmpp, "me@example.net", Vec::new(), cx)
    });
    let mut panel = None;
    let window = cx.add_window(|window, cx| {
        let settings = cx.new(|cx| crate::settings::SettingsPanel::new(chat, hooks, window, cx));
        panel = Some(settings.clone());
        gpui_base::Root::new(settings, window, cx)
    });
    let panel = panel.unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    panel.update_in(&mut cx, |panel, window, cx| {
        panel.open(&account, window, cx)
    });
    draw(&mut cx);
    let mut set = |on: bool, fields: [&str; 3]| {
        panel.update_in(&mut cx, |panel, window, cx| {
            panel.try_passphrase(on, fields, window, cx)
        })
    };
    assert!(set(true, ["", "short", "short"]).is_err());
    assert!(set(true, ["", "long enough", "but different"]).is_err());
    assert!(!storage.has_passphrase() && told.get() == 0);
    assert!(set(true, ["", "long enough", "long enough"]).is_ok());
    assert!(storage.has_passphrase() && told.get() == 1);
    assert!(set(false, ["a wrong guess", "", ""]).is_err());
    assert!(storage.has_passphrase() && told.get() == 1);
    assert!(set(false, ["long enough", "", ""]).is_ok());
    assert!(!storage.has_passphrase() && told.get() == 2);
    draw(&mut cx);
}

#[gpui::test]
fn keywords_and_notification_defaults_are_set_from_the_settings(cx: &mut TestAppContext) {
    cx.update(gpui_base::init);
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    let (account, rx) = chat.update(cx, |chat, cx| {
        let defaults = caelum_core::NotifyDefaults {
            direct: Some(caelum_core::NotifyLevel::All),
            groups: None,
            keywords: vec!["garden".into()],
            all_off: false,
            alerts: vec![(
                caelum_core::NotifyAbout::Mention,
                caelum_core::Alert {
                    sound: true,
                    highlight: true,
                },
            )],
        };
        let defaults = BackendEvent::Account(caelum_core::AccountEvent::NotifyDefaults(defaults));
        chat.add_offline_account(Protocol::Matrix, "@me:example.org", vec![defaults], cx)
    });
    let mut panel = None;
    let window = cx.add_window(|window, cx| {
        let settings = cx.new(|cx| {
            crate::settings::SettingsPanel::new(chat.clone(), Default::default(), window, cx)
        });
        panel = Some(settings.clone());
        gpui_base::Root::new(settings, window, cx)
    });
    let panel = panel.unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    panel.update_in(&mut cx, |panel, window, cx| {
        panel.open(&account, window, cx)
    });
    draw(&mut cx);
    let keywords = || {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|c| match c {
                BackendCommand::Account(caelum_core::AccountCommand::SetKeyword {
                    keyword,
                    on,
                }) => Some((keyword, on)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    for typed in ["  ", " sea anemone "] {
        panel.update_in(&mut cx, |panel, window, cx| {
            panel.try_keyword(typed, window, cx)
        });
    }
    assert_eq!(keywords(), [("sea anemone".to_owned(), true)]);
}

#[gpui::test]
fn an_address_is_linked_from_the_settings(cx: &mut TestAppContext) {
    use caelum_core::{AccountCommand, AccountEvent, AddressKind, AddressStep, LinkedAddress};
    cx.update(gpui_base::init);
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    let (account, rx) = chat.update(cx, |chat, cx| {
        let page = BackendEvent::Account(AccountEvent::AccountPage(None));
        chat.add_offline_account(Protocol::Matrix, "@me:example.org", vec![page], cx)
    });
    let mut panel = None;
    let window = cx.add_window(|window, cx| {
        let settings = cx.new(|cx| {
            crate::settings::SettingsPanel::new(chat.clone(), Default::default(), window, cx)
        });
        panel = Some(settings.clone());
        gpui_base::Root::new(settings, window, cx)
    });
    let panel = panel.unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    panel.update_in(&mut cx, |panel, window, cx| {
        panel.open(&account, window, cx)
    });
    let sent = || std::iter::from_fn(|| rx.try_recv().ok()).collect::<Vec<_>>();
    assert!(
        sent()
            .iter()
            .any(|c| matches!(c, BackendCommand::Account(AccountCommand::ListAddresses)))
    );
    let enter = |cx: &mut VisualTestContext, typed: &str| {
        panel.update_in(cx, |panel, window, cx| panel.try_address(typed, window, cx));
        draw(cx);
    };
    enter(&mut cx, "0301234567");
    assert!(sent().is_empty());
    let linking = |cx: &mut VisualTestContext| {
        chat.update(cx, |chat, _| {
            chat.account(&account).unwrap().linking.clone()
        })
    };
    assert!(linking(&mut cx).error().is_some());
    enter(&mut cx, "me@example.org");
    let mail = LinkedAddress {
        kind: AddressKind::Email,
        address: "me@example.org".into(),
    };
    assert!(matches!(
        &sent()[..],
        [BackendCommand::Account(AccountCommand::AddAddress(a))] if *a == mail
    ));
    assert!(linking(&mut cx).is_working());
    for (event, done) in [
        (
            AccountEvent::AddressStep(AddressStep::Confirm {
                address: mail.clone(),
                code: false,
            }),
            false,
        ),
        (
            AccountEvent::AddressStep(AddressStep::Failed("Not yet.".into())),
            false,
        ),
        (AccountEvent::Addresses(Ok(vec![mail.clone()])), false),
        (AccountEvent::AddressStep(AddressStep::Done), true),
    ] {
        chat.update(&mut cx, |chat, cx| {
            chat.apply_test_event(account.clone(), BackendEvent::Account(event), cx)
        });
        draw(&mut cx);
        assert_eq!(linking(&mut cx) == crate::state::Linking::default(), done);
    }
}

#[gpui::test]
fn an_open_thread_is_followed_where_the_server_can(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.open_thread("$one".into(), window, cx)
    });
    let followed = |chat: &ChatState| chat.thread.as_ref().unwrap().followed;
    assert_eq!(chat.update(&mut cx, |chat, _| followed(chat)), None);
    for (root, now) in [("$one", Some(true)), ("$other", Some(true))] {
        chat.update(&mut cx, |chat, cx| {
            chat.apply_test_event(
                id.clone(),
                BackendEvent::Timeline(TimelineEvent::ThreadFollowed {
                    conversation: ConversationId("!a:example.org".into()),
                    root: root.into(),
                    followed: root == "$one",
                }),
                cx,
            );
            assert_eq!(followed(chat), now);
        });
        draw(&mut cx);
    }
    chat.update(&mut cx, |chat, _| chat.follow_thread(false));
    assert!(std::iter::from_fn(|| rx.try_recv().ok()).any(|c| matches!(
        c,
        BackendCommand::Thread(ThreadCommand::FollowThread { root, follow: false, .. })
            if root == "$one"
    )));
}

#[gpui::test]
fn message_keys_are_saved_under_a_passphrase_typed_twice(cx: &mut TestAppContext) {
    cx.update(gpui_base::init);
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    // As on Android, files are written aside and then moved.
    let moved = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let hooks = PlatformHooks {
        save_download: Some(std::sync::Arc::new({
            let moved = moved.clone();
            move |path: &std::path::Path, name: &str| {
                moved
                    .lock()
                    .unwrap()
                    .push((path.to_owned(), name.to_owned()));
                Ok("Downloads".to_owned())
            }
        })),
        ..Default::default()
    };
    let (account, rx) = chat.update(cx, |chat, cx| {
        let status = BackendEvent::Encryption(caelum_core::EncryptionEvent::Encryption(
            caelum_core::EncryptionStatus {
                device: caelum_core::DeviceTrust::Verified,
                recovery: caelum_core::RecoveryStatus::Enabled,
            },
        ));
        chat.add_offline_account(Protocol::Matrix, "@me:example.org", vec![status], cx)
    });
    let mut panel = None;
    let window = cx.add_window(|window, cx| {
        let settings =
            cx.new(|cx| crate::settings::SettingsPanel::new(chat.clone(), hooks, window, cx));
        panel = Some(settings.clone());
        gpui_base::Root::new(settings, window, cx)
    });
    let panel = panel.unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    panel.update_in(&mut cx, |panel, window, cx| {
        panel.open(&account, window, cx)
    });
    let exports = || {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|c| match c {
                BackendCommand::Encryption(caelum_core::EncryptionCommand::ExportKeys {
                    path,
                    passphrase,
                }) => Some((path, passphrase)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let try_export = |cx: &mut VisualTestContext, first: &str, again: &str| {
        panel.update_in(cx, |panel, window, cx| {
            panel.try_export(first, again, window, cx)
        });
        draw(cx);
    };
    try_export(&mut cx, "long enough", "but different");
    try_export(&mut cx, "short", "short");
    assert!(exports().is_empty());
    try_export(&mut cx, "long enough", "long enough");
    let [(path, passphrase)] = &exports()[..] else {
        panic!("one export")
    };
    assert_eq!(passphrase, "long enough");
    chat.update(&mut cx, |chat, cx| {
        let done = caelum_core::EncryptionEvent::KeysExported(Ok(path.clone()));
        chat.apply_test_event(account.clone(), BackendEvent::Encryption(done), cx)
    });
    draw(&mut cx);
    assert_eq!(
        *moved.lock().unwrap(),
        [(path.clone(), "anemo-keys.txt".to_owned())]
    );
}

/// How often each pane was drawn: the window, the list beside it, the
/// messages and the members.
fn drawn(app: &Entity<CaelumApp>, cx: &mut VisualTestContext) -> [usize; 4] {
    app.read_with(cx, |app, cx| {
        let panes = &app.panes;
        [
            &panes.window,
            &panes.wide_side,
            &panes.timeline,
            &panes.members,
        ]
        .map(|pane| pane.read(cx).drawn)
    })
}

/// A wide window on a room of `count` members, with one's picture each.
fn crowded_room(
    count: usize,
    chat: &Entity<ChatState>,
    id: &AccountId,
    cx: &mut VisualTestContext,
) {
    cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(800.)));
    chat.update(cx, |chat, cx| {
        let members = (0..count)
            .map(|n| caelum_core::Member {
                avatar: Some(format!("mxc://example.org/{n}")),
                ..caelum_core::Member::new(format!("@m{n}:example.org"), format!("Member {n}"))
            })
            .collect();
        let event = BackendEvent::Room(RoomEvent::Members {
            conversation: ConversationId("!a:example.org".into()),
            members,
        });
        chat.apply_test_event(id.clone(), event, cx);
    });
    draw(cx);
}

/// Lets the fades and slides that opening the room began come to rest, by
/// the test's clock and the system's.
fn settle(cx: &mut VisualTestContext) {
    std::thread::sleep(Duration::from_millis(400));
    cx.executor().advance_clock(Duration::from_millis(400));
    cx.update(|window, cx| window.simulate_next_frame(cx));
    draw(cx);
    draw(cx);
}

/// Draws the next frame of what is animating.
fn frame(cx: &mut VisualTestContext) {
    std::thread::sleep(Duration::from_millis(5));
    cx.update(|window, cx| assert!(window.simulate_next_frame(cx) > 0));
    draw(cx);
}

#[gpui::test]
fn what_moves_by_itself_leaves_the_other_panes_alone(cx: &mut TestAppContext) {
    let (mut cx, app, chat, _rx, _dir, id) = chat_fixture(cx);
    crowded_room(20, &chat, &id, &mut cx);
    settle(&mut cx);

    let before = drawn(&app, &mut cx);
    chat.update(&mut cx, |chat, cx| {
        let event = BackendEvent::Timeline(TimelineEvent::Typing {
            conversation: ConversationId("!a:example.org".into()),
            users: vec!["Ana".into()],
        });
        chat.apply_test_event(id.clone(), event, cx);
    });
    draw(&mut cx);
    let changed = drawn(&app, &mut cx);
    for (before, now) in before.iter().zip(changed) {
        assert!(now > *before, "a change draws every pane");
    }
    for _ in 0..3 {
        frame(&mut cx);
    }
    let after = drawn(&app, &mut cx);
    assert!(after[0] >= changed[0] + 3, "the dots move");
    assert_eq!(after[1..], changed[1..]);
}

#[gpui::test]
fn a_hovered_row_draws_only_its_pane(cx: &mut TestAppContext) {
    let (mut cx, app, chat, _rx, _dir, id) = chat_fixture(cx);
    crowded_room(20, &chat, &id, &mut cx);
    settle(&mut cx);
    let before = drawn(&app, &mut cx);
    // Down the conversation list.
    for y in (100..260).step_by(10) {
        cx.simulate_mouse_move(
            gpui::point(gpui::px(200.), gpui::px(y as f32)),
            None,
            gpui::Modifiers::default(),
        );
        draw(&mut cx);
    }
    let after = drawn(&app, &mut cx);
    assert!(after[1] > before[1], "the row lights up");
    assert_eq!(after[2..], before[2..]);
}

#[gpui::test]
fn only_members_in_sight_are_built_and_pictured(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    crowded_room(5000, &chat, &id, &mut cx);
    draw(&mut cx);
    let asked = |rx: &async_channel::Receiver<BackendCommand>| {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|cmd| match cmd {
                BackendCommand::Media(MediaCommand::FetchAvatar(key)) => Some(key),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let first = asked(&rx);
    assert!((10..60).contains(&first.len()), "{}", first.len());
    assert!(first.contains(&"mxc://example.org/0".to_owned()));
    // Each once.
    app.update(&mut cx, |_, cx| cx.notify());
    draw(&mut cx);
    assert_eq!(asked(&rx), Vec::<String>::new());

    // Nor are they while one's actions show between them.
    app.update(&mut cx, |app, cx| {
        app.open.member = Some("@m4000:example.org".into());
        cx.notify();
    });
    draw(&mut cx);
    assert!(asked(&rx).len() < 60);
    let handle = app.read_with(&cx, |app, _| app.members_keep.handle.clone());
    assert!(
        handle.max_offset().y > gpui::px(4900. * 44.),
        "room for all"
    );
    let scroll_to = |row: f32, cx: &mut VisualTestContext| {
        handle.set_offset(gpui::point(gpui::px(0.), gpui::px(-row * 44.)));
        app.update(cx, |_, cx| cx.notify());
        draw(cx);
    };
    scroll_to(3000., &mut cx);
    let there = asked(&rx);
    assert!((10..60).contains(&there.len()), "{}", there.len());
    let near = |key: &String| {
        let n: usize = key.rsplit('/').next().unwrap().parse().unwrap();
        (2950..3050).contains(&n)
    };
    assert!(there.iter().all(near), "{there:?}");
}

/// Where the platform leaves showing the camera to the UI, a layer over
/// everything has it, until the platform says it closed.
#[gpui::test]
fn the_camera_shows_over_the_window_until_it_closes(cx: &mut TestAppContext) {
    use crate::CameraShows;
    cx.update(gpui_base::init);
    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    let (_scanned, scanned) = async_channel::unbounded();
    let (show, shows) = async_channel::unbounded();
    let closes = Rc::new(std::cell::Cell::new(0));
    let counted = closes.clone();
    let hooks = PlatformHooks {
        qr_scanner: Some(crate::QrScanner {
            open: std::sync::Arc::new(|| Ok(())),
            scanned,
            view: Some(crate::CameraView {
                shows,
                close: Rc::new(move || counted.set(counted.get() + 1)),
            }),
            is_there: None,
        }),
        ..Default::default()
    };
    let mut view = None;
    let window = cx.add_window(|window, cx| {
        let app = cx.new(|cx| CaelumApp::new(chat.clone(), hooks, window, cx));
        view = Some(app.clone());
        gpui_base::Root::new(app, window, cx)
    });
    let app = view.unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    let tell = |cx: &mut VisualTestContext, what: CameraShows| {
        show.try_send(what).unwrap();
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        app.read_with(cx, |app, _| app.camera.is_some())
    };
    let picture = || {
        CameraShows::Picture(crate::VideoFrame {
            width: 2,
            height: 1,
            bgra: vec![255; 8],
        })
    };
    // A late picture opens nothing.
    assert!(!tell(&mut cx, picture()));
    assert!(tell(&mut cx, CameraShows::Starting));
    for _ in 0..3 {
        assert!(tell(&mut cx, picture()));
    }
    cx.dispatch_action(super::Dismiss);
    assert_eq!(closes.get(), 1);
    assert!(tell(&mut cx, CameraShows::Problem("It broke.".into())));
    assert!(!tell(&mut cx, CameraShows::Closed));
}

/// The window closes and opens again while the accounts go on, and what the
/// user does with notifications meanwhile counts.
#[gpui::test]
fn the_app_goes_on_without_its_window(cx: &mut TestAppContext) {
    use crate::{NotificationAction, Notifier, RunningHooks, RunningState};

    #[derive(Default)]
    struct Shown(std::cell::RefCell<Vec<String>>);
    impl Notifier for Shown {
        fn show(&self, _: &str, notification: &caelum_core::Notification, _: &mut gpui::App) {
            self.0.borrow_mut().push(notification.title.clone());
        }
        fn dismiss(&self, tag: &str, _: &mut gpui::App) {
            self.0
                .borrow_mut()
                .push(format!("no {}", tag.replace('\n', " ")));
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let storage = Storage::new(dir.path(), false).unwrap();
    let notifier = Rc::new(Shown::default());
    let (answer, answers) = async_channel::unbounded();
    let told = Rc::new(std::cell::Cell::new(false));
    let hooks = PlatformHooks {
        notifier: Some(notifier.clone()),
        notification_actions: Some(answers),
        running: Some(RunningHooks {
            state: Rc::new(|| RunningState {
                after_close: true,
                ..Default::default()
            }),
            set_after_close: Rc::new(|_| Ok(())),
            set_at_login: Rc::new(|_| Ok(())),
            closed: Rc::new(move || !told.replace(true)),
        }),
        ..Default::default()
    };
    cx.update(|cx| {
        crate::init(cx);
        crate::open_main_window(storage, hooks, false, cx).detach();
    });
    cx.run_until_parked();
    let window = cx.windows()[0];
    let chat = cx.update(|cx| crate::main_window::chat(cx));
    let bo = Conversation::new("bo@example.net", "Bo", ConversationKind::Direct);
    let bo_id = bo.id.clone();
    let (account, commands) = chat.update(cx, |chat, cx| {
        chat.add_offline_account(
            Protocol::Xmpp,
            "me@example.net",
            vec![BackendEvent::Room(RoomEvent::ConversationUpserted(bo))],
            cx,
        )
    });
    let notify = |cx: &mut TestAppContext| {
        let said =
            caelum_core::Notification::new(bo_id.clone(), "Bo", None, "Are you there?", false);
        chat.update(cx, |_, cx| {
            cx.emit(crate::state::ChatEvent::Notify(account.clone(), said))
        });
        cx.run_until_parked();
        std::mem::take(&mut *notifier.0.borrow_mut())
    };
    cx.run_until_parked();
    notifier.0.borrow_mut().clear();
    assert_eq!(notify(cx), ["Bo"]);

    chat.update(cx, |chat, cx| chat.set_window_active(true, cx));
    window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert!(cx.windows().is_empty());
    assert_eq!(
        std::mem::take(&mut *notifier.0.borrow_mut()),
        ["Anemo is still running"]
    );
    let alone = std::iter::from_fn(|| commands.try_recv().ok())
        .any(|c| matches!(c, BackendCommand::SetInForeground(false)));
    assert!(alone, "nobody sees the messages");
    assert_eq!(notify(cx), ["Bo"]);

    let tag = caelum_core::notification_tag(&account, &bo_id, None);
    answer
        .try_send((tag.clone(), NotificationAction::MarkRead))
        .unwrap();
    cx.run_until_parked();
    assert!(cx.windows().is_empty());
    let read = std::iter::from_fn(|| commands.try_recv().ok()).any(|c| {
        matches!(
            c,
            BackendCommand::Conversation(ConversationCommand::MarkNotificationRead { .. })
        )
    });
    assert!(read);

    // Opening it brings the window back with the conversation.
    answer.try_send((tag, NotificationAction::Open)).unwrap();
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
    chat.read_with(cx, |chat, _| assert!(chat.is_open(&account, &bo_id)));
    notifier.0.borrow_mut().clear();
    assert_eq!(notify(cx), ["Bo"], "once, not from the old window too");

    // The second time the user knows.
    let window = cx.windows()[0];
    window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert!(notifier.0.borrow().is_empty());
}

/// Draws the window and clicks the button `id`.
#[track_caller]
fn press(cx: &mut VisualTestContext, id: &str) {
    draw(cx);
    let at = shown(cx, id).unwrap_or_else(|| panic!("{id} is not on the screen"));
    cx.simulate_click(at.center(), gpui::Modifiers::default());
    draw(cx);
}

/// Where the button `id` was drawn, if it was.
fn shown(cx: &mut VisualTestContext, id: &str) -> Option<Bounds<Pixels>> {
    // GPUI takes names that live as long as the program.
    cx.debug_bounds(id.to_owned().leak())
}

fn conversation_commands(rx: &async_channel::Receiver<BackendCommand>) -> Vec<ConversationCommand> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|command| match command {
            BackendCommand::Conversation(command) => Some(command),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn a_rows_menu_acts_on_it_without_opening_it(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, _id) = chat_fixture(cx);
    let [a, b] = ["!a:example.org", "!b:example.org"].map(|id| ConversationId(id.into()));
    let open = |cx: &mut VisualTestContext, id: &ConversationId| {
        let at = gpui::point(gpui::px(120.), gpui::px(200.));
        app.update(cx, |app, cx| app.open_row_menu(id.clone(), at, cx));
    };
    let menu =
        |cx: &VisualTestContext| app.read_with(cx, |app, _| app.open.menu.map(|(kind, _)| kind));
    open(&mut cx, &b);
    press(&mut cx, "row-unread");
    assert!(matches!(
        &conversation_commands(&rx)[..],
        [ConversationCommand::SetMarkedUnread { conversation, unread: true }]
            if *conversation == b
    ));
    assert_eq!(menu(&cx), None);
    open(&mut cx, &b);
    press(&mut cx, "row-favourite");
    assert!(matches!(
        &conversation_commands(&rx)[..],
        [ConversationCommand::SetTag { conversation, tag: caelum_core::ConversationTag::Favourite, on: true }]
            if *conversation == b
    ));

    // Two of its lines lead further in the same menu, and back.
    open(&mut cx, &b);
    press(&mut cx, "row-notify");
    assert_eq!(menu(&cx), Some(MenuKind::RowNotify));
    press(&mut cx, "row-notify-back");
    assert_eq!(menu(&cx), Some(MenuKind::Row));
    press(&mut cx, "row-notify");
    press(&mut cx, "row-notify-Off");
    assert!(matches!(
        &conversation_commands(&rx)[..],
        [ConversationCommand::SetNotify { conversation, level: caelum_core::NotifyLevel::Off }]
            if *conversation == b
    ));
    open(&mut cx, &b);
    press(&mut cx, "row-leave");
    assert!(conversation_commands(&rx).is_empty(), "it asks first");
    press(&mut cx, "row-leave-confirm");
    assert!(matches!(
        &conversation_commands(&rx)[..],
        [ConversationCommand::LeaveConversation(left)] if *left == b
    ));
    assert_eq!(
        chat.read_with(&cx, |chat, _| chat.active_conversation.clone()),
        Some(a.clone())
    );

    // The open one would be read again at once, so it closes.
    open(&mut cx, &a);
    press(&mut cx, "row-unread");
    assert_eq!(
        chat.read_with(&cx, |chat, _| chat.active_conversation.clone()),
        None
    );
}

#[gpui::test]
fn a_right_click_or_a_held_touch_opens_a_rows_menu(cx: &mut TestAppContext) {
    let (mut cx, app, chat, _rx, _dir, _id) = chat_fixture(cx);
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
    draw(&mut cx);
    let open = chat.read_with(&cx, |chat, _| chat.active_conversation.clone());
    let menus = |cx: &mut VisualTestContext,
                 ask: &dyn Fn(&mut VisualTestContext, gpui::Point<Pixels>)| {
        let mut rows = Vec::new();
        // Down the conversation list.
        for y in (60..400).step_by(10) {
            ask(cx, gpui::point(gpui::px(200.), gpui::px(y as f32)));
            draw(cx);
            app.update(cx, |app, cx| {
                if let Some((MenuKind::Row, _)) = app.open.menu.take() {
                    rows.extend(app.menu_row.clone().map(|id| id.0));
                }
                cx.notify();
            });
            draw(cx);
        }
        rows.dedup();
        rows
    };
    let both = ["!a:example.org", "!b:example.org"];
    let clicked = menus(&mut cx, &|cx, position| {
        let button = gpui::MouseButton::Right;
        cx.simulate_mouse_down(position, button, gpui::Modifiers::default());
        cx.simulate_mouse_up(position, button, gpui::Modifiers::default());
    });
    assert_eq!(clicked, both);
    let held = menus(&mut cx, &|cx, position| {
        cx.simulate_mouse_move(position, None, gpui::Modifiers::default());
        cx.simulate_event(gpui::LongPressEvent {
            phase: gpui::TouchPhase::Started,
            start_position: position,
            position,
        });
    });
    assert_eq!(held, both);
    // Neither opened a conversation.
    chat.read_with(&cx, |chat, _| assert_eq!(chat.active_conversation, open));
}

#[gpui::test]
fn a_page_of_rooms_gives_the_conversation_back(cx: &mut TestAppContext) {
    let (mut cx, app, chat, _rx, _dir, _id) = chat_fixture(cx);
    let [a, b] = ["!a:example.org", "!b:example.org"].map(|id| ConversationId(id.into()));
    let state = |cx: &VisualTestContext| {
        chat.read_with(cx, |chat, _| {
            (chat.active_conversation.clone(), chat.page_open())
        })
    };
    let browse = |cx: &mut VisualTestContext| {
        app.update_in(cx, |app, window, cx| app.open_directory(window, cx));
        draw(cx);
    };
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
    browse(&mut cx);
    assert_eq!(state(&cx), (None, true));
    press(&mut cx, "page-close");
    assert_eq!(state(&cx), (Some(a.clone()), false));

    // Beside the list, choosing another conversation ends the page.
    browse(&mut cx);
    app.update(&mut cx, |app, cx| app.open_conversation(b.clone(), cx));
    draw(&mut cx);
    assert_eq!(state(&cx), (Some(b.clone()), false));

    // On a phone, one opened from the page leads back to it, and the page
    // to the list.
    cx.simulate_resize(gpui::size(gpui::px(390.), gpui::px(800.)));
    app.update_in(&mut cx, |app, window, cx| app.back(window, cx));
    browse(&mut cx);
    app.update(&mut cx, |app, cx| app.open_conversation(b.clone(), cx));
    draw(&mut cx);
    assert_eq!(state(&cx), (Some(b), true));
    for left in [(None, true), (None, false)] {
        app.update_in(&mut cx, |app, window, cx| app.system_back(window, cx));
        draw(&mut cx);
        assert_eq!(state(&cx), left);
    }
}

#[gpui::test]
fn details_and_members_are_tabs_of_one_panel(cx: &mut TestAppContext) {
    let (mut cx, app, chat, _rx, _dir, id) = chat_fixture(cx);
    crowded_room(3, &chat, &id, &mut cx);
    let side = |cx: &mut VisualTestContext| {
        app.update_in(cx, |app, window, cx| {
            app.side_shown(crate::zoom::viewport_width(window), cx)
        })
    };
    // Where there is room, the members show without being asked for.
    assert_eq!(side(&mut cx), Some(SideTab::Members));
    press(&mut cx, "side-info");
    assert_eq!(side(&mut cx), Some(SideTab::Info));
    press(&mut cx, "side-members");
    assert_eq!(side(&mut cx), Some(SideTab::Members));
    press(&mut cx, "info-close");
    assert_eq!(side(&mut cx), None);

    // On a phone, the panel is a screen of its own, only when asked for.
    cx.simulate_resize(gpui::size(gpui::px(390.), gpui::px(800.)));
    draw(&mut cx);
    app.update_in(&mut cx, |app, window, cx| {
        app.show_members = true;
        assert_eq!(
            app.side_shown(crate::zoom::viewport_width(window), cx),
            None
        );
        app.toggle_details(window, cx);
    });
    press(&mut cx, "side-members");
    assert_eq!(side(&mut cx), Some(SideTab::Members));
    press(&mut cx, "info-back");
    assert_eq!(side(&mut cx), None);
    assert!(chat.read_with(&cx, |chat, _| chat.active_conversation.is_some()));
}

/// The details of the open room, for someone who may change all of it.
fn changeable_room() -> caelum_core::ConversationDetails {
    caelum_core::ConversationDetails {
        conversation: ConversationId("!a:example.org".into()),
        can_rename: true,
        can_set_topic: true,
        room: Some(caelum_core::RoomSettings {
            can_change_aliases: true,
            can_change_join_rule: true,
            can_upgrade: true,
            version: "10".into(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[gpui::test]
fn room_settings_are_left_page_by_page_on_a_phone(cx: &mut TestAppContext) {
    let (mut cx, app, chat, rx, _dir, id) = chat_fixture(cx);
    let event = BackendEvent::Room(RoomEvent::Details(changeable_room()));
    chat.update(&mut cx, |chat, cx| chat.apply_test_event(id, event, cx));
    let state = |cx: &VisualTestContext| {
        app.read_with(cx, |app, _| {
            (app.open.show_settings, app.open.settings_page)
        })
    };
    for (width, steps) in [(1200., 1), (390., 2)] {
        cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(800.)));
        app.update_in(&mut cx, |app, window, cx| {
            app.open_room_settings(window, cx)
        });
        press(&mut cx, "room-settings-page-Advanced");
        assert_eq!(state(&cx), (true, Some(RoomPage::Advanced)));
        for step in 1..=steps {
            app.update_in(&mut cx, |app, window, cx| app.system_back(window, cx));
            draw(&mut cx);
            assert_eq!(state(&cx).0, step < steps, "step {step} at {width}");
        }
    }

    // The name is there to change, and saved from its page.
    app.update_in(&mut cx, |app, window, cx| {
        app.open_room_settings(window, cx);
        app.show_room_page(Some(RoomPage::General), cx);
        assert_eq!(app.fields.rename.read(cx).value().as_ref(), "A");
        app.fields
            .rename
            .update(cx, |s, cx| s.set_value("Garden", window, cx));
    });
    room_commands(&rx);
    press(&mut cx, "rename-submit");
    assert!(matches!(
        &room_commands(&rx)[..],
        [RoomCommand::Rename { name, .. }] if name == "Garden"
    ));
}

#[gpui::test]
fn settings_open_from_the_gear_and_lead_on(cx: &mut TestAppContext) {
    let (mut cx, app, _chat, _rx, _dir, _id) = chat_fixture(cx);
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
    let target = |cx: &VisualTestContext| app.read_with(cx, |app, cx| app.back_target(cx));
    press(&mut cx, "open-settings");
    assert_eq!(target(&cx), Some(BackTarget::Settings));
    for page in ["Privacy and security", "Sessions", "Account", "Profile"] {
        press(&mut cx, &format!("settings-page-{page}"));
    }
    press(&mut cx, "settings-close");
    assert_ne!(target(&cx), Some(BackTarget::Settings));

    // On a phone they open with the list of pages, which Back returns to.
    cx.simulate_resize(gpui::size(gpui::px(390.), gpui::px(800.)));
    app.update_in(&mut cx, |app, window, cx| app.back(window, cx));
    press(&mut cx, "open-settings");
    press(&mut cx, "settings-page-Sessions");
    assert!(shown(&mut cx, "settings-page-Profile").is_none());
    press(&mut cx, "settings-back");
    assert!(shown(&mut cx, "settings-page-Profile").is_some());
    press(&mut cx, "settings-back");
    assert_ne!(target(&cx), Some(BackTarget::Settings));
}

#[gpui::test]
fn every_new_conversation_starts_at_the_pencil(cx: &mut TestAppContext) {
    let (mut cx, app, chat, _rx, _dir, _id) = chat_fixture(cx);
    let target = |cx: &VisualTestContext| app.read_with(cx, |app, cx| app.back_target(cx));
    for item in [
        "menu-contact",
        "menu-join",
        "menu-create",
        "menu-create-space",
    ] {
        press(&mut cx, "new-chat");
        press(&mut cx, item);
        assert_eq!(target(&cx), Some(BackTarget::AddBox), "{item}");
        app.update_in(&mut cx, |app, window, cx| app.system_back(window, cx));
        draw(&mut cx);
        assert_ne!(target(&cx), Some(BackTarget::AddBox), "{item}");
    }
    press(&mut cx, "new-chat");
    press(&mut cx, "menu-directory");
    assert!(chat.read_with(&cx, |chat, _| chat.directory.is_some()));
    // Whoever has no address to join is shown there, too.
    press(&mut cx, "page-close");
    press(&mut cx, "new-chat");
    press(&mut cx, "menu-join");
    press(&mut cx, "add-box-browse");
    assert!(chat.read_with(&cx, |chat, _| chat.directory.is_some()));
    assert_ne!(target(&cx), Some(BackTarget::AddBox));
}
