// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The connections of a call between two. Most clients take everything over
//! one. Some, like Dino, take each track over a connection of its own: they
//! do not agree to share one (BUNDLE, RFC 8843), and str0m knows nothing
//! else, so each gets a [`Peer`]. The other side sees one description.

use std::collections::VecDeque;

use str0m::media::Mid;
use tokio::sync::mpsc;

use crate::peer::{Config, Event, Identity, Input, NewTrack, Peer};
use crate::{CallDescription, IceCandidate, SdpKind, Source};

/// The connection there always is. It has the sound.
pub const MAIN: usize = 0;

/// A track, by its connection.
pub type Track = (usize, Mid);

/// A line of a description, from its `m=` on.
#[derive(Clone, Debug)]
struct Line {
    name: String,
    text: String,
}

impl Line {
    fn is_video(&self) -> bool {
        self.text.starts_with("m=video")
    }

    fn is_refused(&self) -> bool {
        self.text.split(' ').nth(1) == Some("0")
    }

    /// This one as the other side has it, who does not want it.
    fn refused(&self) -> Self {
        let mut words = self.text.splitn(3, ' ');
        let mut next = || words.next().unwrap_or_default();
        let (media, _, rest) = (next(), next(), next());
        Self {
            name: self.name.clone(),
            text: format!("{media} 0 {rest}"),
        }
    }
}

/// A description's part for all lines, and its lines.
fn split(sdp: &str) -> (String, Vec<Line>) {
    let mut head = String::new();
    let mut lines: Vec<Line> = Vec::new();
    for one in sdp.lines().map(str::trim_end).filter(|l| !l.is_empty()) {
        if one.starts_with("m=") {
            lines.push(Line {
                name: String::new(),
                text: String::new(),
            });
        }
        let text = match lines.last_mut() {
            Some(line) => {
                if let Some(name) = one.strip_prefix("a=mid:") {
                    line.name = name.to_owned();
                }
                &mut line.text
            }
            None => &mut head,
        };
        text.push_str(one);
        text.push_str("\r\n");
    }
    (head, lines)
}

fn is_group(line: &str) -> bool {
    line.starts_with("a=group:BUNDLE")
}

/// A description of what one connection carries.
fn whole(head: &str, lines: &[Line]) -> String {
    let taken = lines.iter().filter(|l| !l.is_refused());
    let names: Vec<&str> = taken.map(|l| l.name.as_str()).collect();
    let mut sdp = format!("{head}a=group:BUNDLE {}\r\n", names.join(" "));
    sdp.extend(lines.iter().map(|l| l.text.as_str()));
    sdp
}

struct Link {
    peer: Peer,
    /// What it carries, by the other side's names.
    names: Vec<String>,
    /// It takes over a line that the main one offered. The other side has
    /// all of its description but the addresses.
    instead: bool,
    /// This side offered it, and there is no answer yet.
    offered: bool,
    /// The other side described itself, so its addresses make sense.
    known: bool,
    /// Both sides know its track.
    agreed: bool,
    /// What this side offered to send over it.
    source: Option<Source>,
}

pub struct Links {
    config: Config,
    /// What the main one goes by, and those that take over from it.
    identity: Option<Identity>,
    links: Vec<Option<Link>>,
    /// Each track has a connection of its own, once that is known.
    apart: Option<bool>,
    /// What is to be answered together: which connection takes each line,
    /// and its answer.
    answers: Vec<(usize, Option<String>)>,
    /// Addresses of the other side for lines not known yet.
    early: Vec<IceCandidate>,
    came: mpsc::UnboundedSender<(usize, Event)>,
    coming: mpsc::UnboundedReceiver<(usize, Event)>,
    /// What happened besides.
    ready: VecDeque<(usize, Event)>,
}

impl Links {
    /// Starts with one connection, on the tokio runtime this is called in.
    pub fn start(config: Config) -> Self {
        let (came, coming) = mpsc::unbounded_channel();
        let mut links = Self {
            config,
            identity: Identity::new(),
            links: Vec::new(),
            apart: None,
            answers: Vec::new(),
            early: Vec::new(),
            came,
            coming,
            ready: VecDeque::new(),
        };
        links.open(Vec::new(), false);
        links
    }

    /// One more connection, for a line that the main one offered if it is
    /// `instead` of that.
    fn open(&mut self, names: Vec<String>, instead: bool) -> usize {
        let main = self.links.is_empty();
        let (peer, mut events) = Peer::start(Config {
            identity: self.identity.clone().filter(|_| main || instead),
            controls: instead,
            ..self.config.clone()
        });
        let (ix, came) = (self.links.len(), self.came.clone());
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                if came.send((ix, event)).is_err() {
                    break;
                }
            }
        });
        self.links.push(Some(Link {
            peer,
            names,
            instead,
            offered: false,
            known: false,
            agreed: false,
            source: None,
        }));
        ix
    }

    /// Whether the two sides still agree on a further one.
    pub fn is_agreeing(&self) -> bool {
        let further = self.links.iter().skip(1).flatten();
        further.into_iter().any(|link| !link.agreed)
    }

    fn close(&mut self, link: usize) {
        if let Some(link) = self.links[link].take() {
            link.peer.send(Input::Close);
        }
    }

    pub fn close_all(&mut self) {
        for link in 0..self.links.len() {
            self.close(link);
        }
    }

    pub fn peer(&self, link: usize) -> Option<&Peer> {
        self.links.get(link)?.as_ref().map(|link| &link.peer)
    }

    fn send(&self, link: usize, input: Input) {
        if let Some(peer) = self.peer(link) {
            peer.send(input);
        }
    }

    /// Offers these, besides what there is.
    pub fn offer(&mut self, sources: &[Source]) {
        if self.apart == Some(true) {
            for source in sources {
                let ix = self.open(Vec::new(), false);
                if let Some(link) = &mut self.links[ix] {
                    link.offered = true;
                    link.source = Some(*source);
                    link.peer.send(Input::Offer(vec![NewTrack::own(*source)]));
                }
            }
            return;
        }
        let tracks = sources.iter().map(|source| NewTrack::own(*source));
        self.send(MAIN, Input::Offer(tracks.collect()));
    }

    /// Offers to start over looking for a way to the other side, and says
    /// whether it did. Those who take each track over a connection of its own
    /// do not know of that: with them the new addresses have to do.
    pub fn restart(&self) -> bool {
        let together = self.apart != Some(true);
        if together {
            self.send(MAIN, Input::Restart);
        }
        together
    }

    /// What the other side offers or answers.
    pub fn describe(&mut self, description: CallDescription) {
        let CallDescription { kind, sdp } = description;
        let apart = *self.apart.get_or_insert_with(|| !sdp.lines().any(is_group));
        if !apart {
            return self.send(MAIN, Input::Remote { kind, sdp });
        }
        let (head, lines) = split(&sdp);
        let head: String = head
            .split_inclusive("\r\n")
            .filter(|line| !is_group(line))
            .collect();
        match kind {
            SdpKind::Offer => self.offered(&head, lines),
            SdpKind::Answer => self.answered(&head, &lines),
        }
        for candidate in std::mem::take(&mut self.early) {
            self.add_candidate(candidate);
        }
    }

    fn carrying(&self, name: &str) -> Option<usize> {
        self.links.iter().position(|link| {
            let link = link.as_ref();
            link.is_some_and(|l| l.names.iter().any(|n| n == name))
        })
    }

    fn offered(&mut self, head: &str, lines: Vec<Line>) {
        // Theirs stands where both offer at once.
        for ix in MAIN + 1..self.links.len() {
            if self.links[ix].as_ref().is_some_and(|link| link.offered) {
                self.close(ix);
            }
        }
        // The sound gets the main one.
        let mut new: Vec<&Line> = lines
            .iter()
            .filter(|line| !line.is_refused() && self.carrying(&line.name).is_none())
            .collect();
        new.sort_by_key(|line| line.is_video());
        for line in new {
            let main = self.links[MAIN].as_mut();
            match main.filter(|main| main.names.is_empty()) {
                Some(main) => main.names.push(line.name.clone()),
                None => {
                    self.open(vec![line.name.clone()], false);
                }
            }
        }
        self.answers.clear();
        for line in lines {
            let Some(ix) = self.carrying(&line.name) else {
                continue;
            };
            self.answers.push((ix, None));
            // Whoever answers best greets first (RFC 5763, section 5), which
            // str0m leaves to the other side. Dino waits to be greeted, and
            // may not notice in time that it is to greet itself.
            let text = line.text.replace("a=setup:actpass", "a=setup:passive");
            self.tell(ix, SdpKind::Offer, head, &[Line { text, ..line }]);
        }
    }

    /// Hands a connection what the other side says of it.
    fn tell(&mut self, link: usize, kind: SdpKind, head: &str, lines: &[Line]) {
        let Some(link) = &mut self.links[link] else {
            return;
        };
        link.known = true;
        link.offered = false;
        let sdp = whole(head, lines);
        link.peer.send(Input::Remote { kind, sdp });
    }

    fn answered(&mut self, head: &str, lines: &[Line]) {
        for ix in MAIN + 1..self.links.len() {
            let Some(link) = self.links[ix].as_ref().filter(|link| link.offered) else {
                continue;
            };
            let answer = lines.iter().find(|line| link.names.contains(&line.name));
            match answer.filter(|line| !line.is_refused()) {
                Some(line) => self.tell(ix, SdpKind::Answer, head, std::slice::from_ref(line)),
                None => {
                    let refused = link.source.map(|source| Event::Track {
                        id: link.names.first().map_or("0", String::as_str).into(),
                        kind: source.kind(),
                        sends: false,
                        stream: String::new(),
                        name: String::new(),
                        own: Some(source.track_name().to_owned()),
                    });
                    self.ready.extend(refused.map(|event| (ix, event)));
                    self.close(ix);
                }
            }
        }
        // What the main one offered is answered first, and once.
        let Some(main) = self.links[MAIN].as_mut().filter(|main| !main.known) else {
            return;
        };
        main.names = lines.iter().take(1).map(|l| l.name.clone()).collect();
        let mut taken = Vec::new();
        for (at, line) in lines.iter().enumerate() {
            if at == 0 {
                taken.push(line.clone());
                continue;
            }
            taken.push(line.refused());
            if !line.is_refused() {
                // As if the other side had offered it.
                let ix = self.open(vec![line.name.clone()], true);
                self.tell(ix, SdpKind::Offer, head, std::slice::from_ref(line));
            }
        }
        self.tell(MAIN, SdpKind::Answer, head, &taken);
    }

    /// Another address of the other side.
    pub fn add_candidate(&mut self, candidate: IceCandidate) {
        let link = match (&candidate.mid, self.apart) {
            (Some(name), Some(true)) => self.carrying(name).filter(|ix| {
                let link = self.links[*ix].as_ref();
                link.is_some_and(|link| link.known)
            }),
            _ => Some(MAIN),
        };
        match link {
            Some(link) => self.send(link, Input::Candidate(candidate.candidate)),
            // There may be as many as the other side likes.
            None if self.early.len() < 100 => self.early.push(candidate),
            None => {}
        }
    }

    /// What happens next, and to which connection. Descriptions are of all
    /// of them.
    pub async fn next(&mut self) -> Option<(usize, Event)> {
        loop {
            if let Some(event) = self.ready.pop_front() {
                return Some(event);
            }
            let (link, event) = self.coming.recv().await?;
            // It may still have something to say after it was closed.
            if self.links[link].is_some() {
                self.happened(link, event);
            }
        }
    }

    fn happened(&mut self, ix: usize, event: Event) {
        let event = match event {
            Event::Description {
                kind: SdpKind::Offer,
                sdp,
            } => {
                if let Some(link) = &mut self.links[ix]
                    && self.apart == Some(true)
                {
                    link.names = split(&sdp).1.into_iter().map(|line| line.name).collect();
                }
                Event::Description {
                    kind: SdpKind::Offer,
                    sdp,
                }
            }
            Event::Description {
                kind: SdpKind::Answer,
                sdp,
            } if self.apart == Some(true) => match self.own_answer(ix, sdp) {
                Some(event) => event,
                None => return,
            },
            Event::Candidate(candidate) => Event::Candidate(self.own_candidate(ix, candidate)),
            // They are told of together.
            Event::AllCandidates if ix != MAIN => return,
            Event::Ended(why) if ix != MAIN => {
                log::warn!("call: one of the connections ended: {why:?}");
                self.links[ix] = None;
                Event::Ended(why)
            }
            Event::Track { .. } => {
                if let Some(link) = &mut self.links[ix] {
                    link.agreed = true;
                }
                event
            }
            event => event,
        };
        self.ready.push_back((ix, event));
    }

    /// The answer of all, once it is there.
    fn own_answer(&mut self, ix: usize, sdp: String) -> Option<Event> {
        let link = self.links[ix].as_mut()?;
        if std::mem::take(&mut link.instead) {
            let name = link.names.first()?.clone();
            let found = sdp.lines().filter_map(|l| l.strip_prefix("a=candidate:"));
            self.ready.extend(found.map(|line| {
                let candidate = IceCandidate {
                    candidate: format!("candidate:{line}"),
                    mid: Some(name.clone()),
                    line: None,
                };
                (ix, Event::Candidate(candidate))
            }));
            return None;
        }
        let slot = self.answers.iter_mut().find(|(link, _)| *link == ix)?;
        slot.1 = Some(sdp);
        let answers: Option<Vec<_>> = self
            .answers
            .iter()
            .map(|(_, sdp)| sdp.as_deref().map(split))
            .collect();
        let answers = answers?;
        self.answers.clear();
        // What concerns a connection is in its line.
        let mut sdp: String = answers
            .first()?
            .0
            .split_inclusive("\r\n")
            .filter(|line| !is_group(line))
            .collect();
        let lines = answers.iter().flat_map(|(_, lines)| lines);
        sdp.extend(lines.map(|line| line.text.as_str()));
        Some(Event::Description {
            kind: SdpKind::Answer,
            sdp,
        })
    }

    fn own_candidate(&self, ix: usize, candidate: IceCandidate) -> IceCandidate {
        let link = self.links[ix].as_ref();
        match link.and_then(|link| link.names.first()) {
            Some(name) if self.apart == Some(true) => IceCandidate {
                mid: Some(name.clone()),
                line: None,
                ..candidate
            },
            _ => candidate,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_description_comes_apart_and_together() {
        let audio = "m=audio 9 X 1\r\na=mid:a\r\n";
        let video = "m=video 9 X 2\r\na=mid:v\r\n";
        let (head, lines) = split(&format!("v=0\r\n{audio}{video}"));
        assert_eq!(head, "v=0\r\n");
        assert_eq!((&*lines[0].name, &*lines[0].text), ("a", audio));
        assert!(lines[1].is_video() && !lines[1].is_refused());
        let refused = lines[1].refused();
        assert!(refused.is_refused());
        assert_eq!(
            whole(&head, &[lines[0].clone(), refused]),
            format!(
                "v=0\r\na=group:BUNDLE a\r\n{audio}{}",
                video.replace("video 9", "video 0")
            )
        );
    }
}
