// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Starting, changing, answering and ending polls (MSC3381). Anemo starts them by
//! their unstable name, which the clients in use read, and answers those
//! others start by the name they gave them.

use anyhow::{Result, bail};
use caelum_core::NewPoll;
use matrix_sdk::room::edit::EditedContent;
use matrix_sdk::ruma::OwnedEventId;
use matrix_sdk::ruma::events::AnyMessageLikeEventContent;
use matrix_sdk::ruma::events::message::TextContentBlock;
use matrix_sdk::ruma::events::poll::end::PollEndEventContent;
use matrix_sdk::ruma::events::poll::response::PollResponseEventContent;
use matrix_sdk::ruma::events::poll::start::{
    PollAnswer, PollAnswers, PollContentBlock, PollKind, PollStartEventContent,
};
use matrix_sdk::ruma::events::poll::unstable_end::UnstablePollEndEventContent;
use matrix_sdk::ruma::events::poll::unstable_response::UnstablePollResponseEventContent;
use matrix_sdk::ruma::events::poll::unstable_start::{
    NewUnstablePollStartEventContent, UnstablePollAnswer, UnstablePollAnswers,
    UnstablePollStartContentBlock, UnstablePollStartEventContent,
};
use matrix_sdk::ruma::events::relation::Replacement;
use matrix_sdk::ruma::events::room::message::Relation;
use matrix_sdk_ui::timeline::EventTimelineItem;

/// What a poll asks, checked.
struct Asked<'a> {
    question: &'a str,
    /// The id and text of each answer.
    answers: Vec<(String, &'a str)>,
    kind: PollKind,
    max_selections: u32,
    /// All of it, for clients without polls.
    text: String,
}

/// Reads `poll`, whose answers keep the ids they have in `before`: a vote
/// that is on its way then still counts for what it was given to.
fn asked<'a>(poll: &'a NewPoll, before: &[(String, String)]) -> Result<Asked<'a>> {
    let answers: Vec<&str> = poll
        .answers
        .iter()
        .map(|answer| answer.trim())
        .filter(|answer| !answer.is_empty())
        .collect();
    let question = poll.question.trim();
    if question.is_empty() {
        bail!("a poll needs a question");
    }
    if !(2..=NewPoll::MAX_ANSWERS).contains(&answers.len()) {
        bail!("a poll needs 2 to {} answers", NewPoll::MAX_ANSWERS);
    }
    let mut text = question.to_owned();
    for (ix, answer) in answers.iter().enumerate() {
        text.push_str(&format!("\n{}. {answer}", ix + 1));
    }
    let most = u32::try_from(answers.len())?;
    let mut kept: Vec<&(String, String)> = before.iter().collect();
    let mut fresh = (1..)
        .map(|n: u32| n.to_string())
        .filter(|id| !before.iter().any(|(used, _)| used == id));
    let answers = answers
        .into_iter()
        .map(|answer| {
            let id = match kept.iter().position(|(_, text)| text == answer) {
                Some(ix) => Some(kept.remove(ix).0.clone()),
                None => fresh.next(),
            };
            (id.expect("numbers do not run out"), answer)
        })
        .collect();
    Ok(Asked {
        question,
        answers,
        kind: match poll.disclosed {
            true => PollKind::Disclosed,
            false => PollKind::Undisclosed,
        },
        max_selections: poll.max_selections.clamp(1, most),
        text,
    })
}

impl Asked<'_> {
    fn unstable(self) -> Result<UnstablePollStartContentBlock> {
        let answers: Vec<_> = self
            .answers
            .into_iter()
            .map(|(id, text)| UnstablePollAnswer::new(id, text))
            .collect();
        let answers = UnstablePollAnswers::try_from(answers)?;
        let mut start = UnstablePollStartContentBlock::new(self.question, answers);
        start.kind = self.kind;
        start.max_selections = self.max_selections.into();
        Ok(start)
    }

    fn stable(self) -> Result<PollContentBlock> {
        let answers: Vec<_> = self
            .answers
            .into_iter()
            .map(|(id, text)| PollAnswer::new(id, TextContentBlock::plain(text)))
            .collect();
        let question = TextContentBlock::plain(self.question);
        let mut start = PollContentBlock::new(question, PollAnswers::try_from(answers)?);
        start.kind = self.kind;
        start.max_selections = self.max_selections.into();
        Ok(start)
    }
}

/// The event that starts `poll`. Clients without polls show its question
/// and answers as text.
pub(crate) fn start(poll: &NewPoll) -> Result<UnstablePollStartEventContent> {
    let asked = asked(poll, &[])?;
    let text = asked.text.clone();
    Ok(NewUnstablePollStartEventContent::plain_text(text, asked.unstable()?).into())
}

/// How a poll is changed.
pub(crate) enum Change {
    /// With the SDK, which knows polls by their unstable name only.
    Edit(Box<EditedContent>),
    /// With an event of its own, for a poll by the name in the spec.
    Send(Box<PollStartEventContent>),
}

/// Changes the poll `event` starts to `poll`.
pub(crate) fn change(event: &EventTimelineItem, poll: &NewPoll) -> Result<Change> {
    let Some(state) = event.content().as_poll() else {
        bail!("that message is not a poll");
    };
    if !event.is_editable() {
        bail!("a poll cannot be changed once someone voted or it ended");
    }
    let before: Vec<_> = state
        .results()
        .answers
        .into_iter()
        .map(|answer| (answer.id, answer.text))
        .collect();
    let asked = asked(poll, &before)?;
    let text = asked.text.clone();
    if !is_stable(event) {
        return Ok(Change::Edit(Box::new(EditedContent::PollStart {
            fallback_text: text,
            new_content: asked.unstable()?,
        })));
    }
    let Some(id) = event.event_id() else {
        bail!("that poll is still sending");
    };
    let mut content = PollStartEventContent::with_plain_text(text, asked.stable()?);
    let replacement = Replacement::new(id.to_owned(), content.clone().into());
    content.relates_to = Some(Relation::Replacement(replacement));
    Ok(Change::Send(Box::new(content)))
}

/// Whether the event starts a poll by the name in the spec.
fn is_stable(event: &EventTimelineItem) -> bool {
    event.content().as_poll().is_some_and(|p| p.is_stable())
}

/// The user's vote for `answers` in the poll `event` starts.
pub(crate) fn vote(
    event: &EventTimelineItem,
    answers: Vec<String>,
    poll: OwnedEventId,
) -> AnyMessageLikeEventContent {
    if is_stable(event) {
        PollResponseEventContent::new(answers.into(), poll).into()
    } else {
        UnstablePollResponseEventContent::new(answers, poll).into()
    }
}

/// The end of the poll `event` starts. Clients without polls show its text.
pub(crate) fn end(event: &EventTimelineItem, poll: OwnedEventId) -> AnyMessageLikeEventContent {
    const TEXT: &str = "The poll has ended.";
    if is_stable(event) {
        PollEndEventContent::with_plain_text(TEXT, poll).into()
    } else {
        UnstablePollEndEventContent::new(TEXT, poll).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn poll(answers: &[&str]) -> NewPoll {
        NewPoll {
            question: " Lunch? ".into(),
            answers: answers.iter().map(|a| (*a).to_owned()).collect(),
            max_selections: 9,
            disclosed: false,
        }
    }

    #[test]
    fn a_poll_has_its_answers_and_a_text() {
        let content = start(&poll(&["Soup", "", "Rice"])).unwrap();
        let json = serde_json::to_value(&content).unwrap();
        let start = &json["org.matrix.msc3381.poll.start"];
        assert_eq!(json["org.matrix.msc1767.text"], "Lunch?\n1. Soup\n2. Rice");
        assert_eq!(start["kind"], "org.matrix.msc3381.poll.undisclosed");
        assert_eq!(start["max_selections"], 2);
        assert_eq!(start["answers"][1]["id"], "2");
        assert_eq!(start["answers"][1]["org.matrix.msc1767.text"], "Rice");
    }

    #[test]
    fn a_changed_poll_keeps_the_ids_of_its_answers() {
        let before = [("1", "Soup"), ("2", "Rice")].map(|(id, t)| (id.into(), t.into()));
        let poll = poll(&["Bread", "Rice", "Rice"]);
        let answers = asked(&poll, &before).unwrap().answers;
        let ids: Vec<&str> = answers.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["3", "2", "4"]);
    }

    #[test]
    fn a_poll_needs_something_to_choose_from() {
        assert!(start(&poll(&["Soup", " "])).is_err());
        assert!(start(&poll(&["a"; 21])).is_err());
    }
}
