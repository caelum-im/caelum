// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The calls a conversation keeps: each shows as a message, by what the
//! messages about it (XEP-0353) say, which the archive has too, and by what
//! this device saw of it.

use anyhow::Result;
use caelum_core::{CallCourse, CallEnd, CallEvent, CallOutcome, RoomEvent, now_ms};
use tokio_xmpp::jid::BareJid;
use tokio_xmpp::minidom::Element;
use tokio_xmpp::parsers::message::Message as XmppMessage;

use super::jingle::NS_MESSAGE;
use super::sdp::NS_RTP;
use crate::Session;
use crate::parse::{self, Action, Envelope, ParseContext, Unwrapped};

/// How long to wait before the user is told of a call that did not ring, in
/// milliseconds: that another device took it may only come after it.
const SETTLES: i64 = 3_000;

/// What a message says about a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CallSaid {
    Proposed {
        video: bool,
    },
    Taken,
    Declined,
    /// It ended, or the caller gave up.
    Over,
    /// Both called each other, and the other call goes on.
    Replaced,
}

/// A call that did not ring here.
pub(super) struct Unheard {
    conversation: BareJid,
    id: String,
    /// When to look what became of it.
    due: i64,
}

fn about_call(payloads: &[Element]) -> Option<&Element> {
    payloads.iter().find(|p| p.ns() == NS_MESSAGE)
}

pub(crate) fn is_about_call(payloads: &[Element]) -> bool {
    about_call(payloads).is_some()
}

/// What a message shows its call by.
fn shown_as(id: &str) -> String {
    format!("call-{id}")
}

/// What a message says about a call, and the id that call shows under.
pub(crate) fn said(payloads: &[Element]) -> Option<(String, CallSaid)> {
    let word = about_call(payloads)?;
    let id = word.attr("id").filter(|id| !id.is_empty())?;
    let said = match word.name() {
        "propose" => CallSaid::Proposed {
            video: word
                .children()
                .any(|c| c.is("description", NS_RTP) && c.attr("media") == Some("video")),
        },
        "proceed" | "accept" => CallSaid::Taken,
        "retract" | "reject" if word.has_child("tie-break", NS_MESSAGE) => CallSaid::Replaced,
        "reject" => CallSaid::Declined,
        "retract" | "finish" => CallSaid::Over,
        _ => return None,
    };
    Some((shown_as(id), said))
}

/// A message this device sends, as another one of the user's would hear of
/// it.
pub(super) fn sent(message: XmppMessage) -> Unwrapped {
    Unwrapped {
        envelope: Envelope::CarbonSent,
        message,
        forwarded_delay: None,
    }
}

impl Session {
    /// Shows what a message says about a call in its conversation. `asked`
    /// is the one whose history it came with; `missed` is as for
    /// `on_unwrapped`.
    pub(crate) fn keep_call(
        &mut self,
        unwrapped: Unwrapped,
        asked: Option<&BareJid>,
        missed: Option<bool>,
    ) {
        if said(&unwrapped.message.payloads).is_none() {
            return;
        }
        let parsed = {
            let rooms = &self.rooms;
            let roster = &self.roster;
            let room_nick = |jid: &BareJid| rooms.get(jid).map(|r| r.nick.clone());
            let contact_name = |jid: &BareJid| roster.get(jid).map(|c| c.name.clone());
            let cx = ParseContext {
                own: &self.own,
                room_nick: &room_nick,
                contact_name: &contact_name,
            };
            parse::parse(unwrapped, &cx)
        };
        let Some(mut parsed) = parsed else {
            return;
        };
        if parsed.group {
            return;
        }
        // The user's devices tell each other that one took it.
        if parsed.conversation == self.own
            && let Action::Call { target, .. } = &parsed.action
        {
            let Some(with) = self.timelines.with_call(target) else {
                return;
            };
            parsed.conversation = with.clone();
        }
        if asked.is_some_and(|asked| *asked != parsed.conversation) {
            return;
        }
        self.load_messages(&parsed.conversation);
        let new = asked.is_none()
            && parsed.action == Action::New
            && self
                .timelines
                .get(&parsed.conversation, &parsed.message.id)
                .is_none();
        let (conversation, id) = (parsed.conversation.clone(), parsed.message.id.clone());
        let own = parsed.message.own;
        self.apply(parsed);
        if !new {
            return;
        }
        self.show_call(&conversation, &id, false);
        let rings = self
            .calls
            .calls
            .ids()
            .iter()
            .any(|call| shown_as(&call.0) == id);
        if !own && !rings && missed.unwrap_or(true) {
            self.calls.unheard.push(Unheard {
                conversation,
                id,
                due: now_ms() + SETTLES,
            });
        }
    }

    /// Has the list of conversations tell of a call, which counts as unread
    /// if it is `missed`.
    fn show_call(&mut self, conversation: &BareJid, id: &str, missed: bool) {
        let Some((message, _)) = self.timelines.call(conversation, id) else {
            return;
        };
        // Something came since, which the preview keeps to.
        let newer = self
            .roster
            .get_mut(conversation)
            .filter(|c| c.last_activity_ms > Some(message.timestamp_ms));
        match newer {
            Some(contact) => {
                if missed && !self.open.contains(conversation) {
                    contact.unread += 1;
                    let contact = contact.clone();
                    self.ctx
                        .events
                        .send(RoomEvent::ConversationUpserted(contact));
                }
            }
            None => self.touch_conversation(conversation, false, &message, missed, false),
        }
    }

    /// Notes what became of a call that this device was part of: not every
    /// client tells the archive.
    pub(super) fn keep_call_event(&mut self, event: &CallEvent) {
        let (call, reason) = match event {
            CallEvent::Ended { call, reason } => (call, reason),
            // It rings after all, as when the roster came late.
            CallEvent::Incoming(incoming) => {
                let id = shown_as(&incoming.call.0);
                self.calls.unheard.retain(|call| call.id != id);
                return;
            }
            _ => return,
        };
        let said = match reason {
            CallEnd::HungUp | CallEnd::Missed | CallEnd::NoAnswer | CallEnd::Failed(_) => {
                CallSaid::Over
            }
            CallEnd::Declined | CallEnd::Busy => CallSaid::Declined,
            // That device says it itself.
            CallEnd::Elsewhere => return,
        };
        let id = shown_as(&call.0);
        let Some(conversation) = self.timelines.with_call(&id).cloned() else {
            return;
        };
        let target = id.clone();
        self.apply_own(&conversation, Action::Call { target, said }, None);
        if *reason == CallEnd::Missed {
            self.show_call(&conversation, &id, true);
        }
    }

    /// Tells the user of the calls that did not ring here, once it is known
    /// that nobody took them.
    pub(super) async fn tell_unheard_calls(&mut self) -> Result<()> {
        let now = now_ms();
        let due: Vec<Unheard> = self
            .calls
            .unheard
            .extract_if(.., |call| call.due <= now)
            .collect();
        for mut call in due {
            let known = self.timelines.call(&call.conversation, &call.id);
            match known {
                Some((message, CallOutcome::Unanswered)) => {
                    self.show_call(&call.conversation, &call.id, true);
                    // It may only have run out of time, unseen so far.
                    let shown = vec![message.clone()];
                    self.show_messages(&call.conversation, shown);
                    self.notify_message(&call.conversation, false, &message, None, false)
                        .await?;
                }
                // It may ring elsewhere.
                Some((message, CallOutcome::Unknown))
                    if now - message.timestamp_ms <= CallCourse::RINGS =>
                {
                    call.due = now + SETTLES;
                    self.calls.unheard.push(call);
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use caelum_core::{BackendEvent, CallId, MessageKind};
    use tokio_xmpp::jid::Jid;
    use tokio_xmpp::parsers::message::MessageType;

    use super::*;
    use crate::tests::test_session;

    const ME: &str = "alice@example.org";
    const BO: &str = "bo@example.org";
    const PROPOSE: &str = "<propose xmlns='urn:xmpp:jingle-message:0' id='c'>\
        <description xmlns='urn:xmpp:jingle:apps:rtp:1' media='audio'/></propose>";

    fn bo() -> BareJid {
        BareJid::new(BO).unwrap()
    }

    /// What `from` said about a call long ago, `at` seconds into a minute.
    fn said_before(from: &str, to: &str, word: &str, at: u32) -> Unwrapped {
        let word = match word.starts_with('<') {
            true => word.to_owned(),
            false => format!("<{word} xmlns='{NS_MESSAGE}' id='c'/>"),
        };
        let delay = format!("<delay xmlns='urn:xmpp:delay' stamp='2024-01-02T03:04:{at:02}Z'/>");
        let mut message = XmppMessage::new_with_type(MessageType::Chat, Jid::new(to).ok());
        message.from = Jid::new(from).ok();
        message.payloads = vec![word.parse().unwrap(), delay.parse().unwrap()];
        Unwrapped {
            envelope: Envelope::Archive {
                query_id: None,
                result_id: format!("{at}"),
                archive: ME.parse().unwrap(),
            },
            message,
            forwarded_delay: None,
        }
    }

    fn shown(session: &Session) -> String {
        session.timelines.call(&bo(), "call-c").unwrap().0.body
    }

    /// What notified the user so far.
    async fn told(
        session: &mut Session,
        events: &async_channel::Receiver<(caelum_core::AccountId, BackendEvent)>,
    ) -> Vec<String> {
        for call in &mut session.calls.unheard {
            call.due = 0;
        }
        session.tell_unheard_calls().await.unwrap();
        // They go out by a task of their own.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let all = std::iter::from_fn(|| events.try_recv().ok());
        all.filter_map(|(_, event)| match event {
            BackendEvent::Notify(told) => Some(told.body()),
            _ => None,
        })
        .collect()
    }

    #[tokio::test]
    async fn the_archive_says_how_a_call_went() {
        let (_dir, mut session, _events) = test_session();
        let asked = bo();
        // Paging backwards, the end comes first.
        for (from, to, word, at) in [
            (BO, ME, "finish", 45),
            (ME, BO, "finish", 44),
            (ME, BO, "proceed", 10),
            (BO, ME, "ringing", 3),
            (BO, ME, PROPOSE, 2),
        ] {
            let said = said_before(from, to, word, at);
            session.keep_call(said, Some(&asked), None);
        }
        assert_eq!(shown(&session), "Voice call, 0:34");
        assert!(session.calls.unheard.is_empty());
    }

    #[tokio::test]
    async fn a_call_missed_while_away_notifies_and_is_unread() {
        let (_dir, mut session, events) = test_session();
        session.push.woken = true;
        for (word, at) in [(PROPOSE, 2), ("retract", 30)] {
            let said = said_before(BO, ME, word, at);
            session.on_unwrapped(said, Some(true)).await.unwrap();
        }
        assert_eq!(shown(&session), "Missed call");
        assert_eq!(told(&mut session, &events).await, ["Missed call"]);
        assert_eq!(told(&mut session, &events).await, [""; 0]);
        let entry = &session.roster[&bo()];
        assert_eq!(entry.unread, 1);
        assert_eq!(entry.last_message.as_deref(), Some("Missed call"));
    }

    #[tokio::test]
    async fn a_call_another_device_took_is_not_missed() {
        let (_dir, mut session, events) = test_session();
        session.push.woken = true;
        // Older clients tell the user's own devices only.
        for (from, to, word, at) in [(BO, ME, PROPOSE, 2), (ME, ME, "accept", 8)] {
            let said = said_before(from, to, word, at);
            session.on_unwrapped(said, Some(true)).await.unwrap();
        }
        assert_eq!(shown(&session), "Voice call");
        assert_eq!(told(&mut session, &events).await, [""; 0]);
        assert_eq!(session.roster[&bo()].unread, 0);
        assert!(session.timelines.call(&session.own, "call-c").is_none());
    }

    #[tokio::test]
    async fn this_devices_calls_are_kept_as_well() {
        let (_dir, mut session, _events) = test_session();
        let mut message = XmppMessage::new_with_type(MessageType::Chat, Jid::new(BO).ok());
        message.payloads = vec![PROPOSE.parse().unwrap()];
        session.keep_call(sent(message), None, Some(false));
        assert_eq!(shown(&session), "Voice call");
        let ended = CallEvent::Ended {
            call: CallId("c".into()),
            reason: CallEnd::Busy,
        };
        session.keep_call_event(&ended);
        assert_eq!(shown(&session), "Declined call");
        let (message, _) = session.timelines.call(&bo(), "call-c").unwrap();
        assert!(message.own && matches!(message.kind, MessageKind::Call(_)));
    }
}
