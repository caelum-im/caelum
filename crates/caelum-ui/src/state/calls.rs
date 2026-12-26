// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Calls: who rings, and the call that goes on. It goes on without the
//! window too.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use caelum_call::View;
use caelum_core::{
    AccountHandle, AccountId, CallCommand, CallEnd, CallEvent, CallId, CallMember, ConversationId,
    ConversationKind, IncomingCall, KeyTrust, Voucher, call_thread, called, notification_tag,
};
use gpui::{Context, Task};
use web_time::Instant;

use super::ChatState;
use crate::{CallDevice, InCall};

/// The calls of all accounts.
#[derive(Default)]
pub struct Calls {
    pub device: Option<Rc<dyn CallDevice>>,
    /// The call the user is in.
    pub current: Option<Current>,
    /// Those who wait for an answer.
    pub ringing: Vec<Ringing>,
    /// What the user answered to a call that does not ring here yet, until
    /// it has to be over.
    expected: Option<(CallId, Answer, Task<()>)>,
    /// Who is in the calls that go on in conversations, by name.
    ongoing: HashMap<(AccountId, ConversationId), Vec<String>>,
}

pub struct Ringing {
    pub account: AccountId,
    pub call: IncomingCall,
    sending: Sending,
}

/// What the other side has on.
#[derive(Clone, Copy)]
struct Sending {
    sound: bool,
    pictures: bool,
    /// A screen beside the camera's pictures.
    screen: bool,
}

impl Default for Sending {
    fn default() -> Self {
        Self {
            sound: true,
            pictures: false,
            screen: false,
        }
    }
}

/// What the user does about someone who calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Take,
    Decline,
}

/// How long a call may take to ring here that the user answered already:
/// the account has to connect.
const EXPECTED_WITHIN: Duration = Duration::from_secs(20);

/// How far a call got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Calling,
    /// The other side's device rings.
    Ringing,
    Connecting,
    On,
    /// Nothing arrives, which may pass.
    Interrupted,
}

/// Whether the user's camera or their screen shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shows {
    Off,
    /// Once it is on, or the user chose.
    Starting,
    On,
}

/// What connects the user to the others.
enum Engine {
    /// To the one other device.
    Two(caelum_call::Call),
    /// To the servers everyone sends to.
    Group(caelum_call::Group),
}

impl Engine {
    fn own(&self) -> &Arc<View> {
        match self {
            Self::Two(call) => call.own(),
            Self::Group(group) => group.own(),
        }
    }

    fn problem(&self) -> Option<String> {
        match self {
            Self::Two(call) => call.problem(),
            Self::Group(group) => group.problem(),
        }
    }

    fn set_sound(&self, on: bool) {
        match self {
            Self::Two(call) => call.set_sound(on),
            Self::Group(group) => group.set_sound(on),
        }
    }

    fn set_camera(&self, on: bool) {
        match self {
            Self::Two(call) => call.set_camera(on),
            Self::Group(group) => group.set_camera(on),
        }
    }

    fn set_screen(&self, on: bool) {
        match self {
            Self::Two(call) => call.set_screen(on),
            Self::Group(group) => group.set_screen(on),
        }
    }
}

/// The call the user is in.
pub struct Current {
    pub account: AccountId,
    pub id: CallId,
    pub conversation: ConversationId,
    /// Who or what it is with.
    pub name: String,
    pub phase: Phase,
    /// It is everyone's in a group, so it goes on with nobody else there.
    pub group: bool,
    /// Since when they talk.
    pub since: Option<Instant>,
    pub muted: bool,
    pub camera: Shows,
    pub screen: Shows,
    /// What plays there goes out too.
    pub screen_sounds: bool,
    /// This device has a way to share a screen.
    pub can_share: bool,
    theirs: Sending,
    /// What says who it is with, once known, where the protocol tells.
    pub vouched: Option<Voucher>,
    /// This side called.
    calls: bool,
    handle: AccountHandle,
    engine: Option<Engine>,
    /// The connection to a server works, whoever else is there.
    connected: bool,
    /// Who is in it, where a server connects them.
    members: Vec<CallMember>,
    _follow: Option<Task<()>>,
}

/// Someone else in a call.
pub struct Person {
    /// Names them in the call.
    pub id: String,
    /// Chooses their colour, as elsewhere.
    pub address: String,
    pub name: String,
    pub avatar: Option<String>,
    pub muted: bool,
    /// Their camera is on.
    pub pictures: bool,
    pub level: f32,
    pub view: Option<Arc<View>>,
    /// The screen they share beside their camera's pictures.
    pub screen: Option<Arc<View>>,
}

impl Person {
    pub fn shows(&self) -> bool {
        self.pictures || self.screen.is_some()
    }
}

impl Current {
    /// What the user shows the others: their screen, or what the camera sees.
    pub fn own_view(&self) -> Option<&Arc<View>> {
        let engine = self.engine.as_ref().filter(|_| self.shows());
        engine.map(|engine| engine.own())
    }

    fn shows(&self) -> bool {
        self.camera == Shows::On || self.screen == Shows::On
    }

    /// There is something that a screen can be shared through.
    pub fn is_made(&self) -> bool {
        self.engine.is_some() || cfg!(feature = "demo")
    }

    /// What does not work, for the user.
    pub fn problem(&self) -> Option<String> {
        self.engine.as_ref()?.problem()
    }

    /// It goes on once this side is connected, and someone else is there.
    fn settle(&mut self, now: Instant) {
        let there = self.group || self.members.iter().any(|member| !member.own);
        if self.connected && there {
            self.phase = Phase::On;
            self.since.get_or_insert(now);
        }
    }

    fn tell_sending(&self) {
        let screen = self.screen == Shows::On;
        // Clients may play nothing of a sound that is said to be muted.
        let sounds = screen && self.screen_sounds;
        let command = CallCommand::SetSending {
            call: self.id.clone(),
            sound: !self.muted || sounds,
            pictures: self.camera == Shows::On,
            screen,
        };
        self.handle.send(command);
    }
}

/// What the user should know of who could listen in to a call.
pub(crate) fn warning(vouched: Voucher) -> Option<&'static str> {
    match vouched {
        Voucher::Servers => Some("Without OMEMO: servers could listen in"),
        Voucher::Key(KeyTrust::Undecided | KeyTrust::Untrusted) => {
            Some("From a device you do not trust")
        }
        Voucher::Key(KeyTrust::Verified | KeyTrust::Blind) => None,
    }
}

impl ChatState {
    pub(crate) fn set_call_device(&mut self, device: Option<Rc<dyn CallDevice>>) {
        self.calls.device = device;
    }

    /// Whether the user can call in this conversation, and others can answer.
    pub fn can_call(&self, account: &AccountId, conversation: &ConversationId) -> bool {
        let Some(account) = self.account(account) else {
            return false;
        };
        let Some(conversation) = account.conversations.get(conversation) else {
            return false;
        };
        let group = conversation.kind == caelum_core::ConversationKind::Group;
        self.calls.device.is_some()
            && !conversation.pending()
            && (!group || account.protocol.capabilities().group_calls)
    }

    /// Whether the user can also choose the older kind of call there.
    pub fn offers_legacy_calls(&self) -> bool {
        let open = self.active_conversation.as_ref();
        let open = self.active().zip(open);
        let open = open.and_then(|(account, id)| account.conversations.get(id));
        open.is_some_and(|open| open.kind == ConversationKind::Direct)
            && self.capabilities().legacy_calls
    }

    /// Who is in the call that goes on in the open conversation, unless the
    /// user is in it with this device.
    pub fn ongoing_call(&self) -> &[String] {
        let open = self.active_account.as_ref();
        let Some(open) = open.zip(self.active_conversation.as_ref()) else {
            return &[];
        };
        let current = self.calls.current.as_ref();
        if current.is_some_and(|call| (&call.account, &call.conversation) == open) {
            return &[];
        }
        let ongoing = self.calls.ongoing.iter();
        ongoing
            .filter(|((account, conversation), _)| (account, conversation) == open)
            .map(|(_, names)| &names[..])
            .next()
            .unwrap_or_default()
    }

    /// Calls those of the open conversation, or joins the call that goes on
    /// there.
    pub fn start_call(&mut self, video: bool, legacy: bool, cx: &mut Context<Self>) {
        let (Some(account), Some(conversation)) = (
            self.active_account.clone(),
            self.active_conversation.clone(),
        ) else {
            return;
        };
        if self.calls.current.is_some() || !self.can_call(&account, &conversation) {
            return;
        }
        let id = CallId::generate();
        self.enter_call(account, id.clone(), conversation.clone(), video, true, cx);
        if let Some(call) = &self.calls.current {
            call.handle.send(CallCommand::Start {
                call: id,
                conversation,
                video,
                legacy,
            });
        }
    }

    fn enter_call(
        &mut self,
        account: AccountId,
        id: CallId,
        conversation: ConversationId,
        video: bool,
        calls: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(own) = self.account(&account) else {
            return;
        };
        let handle = own.handle.clone();
        let known = own.conversations.get(&conversation);
        let name = known.map_or_else(|| conversation.0.clone(), |c| c.name.clone());
        let group = known.is_some_and(|c| c.kind == ConversationKind::Group);
        let device = self.calls.device.as_ref();
        let can_share = device.is_some_and(|device| device.can_share_screen());
        self.calls.current = Some(Current {
            account,
            id,
            conversation,
            name,
            phase: match calls && !group {
                true => Phase::Calling,
                false => Phase::Connecting,
            },
            group,
            since: None,
            muted: false,
            camera: match video {
                true => Shows::Starting,
                false => Shows::Off,
            },
            screen: Shows::Off,
            screen_sounds: false,
            can_share,
            theirs: Sending::default(),
            vouched: None,
            calls,
            handle,
            engine: None,
            connected: false,
            members: Vec::new(),
            _follow: None,
        });
        self.tell_device();
        cx.notify();
    }

    /// Takes a call that rings, with the camera on if `video`, and ends the
    /// one going on.
    pub fn answer_call(&mut self, id: &CallId, video: bool, cx: &mut Context<Self>) {
        let Some(ringing) = self.stop_ringing(id, cx) else {
            return;
        };
        self.hang_up(cx);
        self.enter_call(
            ringing.account,
            ringing.call.call,
            ringing.call.conversation,
            video,
            false,
            cx,
        );
        if let Some(call) = &mut self.calls.current {
            call.theirs = ringing.sending;
            call.handle.send(CallCommand::Accept(id.clone()));
            call.tell_sending();
        }
    }

    /// The user answered from a call's notification: its conversation opens
    /// too.
    pub fn notification_answered(
        &mut self,
        account: AccountId,
        conversation: ConversationId,
        thread: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = thread.as_deref().and_then(called) {
            self.answer_or_wait(id, Answer::Take, cx);
        }
        self.notification_opened(account, conversation, None, cx);
    }

    /// The user answered with the device locked, where nobody is to see the
    /// conversation.
    pub fn notification_taken(&mut self, thread: Option<String>, cx: &mut Context<Self>) {
        if let Some(id) = thread.as_deref().and_then(called) {
            self.answer_or_wait(id, Answer::Take, cx);
        }
    }

    /// The user turned the microphone off or on where the platform shows the
    /// call.
    pub fn notification_muted(
        &mut self,
        thread: Option<String>,
        muted: bool,
        cx: &mut Context<Self>,
    ) {
        let id = thread.as_deref().and_then(called);
        if id.is_some() && self.calls.current.as_ref().map(|c| &c.id) == id.as_ref() {
            self.set_muted(muted, cx);
        }
    }

    /// The user declined from a call's notification, or hung up from that of
    /// the call they are in.
    pub fn notification_declined(&mut self, thread: Option<String>, cx: &mut Context<Self>) {
        if let Some(id) = thread.as_deref().and_then(called) {
            if self.calls.current.as_ref().is_some_and(|c| c.id == id) {
                return self.hang_up(cx);
            }
            self.answer_or_wait(id, Answer::Decline, cx);
        }
    }

    /// Answers a call that rings, or that is still to ring here: its
    /// notification may be from before the app started.
    fn answer_or_wait(&mut self, id: CallId, answer: Answer, cx: &mut Context<Self>) {
        if self.calls.ringing.iter().any(|r| r.call.call == id) {
            match answer {
                Answer::Take => self.answer_call(&id, false, cx),
                Answer::Decline => self.decline_call(&id, cx),
            }
            return;
        }
        let over = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(EXPECTED_WITHIN).await;
            let _ = this.update(cx, |chat, cx| {
                let expected = chat.calls.expected.take();
                if expected.is_some_and(|(_, answer, _)| answer == Answer::Take) {
                    chat.set_notice("The call is over.".into(), cx);
                }
            });
        });
        self.calls.expected = Some((id, answer, over));
    }

    pub fn decline_call(&mut self, id: &CallId, cx: &mut Context<Self>) {
        if let Some(ringing) = self.stop_ringing(id, cx)
            && let Some(account) = self.account(&ringing.account)
        {
            account.send(CallCommand::Decline(id.clone()));
        }
    }

    /// Leaves the call.
    pub fn hang_up(&mut self, cx: &mut Context<Self>) {
        self.leave_call(false, cx);
    }

    fn leave_call(&mut self, failed: bool, cx: &mut Context<Self>) {
        if let Some(call) = self.calls.current.take() {
            let command = CallCommand::HangUp {
                call: call.id.clone(),
                failed,
            };
            call.handle.send(command);
            self.tell_device();
            cx.notify();
        }
    }

    /// Opens the conversation of the call the user is in.
    pub fn show_call(&mut self, cx: &mut Context<Self>) {
        if let Some(call) = &self.calls.current {
            let (account, conversation) = (call.account.clone(), call.conversation.clone());
            if !self.is_open(&account, &conversation) {
                self.notification_opened(account, conversation, None, cx);
            }
        }
    }

    pub fn set_muted(&mut self, muted: bool, cx: &mut Context<Self>) {
        if let Some(call) = &mut self.calls.current {
            call.muted = muted;
            if let Some(engine) = &call.engine {
                engine.set_sound(!muted);
            }
        }
        if let Some(call) = &self.calls.current {
            call.tell_sending();
        }
        self.tell_device();
        cx.notify();
    }

    pub fn set_camera(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Some(call) = &mut self.calls.current {
            call.camera = match on {
                true => Shows::Starting,
                false => Shows::Off,
            };
        }
        // First, as the platform may have to ask the user.
        self.tell_device();
        let engine = self.calls.current.as_ref().and_then(|c| c.engine.as_ref());
        if let Some(engine) = engine {
            engine.set_camera(on);
        }
        cx.notify();
    }

    /// Shares a screen the user chooses, or no longer.
    pub fn set_screen(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Some(call) = &mut self.calls.current
            && let Some(engine) = &call.engine
        {
            call.screen = match on {
                true => Shows::Starting,
                false => Shows::Off,
            };
            engine.set_screen(on);
        }
        cx.notify();
    }

    /// The others in the call.
    pub fn in_call(&self) -> Vec<Person> {
        let Some(call) = &self.calls.current else {
            return Vec::new();
        };
        let conversation = self
            .account(&call.account)
            .and_then(|a| a.conversations.get(&call.conversation));
        if call.group || call.members.iter().any(|member| !member.own) {
            let heard = match &call.engine {
                Some(Engine::Group(engine)) => engine.people(),
                _ => Vec::new(),
            };
            return people(&call.members, heard);
        }
        let engine = match &call.engine {
            Some(Engine::Two(engine)) => Some(engine),
            _ => None,
        };
        vec![Person {
            id: call.conversation.0.clone(),
            address: call.conversation.0.clone(),
            name: call.name.clone(),
            avatar: conversation.and_then(|c| c.avatar.clone()),
            muted: !call.theirs.sound,
            pictures: call.theirs.pictures,
            level: engine.map_or(0., |e| e.level()),
            view: engine.map(|e| e.theirs().clone()),
            screen: engine
                .filter(|_| call.theirs.screen)
                .map(|e| e.their_screen().clone()),
        }]
    }

    /// Has the platform ring, or go on for a call, as things stand.
    fn tell_device(&self) {
        let Some(device) = &self.calls.device else {
            return;
        };
        // In a call, others only show.
        let rings = self.calls.ringing.first();
        device.ring(rings.is_some() && self.calls.current.is_none());
        device.in_call(self.calls.current.as_ref().map(|call| InCall {
            name: call.name.clone(),
            pictures: call.camera != Shows::Off,
            muted: call.muted,
            talks: call.phase == Phase::On,
            warning: call.vouched.and_then(warning),
            tag: notification_tag(
                &call.account,
                &call.conversation,
                Some(&call_thread(&call.id)),
            ),
        }));
    }

    fn stop_ringing(&mut self, id: &CallId, cx: &mut Context<Self>) -> Option<Ringing> {
        let at = self.calls.ringing.iter().position(|r| r.call.call == *id)?;
        let ringing = self.calls.ringing.remove(at);
        let thread = Some(call_thread(id));
        self.dismiss_notification(&ringing.account, &ringing.call.conversation, thread, cx);
        self.tell_device();
        cx.notify();
        Some(ringing)
    }

    /// The account is gone.
    pub(super) fn forget_calls(&mut self, account: &AccountId, cx: &mut Context<Self>) {
        let gone: Vec<CallId> = self
            .calls
            .ringing
            .iter()
            .filter(|r| r.account == *account)
            .map(|r| r.call.call.clone())
            .collect();
        for id in gone {
            self.stop_ringing(&id, cx);
        }
        self.calls.current.take_if(|call| call.account == *account);
        self.calls.ongoing.retain(|(of, _), _| of != account);
        self.tell_device();
    }

    /// The call `id` of this account, if the user is in it.
    fn current(&mut self, account: &AccountId, id: &CallId) -> Option<&mut Current> {
        self.calls
            .current
            .as_mut()
            .filter(|call| call.account == *account && call.id == *id)
    }

    pub(super) fn apply_call(
        &mut self,
        account: AccountId,
        event: CallEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            CallEvent::Incoming(call) => self.called(account, call, cx),
            CallEvent::Ended { call, reason } => self.call_ended(&account, &call, reason, cx),
            CallEvent::Ringing(id) => {
                if let Some(call) = self.current(&account, &id)
                    && call.phase == Phase::Calling
                {
                    call.phase = Phase::Ringing;
                }
            }
            CallEvent::Connect { call: id, servers } => {
                let devices = self.calls.device.as_ref().map(|d| d.devices());
                let Some((call, devices)) = self.current(&account, &id).zip(devices) else {
                    return;
                };
                let (events, happens) = async_channel::unbounded();
                call._follow = Some(follow(id, happens, cx));
                let setup = caelum_call::Setup {
                    servers,
                    offers: call.calls,
                    sound: !call.muted,
                    pictures: call.camera != Shows::Off,
                };
                let (engine, running) = caelum_call::Call::new(devices, setup, events);
                call.engine = Some(Engine::Two(engine));
                let _ = self.runtime.spawn(running);
            }
            CallEvent::Described { call, description } => {
                if let Some(call) = self.current(&account, &call) {
                    if matches!(call.phase, Phase::Calling | Phase::Ringing) {
                        call.phase = Phase::Connecting;
                    }
                    if let Some(Engine::Two(engine)) = &call.engine {
                        engine.describe(description);
                    }
                }
            }
            CallEvent::Candidates { call, candidates } => {
                if let Some(call) = self.current(&account, &call)
                    && let Some(Engine::Two(engine)) = &call.engine
                {
                    engine.add_candidates(candidates);
                }
            }
            CallEvent::Sending {
                call,
                sound,
                pictures,
                screen,
            } => {
                let sending = Sending {
                    sound,
                    pictures,
                    screen,
                };
                if let Some(call) = self.current(&account, &call) {
                    call.theirs = sending;
                } else if let Some(ringing) =
                    self.calls.ringing.iter_mut().find(|r| r.call.call == call)
                {
                    ringing.sending = sending;
                }
            }
            CallEvent::TakesScreen(id) => {
                if let Some(call) = self.current(&account, &id)
                    && let Some(Engine::Two(engine)) = &call.engine
                {
                    engine.take_screen();
                }
            }
            CallEvent::Vouched { call, by } => {
                if let Some(call) = self.current(&account, &call) {
                    call.vouched = Some(by);
                    self.tell_device();
                }
            }
            CallEvent::Join { call, room } => {
                if let Some(group) = self.group(&account, &call, cx) {
                    group.join(room);
                }
            }
            CallEvent::Key { call, key } => {
                if let Some(group) = self.group(&account, &call, cx) {
                    group.set_key(key);
                }
            }
            CallEvent::Members { call, members } => {
                if let Some(own) = self.account_mut(&account) {
                    own.request_avatars(members.iter().filter_map(|m| m.avatar.as_ref()));
                }
                let now = cx.background_executor().now();
                if let Some(call) = self.current(&account, &call) {
                    call.members = members;
                    call.settle(now);
                    self.tell_device();
                }
            }
            CallEvent::Ongoing {
                conversation,
                names,
            } => {
                let place = (account, conversation);
                match names.is_empty() {
                    true => self.calls.ongoing.remove(&place),
                    false => self.calls.ongoing.insert(place, names),
                };
            }
        }
    }

    /// The connection to the servers of a call, made the first time it is
    /// asked for.
    fn group(
        &mut self,
        account: &AccountId,
        id: &CallId,
        cx: &mut Context<Self>,
    ) -> Option<&caelum_call::Group> {
        let devices = self.calls.device.as_ref()?.devices();
        let current = self.calls.current.as_mut();
        let call = current.filter(|call| call.account == *account && call.id == *id)?;
        if call.engine.is_none() {
            let (events, happens) = async_channel::unbounded();
            call._follow = Some(follow(id.clone(), happens, cx));
            let setup = caelum_call::GroupSetup {
                sound: !call.muted,
                pictures: call.camera != Shows::Off,
            };
            let (group, running) = caelum_call::Group::new(devices, setup, events);
            call.engine = Some(Engine::Group(group));
            let _ = self.runtime.spawn(running);
        }
        match call.engine.as_ref()? {
            Engine::Group(group) => Some(group),
            Engine::Two(_) => None,
        }
    }

    fn called(&mut self, account: AccountId, call: IncomingCall, cx: &mut Context<Self>) {
        // Both called each other at once: theirs goes on instead of the
        // user's, which says as much as an answer.
        if let Some(replaced) = &call.replaces
            && let Some(own) = self.calls.current.take_if(|own| own.id == *replaced)
        {
            let video = own.camera != Shows::Off;
            let id = call.call.clone();
            self.enter_call(account, id.clone(), call.conversation, video, false, cx);
            if let Some(call) = &mut self.calls.current {
                call.muted = own.muted;
            }
            if let Some(call) = &self.calls.current {
                call.handle.send(CallCommand::Accept(id));
                call.tell_sending();
            }
            return;
        }
        if self.calls.device.is_none() {
            return;
        }
        let avatar = self
            .account(&account)
            .and_then(|a| a.conversations.get(&call.conversation))
            .and_then(|c| c.avatar.clone());
        let notification = call.notification(avatar);
        let id = call.call.clone();
        self.calls.ringing.push(Ringing {
            account: account.clone(),
            call,
            sending: Sending::default(),
        });
        let expected = self
            .calls
            .expected
            .take_if(|(expected, ..)| *expected == id);
        if let Some((_, answer, _)) = expected {
            return self.answer_or_wait(id, answer, cx);
        }
        self.tell_device();
        if !self.window_active {
            self.show_notification(account, notification, cx);
        }
    }

    fn call_ended(
        &mut self,
        account: &AccountId,
        id: &CallId,
        reason: CallEnd,
        cx: &mut Context<Self>,
    ) {
        if let Some(ringing) = self.stop_ringing(id, cx) {
            if reason == CallEnd::Missed {
                let conversation = self
                    .account(account)
                    .and_then(|a| a.conversations.get(&ringing.call.conversation));
                let told = ringing.call.missed(conversation.map(|c| c.name.clone()));
                self.notify(account.clone(), told, cx);
            }
            return;
        }
        if self.current(account, id).is_none() {
            return;
        }
        let Some(call) = self.calls.current.take() else {
            return;
        };
        self.tell_device();
        let name = &call.name;
        match reason {
            CallEnd::HungUp | CallEnd::Missed => {}
            CallEnd::Declined => self.set_notice(format!("{name} declined the call."), cx),
            CallEnd::Busy => self.set_notice(format!("{name} is in another call."), cx),
            CallEnd::NoAnswer => self.set_notice(format!("{name} did not answer."), cx),
            CallEnd::Elsewhere => {
                self.set_notice("The call goes on on another device.".into(), cx);
            }
            CallEnd::Failed(why) => self.error = Some(why),
        }
    }

    /// What the connection of the call the user is in has to say.
    pub(super) fn engine_says(
        &mut self,
        id: &CallId,
        event: caelum_call::Event,
        cx: &mut Context<Self>,
    ) {
        use caelum_call::Event;
        let Some(call) = self.calls.current.as_mut().filter(|call| call.id == *id) else {
            return;
        };
        let id = id.clone();
        match event {
            Event::Description(description) => call.handle.send(CallCommand::Describe {
                call: id,
                description,
            }),
            Event::Candidates { candidates, last } => call.handle.send(CallCommand::Candidates {
                call: id,
                candidates,
                last,
            }),
            Event::Connected => {
                let now = cx.background_executor().now();
                match call.engine {
                    Some(Engine::Group(_)) => {
                        call.connected = true;
                        call.settle(now);
                    }
                    _ => {
                        call.phase = Phase::On;
                        call.since.get_or_insert(now);
                    }
                }
                self.tell_device();
            }
            // While they ring, it does not matter to the user.
            Event::Interrupted if call.since.is_none() => {}
            Event::Interrupted => {
                call.phase = Phase::Interrupted;
                self.tell_device();
            }
            Event::Camera(Ok(on)) => {
                call.camera = match on {
                    true => Shows::On,
                    false => Shows::Off,
                };
                call.tell_sending();
                self.tell_device();
            }
            Event::Camera(Err(why)) => {
                call.camera = Shows::Off;
                call.tell_sending();
                self.error = Some(why);
                self.tell_device();
            }
            Event::Screen(shared) => {
                call.screen = match shared {
                    Ok(true) => Shows::On,
                    _ => Shows::Off,
                };
                call.screen_sounds = false;
                call.tell_sending();
                if let Err(why) = shared {
                    self.error = Some(why);
                }
            }
            Event::ScreenSound => {
                call.screen_sounds = true;
                call.tell_sending();
            }
            Event::Pictures | Event::People => {}
            Event::Ended(None) => self.leave_call(false, cx),
            Event::Ended(Some(why)) => {
                self.leave_call(true, cx);
                self.error = Some(why);
            }
        }
        cx.notify();
    }
}

/// Has the chat hear what a call's connection says.
fn follow(
    id: CallId,
    happens: async_channel::Receiver<caelum_call::Event>,
    cx: &mut Context<ChatState>,
) -> Task<()> {
    cx.spawn(async move |this, cx| {
        while let Ok(event) = happens.recv().await {
            let alive = this.update(cx, |chat, cx| chat.engine_says(&id, event, cx));
            if alive.is_err() {
                break;
            }
        }
    })
}

/// The others in a call that servers connect. Only who the account says is
/// in it counts, with what the servers have of them.
fn people(members: &[CallMember], heard: Vec<caelum_call::Participant>) -> Vec<Person> {
    let others = members.iter().filter(|member| !member.own);
    others
        .map(|member| {
            let of = |p: &&caelum_call::Participant| member.identities.contains(&p.identity);
            let theirs = heard.iter().find(of);
            let id = member.identities.first().unwrap_or(&member.address);
            Person {
                id: id.clone(),
                address: member.address.clone(),
                name: member.name.clone(),
                avatar: member.avatar.clone(),
                // Nothing is heard of them before they are connected.
                muted: theirs.is_some_and(|p| p.muted),
                pictures: theirs.is_some_and(|p| p.pictures),
                level: theirs.map_or(0., |p| p.level),
                view: theirs.and_then(|p| p.view.clone()),
                screen: None,
            }
        })
        .collect()
}

#[cfg(any(test, feature = "demo"))]
mod demo {
    use super::*;

    /// Nothing to call with, but the buttons show.
    struct Silent;

    impl CallDevice for Silent {
        fn devices(&self) -> caelum_call::Devices {
            unreachable!("the demo has no server that connects calls")
        }

        fn ring(&self, _: bool) {}

        fn can_share_screen(&self) -> bool {
            true
        }
    }

    impl ChatState {
        /// Has the open conversation in a call.
        pub(crate) fn demo_call(&mut self, pictures: bool, cx: &mut Context<Self>) {
            self.demo_call_device();
            self.start_call(false, false, cx);
            let now = cx.background_executor().now();
            if let Some(call) = &mut self.calls.current {
                call.phase = Phase::On;
                call.since = now.checked_sub(std::time::Duration::from_secs(83));
                call.theirs.pictures = pictures;
                call.vouched = Some(Voucher::Key(caelum_core::KeyTrust::Verified));
                if pictures {
                    call.camera = Shows::On;
                }
            }
        }

        pub(crate) fn demo_call_device(&mut self) {
            self.calls.device = Some(Rc::new(Silent));
        }
    }
}
