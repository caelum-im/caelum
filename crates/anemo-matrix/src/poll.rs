//! Starting polls (MSC3381).

use anemo_core::NewPoll;
use anyhow::{Result, bail};
use matrix_sdk::ruma::events::poll::start::PollKind;
use matrix_sdk::ruma::events::poll::unstable_start::{
    NewUnstablePollStartEventContent, UnstablePollAnswer, UnstablePollAnswers,
    UnstablePollStartContentBlock, UnstablePollStartEventContent,
};

/// The event that starts `poll`. Clients without polls show its question
/// and answers as text.
pub(crate) fn start(poll: NewPoll) -> Result<UnstablePollStartEventContent> {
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
    let answers: Vec<_> = answers
        .into_iter()
        .enumerate()
        .map(|(ix, answer)| UnstablePollAnswer::new((ix + 1).to_string(), answer))
        .collect();
    let mut start =
        UnstablePollStartContentBlock::new(question, UnstablePollAnswers::try_from(answers)?);
    start.kind = match poll.disclosed {
        true => PollKind::Disclosed,
        false => PollKind::Undisclosed,
    };
    start.max_selections = poll.max_selections.clamp(1, most).into();
    Ok(NewUnstablePollStartEventContent::plain_text(text, start).into())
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
        let content = start(poll(&["Soup", "", "Rice"])).unwrap();
        let json = serde_json::to_value(&content).unwrap();
        let start = &json["org.matrix.msc3381.poll.start"];
        assert_eq!(json["org.matrix.msc1767.text"], "Lunch?\n1. Soup\n2. Rice");
        assert_eq!(start["kind"], "org.matrix.msc3381.poll.undisclosed");
        assert_eq!(start["max_selections"], 2);
        assert_eq!(start["answers"][1]["id"], "2");
        assert_eq!(start["answers"][1]["org.matrix.msc1767.text"], "Rice");
    }

    #[test]
    fn a_poll_needs_something_to_choose_from() {
        assert!(start(poll(&["Soup", " "])).is_err());
        assert!(start(poll(&["a"; 21])).is_err());
    }
}
