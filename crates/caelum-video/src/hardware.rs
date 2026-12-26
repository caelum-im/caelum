// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Has the graphics card decode a video, through a [`helper`] process.
//!
//! It is not trusted at first: the decoder on the processor goes on until
//! the card's first pictures were the same, as H.264 says they are to be.

use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::io::{BufReader, Read, Write};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};

use crate::decode::{Chroma, Picture};
use crate::helper::{self, Answer, Nv12, Order};
use crate::media::Micros;

/// So many pictures have to be the same.
const TRIAL: usize = 12;
/// A helper this many pictures behind the processor is of no use.
const FAR_BEHIND: usize = 300;
/// A card may have this many pictures in work besides those that wait for
/// others to show first.
const IN_WORK: usize = 4;
/// A card that takes longer for one hangs.
const HANGS: Duration = Duration::from_secs(2);
/// The processor decodes pictures of up to this many pixels with ease.
const WITH_EASE: u32 = 1280 * 720;

/// The way to a helper: its input, its output, and the process, if it is
/// one.
pub struct Helper {
    pub orders: Box<dyn Write + Send>,
    pub answers: Box<dyn Read + Send>,
    pub process: Option<Child>,
}

/// Starts helpers.
#[derive(Clone)]
pub struct Cards {
    start: Arc<dyn Fn() -> Result<Helper> + Send + Sync>,
    /// For videos with more pixels than this.
    above: u32,
    /// There is no card, or one that did not do.
    none: Arc<AtomicBool>,
}

impl Cards {
    /// This computer's.
    pub fn here() -> Self {
        static NONE: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);
        let mut none = NONE.lock().unwrap_or_else(|e| e.into_inner());
        Self {
            start: Arc::new(start),
            above: WITH_EASE,
            none: none.get_or_insert_default().clone(),
        }
    }

    #[cfg(test)]
    pub fn new(start: impl Fn() -> Result<Helper> + Send + Sync + 'static) -> Self {
        Self {
            start: Arc::new(start),
            above: 0,
            none: Arc::default(),
        }
    }

    /// Whether a video of this many pixels is for them.
    pub fn suit(&self, pixels: u32) -> bool {
        pixels > self.above && !self.none.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn are_given_up(&self) -> bool {
        self.none.load(Ordering::Relaxed)
    }
}

fn start() -> Result<Helper> {
    let mut process = helper::command()
        .context("this program has no helper")?
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("cannot start the helper")?;
    Ok(Helper {
        orders: Box::new(process.stdin.take().context("no input")?),
        answers: Box::new(process.stdout.take().context("no output")?),
        process: Some(process),
    })
}

/// Ends the helper and waits for it, so that nothing of it stays.
struct Process(Option<Child>);

impl Drop for Process {
    fn drop(&mut self) {
        let Some(mut process) = self.0.take() else {
            return;
        };
        let _ = process.kill();
        // One stuck in a driver may take its time.
        let _ = std::thread::Builder::new()
            .name("caelum-video-end".into())
            .spawn(move || process.wait());
    }
}

/// A video at the graphics card.
pub struct Hardware {
    orders: Sender<Order>,
    answers: Receiver<Result<Answer>>,
    _process: Process,
    cards: Cards,
    /// Pictures that wait for others to show first, at most.
    reorder: usize,
    /// Encoded pictures sent whose pictures did not come back yet.
    waiting: usize,
    /// It has yet to say so many times that it finished. The pictures until
    /// then are from before a jump.
    finishing: usize,
    /// The pictures up to this one were shown already.
    shown: Micros,
    trial: Option<Trial>,
}

#[derive(Default)]
struct Trial {
    same: usize,
    /// What the processor made of the pictures.
    expected: VecDeque<(Micros, u64)>,
    /// The card's, until the processor has them too.
    ahead: VecDeque<(Micros, Picture)>,
}

impl Hardware {
    pub fn new(cards: &Cards, reorder: usize) -> Result<Self> {
        let Helper {
            orders: mut to,
            answers: from,
            process,
        } = (cards.start)()?;
        let process = Process(process);
        let (orders, ordered) = channel::<Order>();
        let (answer, answers) = channel();
        // Each blocks while the helper is busy with the other.
        std::thread::Builder::new()
            .name("caelum-video-to".into())
            .spawn(move || {
                while let Ok(order) = ordered.recv() {
                    if order.write(&mut to).is_err() {
                        break;
                    }
                }
            })?;
        std::thread::Builder::new()
            .name("caelum-video-from".into())
            .spawn(move || {
                let mut from = BufReader::new(from);
                loop {
                    let said = Answer::read(&mut from);
                    let over = said.is_err();
                    if answer.send(said).is_err() || over {
                        break;
                    }
                }
            })?;
        Ok(Self {
            orders,
            answers,
            _process: process,
            cards: cards.clone(),
            reorder,
            waiting: 0,
            finishing: 0,
            shown: Micros::MIN,
            trial: Some(Trial::default()),
        })
    }

    /// Its pictures were the same, and are the ones to show.
    pub fn is_trusted(&self) -> bool {
        self.trial.is_none()
    }

    /// Sends an encoded picture, as in H.264's Annex B.
    pub fn send(&mut self, at: Micros, data: Vec<u8>) -> Result<()> {
        ensure!(
            self.trial.is_none() || self.waiting < FAR_BEHIND,
            "it takes too long"
        );
        self.waiting += 1;
        self.order(Order::Decode(at, data));
        Ok(())
    }

    /// To a helper that is gone, too: why, its last answer says.
    fn order(&self, order: Order) {
        let _ = self.orders.send(order);
    }

    /// Takes the next picture there is, waiting for it as long as `wait`
    /// says. An error, unless one is there by then.
    fn next(&mut self, wait: Option<Duration>) -> Result<Option<(Micros, Picture)>> {
        loop {
            let said = match wait {
                None => match self.answers.try_recv() {
                    Ok(said) => said,
                    Err(TryRecvError::Empty) => return Ok(None),
                    Err(TryRecvError::Disconnected) => bail!("the helper is gone"),
                },
                Some(wait) => match self.answers.recv_timeout(wait) {
                    Ok(said) => said,
                    Err(RecvTimeoutError::Timeout) => {
                        self.give_up();
                        bail!("the graphics card hangs");
                    }
                    Err(RecvTimeoutError::Disconnected) => bail!("the helper is gone"),
                },
            };
            match said {
                Ok(Answer::Picture(..)) if self.finishing > 0 => {}
                Ok(Answer::Picture(at, picture)) => {
                    self.waiting = self.waiting.saturating_sub(1);
                    if at > self.shown {
                        return Ok(Some((at, picture.into())));
                    }
                }
                Ok(Answer::Finished) => {
                    self.finishing = self.finishing.saturating_sub(1);
                    return Ok(None);
                }
                // The next video may be another matter.
                Ok(Answer::Failed(why)) => bail!("{why}"),
                Ok(Answer::NoCard) => {
                    self.give_up();
                    bail!("no graphics card here decodes videos");
                }
                Err(e) => {
                    self.give_up();
                    return Err(e.context("the helper broke down"));
                }
            }
        }
    }

    /// Later videos are not to try it again.
    fn give_up(&self) {
        self.cards.none.store(true, Ordering::Relaxed);
    }

    /// Adds the pictures that are ready, once it is trusted.
    pub fn pictures(&mut self, out: &mut Vec<(Micros, Picture)>) -> Result<()> {
        loop {
            let full = self.finishing > 0 || self.waiting > self.reorder + IN_WORK;
            let finishing = self.finishing;
            match self.next(full.then_some(HANGS))? {
                Some(picture) => out.push(picture),
                None if self.finishing < finishing => {}
                None => return Ok(()),
            }
        }
    }

    /// Compares its pictures with those that the processor decoded since, of
    /// which it adds more to `out` once they are found to be the same.
    pub fn compare(&mut self, out: &mut Vec<(Micros, Picture)>, since: usize) -> Result<()> {
        let mut ready = Vec::new();
        loop {
            let finishing = self.finishing;
            match self.next(None)? {
                Some(picture) => ready.push(picture),
                None if self.finishing < finishing => {}
                None => break,
            }
        }
        let Some(trial) = &mut self.trial else {
            return Ok(());
        };
        trial.ahead.extend(ready);
        let new = out[since..].iter();
        trial.expected.extend(new.map(|(at, p)| (*at, sum(p))));
        while let (Some((at, picture)), Some((expected_at, expected))) =
            (trial.ahead.front(), trial.expected.front())
        {
            ensure!(
                at == expected_at && sum(picture) == *expected,
                "the graphics card's pictures are not the same"
            );
            trial.ahead.pop_front();
            trial.expected.pop_front();
            trial.same += 1;
        }
        if trial.same < TRIAL {
            return Ok(());
        }
        // Those the processor had and the card did not are yet to come.
        if let Some((at, _)) = trial.expected.back() {
            self.shown = *at;
        }
        out.extend(std::mem::take(&mut trial.ahead));
        self.trial = None;
        log::debug!("video: the graphics card decodes it from now on");
        Ok(())
    }

    /// Adds the pictures still on their way, at the end of the video.
    pub fn finish(&mut self, out: &mut Vec<(Micros, Picture)>) -> Result<()> {
        if self.waiting == 0 {
            return Ok(());
        }
        self.order(Order::Finish);
        loop {
            // What it finishes is wanted here, unlike before a jump.
            let finishing = self.finishing;
            match self.next(Some(HANGS))? {
                Some(picture) => out.push(picture),
                None if self.finishing < finishing => {}
                None => break,
            }
        }
        ensure!(self.waiting == 0, "the graphics card left pictures out");
        self.shown = Micros::MIN;
        Ok(())
    }

    /// It goes on at another key picture.
    pub fn jump(&mut self) {
        self.shown = Micros::MIN;
        if let Some(trial) = &mut self.trial {
            trial.expected.clear();
            trial.ahead.clear();
        }
        if self.waiting > 0 {
            self.waiting = 0;
            self.finishing += 1;
            self.order(Order::Finish);
        }
    }
}

/// A number that is the same for the same pictures.
fn sum(picture: &Picture) -> u64 {
    let (w, h) = (picture.width as usize, picture.height as usize);
    let mut sum = DefaultHasher::new();
    (w, h, picture.chroma == Chroma::Quarter).hash(&mut sum);
    let half = (w.div_ceil(2), h.div_ceil(2));
    for (i, (w, h)) in [(w, h), half, half].into_iter().enumerate() {
        for row in picture.planes[i].chunks(picture.strides[i].max(1)).take(h) {
            sum.write(&row[..w.min(row.len())]);
        }
    }
    sum.finish()
}

impl From<Nv12> for Picture {
    fn from(picture: Nv12) -> Self {
        let Nv12 {
            width,
            height,
            data: mut brightness,
        } = picture;
        let color = brightness.split_off(width as usize * height as usize);
        let (pairs, _) = color.as_chunks::<2>();
        Self {
            width,
            height,
            planes: [
                brightness,
                pairs.iter().map(|p| p[0]).collect(),
                pairs.iter().map(|p| p[1]).collect(),
            ],
            strides: [width as usize, width as usize / 2, width as usize / 2],
            chroma: Chroma::Quarter,
        }
    }
}
