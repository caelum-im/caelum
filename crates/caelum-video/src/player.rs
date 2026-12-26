// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Plays a video: a thread decodes a few pictures ahead, and the window
//! asks for the one to show now.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::SeekFrom;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, ensure};
use caelum_audio::track::{Feed, Packet, TELLING, Track};
use caelum_audio::{Audio, Playing};
use caelum_core::Part;

use crate::VideoFrame;
use crate::convert::Converter;
use crate::decode::{Decoder, Picture};
use crate::hardware::Cards;
use crate::media::{self, Input, Media, Micros, Piece, Source};

/// Pictures decoded ahead.
const AHEAD: usize = 6;
/// A picture this late is not worth converting.
const LATE: Micros = 60_000;
/// One is shown at least this often, however late.
const AT_LEAST_EVERY: Micros = 300_000;
/// Decoding this far behind jumps to a later key picture.
const FAR_BEHIND: Micros = 1_000_000;
/// The clock and the sound further apart than this are brought together at
/// once rather than bit by bit.
const APART: Micros = 80_000;
/// A file whose first this many pictures are all damaged does not play.
const MOST_DAMAGED: usize = 60;
/// No encoded picture is larger.
const LARGEST_SAMPLE: u32 = 64 * 1024 * 1024;
/// Once the film ran into what is still downloading, it goes on when this
/// much more of it is here, not to stop again right away.
const CUSHION: Micros = 2_000_000;
/// How often the thread looks up from waiting for the download.
const LOOK_UP: Duration = Duration::from_millis(50);

/// Where playback stands.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub position: Duration,
    pub duration: Option<Duration>,
    /// It plays, or will once it has loaded.
    pub playing: bool,
    /// The picture to go on with is not there yet.
    pub loading: bool,
    /// It played to the end.
    pub finished: bool,
    pub muted: bool,
    /// Width and height in pixels, once known.
    pub size: Option<(u32, u32)>,
    /// Why it cannot play.
    pub error: Option<String>,
}

/// What the window and the decoding thread share.
#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[derive(Default)]
struct State {
    /// Pictures to show and when, in order.
    ready: VecDeque<(Micros, VideoFrame)>,
    /// Where to go on decoding from, for the thread to take.
    seek: Option<Micros>,
    /// There are no more pictures.
    ended: bool,
    /// The next picture is still downloading.
    starved: bool,
    /// The player is gone.
    stop: bool,
    /// Where playback stands, while it plays.
    now: Option<Micros>,
    /// How large the pictures show, in the screen's pixels.
    fit: (u32, u32),
    /// The size and duration, once the file is read.
    opened: Option<((u32, u32), Micros)>,
    /// The sound, once the file is read, for the player to take.
    sound: Option<Track>,
    error: Option<String>,
}

pub struct Player {
    shared: Arc<Shared>,
    audio: Rc<Audio>,
    clock: RefCell<Clock>,
}

struct Clock {
    /// Where playback stood at `since`, or stands while it does not run.
    base: Micros,
    since: Option<Instant>,
    playing: bool,
    /// The first picture of where it goes on is not there yet.
    waiting: bool,
    /// Where to go after that one, sought meanwhile.
    then: Option<Micros>,
    finished: bool,
    muted: bool,
    sound: Option<Playing>,
    size: Option<(u32, u32)>,
    duration: Option<Micros>,
    /// How wide the last picture is that was handed out.
    shown: u32,
}

fn duration(at: Micros) -> Duration {
    Duration::from_micros(at.max(0) as u64)
}

impl Clock {
    /// Where playback stands. The sound's own position moves in steps, as
    /// the device asks for more, so the clock runs by itself and is only
    /// nudged towards it.
    fn now(&mut self) -> Micros {
        let Some(since) = self.since else {
            return self.base;
        };
        let elapsed = i64::try_from(since.elapsed().as_micros()).unwrap_or(0);
        let mut now = self.base.saturating_add(elapsed);
        if let Some(sound) = &self.sound {
            let heard = i64::try_from(sound.position().as_micros()).unwrap_or(now);
            let apart = heard - now;
            now += if apart.abs() > APART {
                apart
            } else {
                apart / 16
            };
            self.base = now;
            self.since = Some(Instant::now());
        }
        now
    }

    /// Runs, if it should and can.
    fn run(&mut self) {
        if !self.playing || self.waiting || self.since.is_some() {
            return;
        }
        if let Some(sound) = &self.sound {
            if let Err(e) = sound.seek(duration(self.base)) {
                log::warn!("{e:#}");
            }
            sound.resume();
        }
        self.since = Some(Instant::now());
    }

    fn stop(&mut self) {
        self.base = self.now();
        self.since = None;
        if let Some(sound) = &self.sound {
            sound.pause();
        }
    }
}

impl Player {
    /// Opens a film and starts playing it. That it cannot play shows in
    /// [`Self::status`] later on.
    pub fn open(source: Source, audio: Rc<Audio>) -> Result<Self> {
        Self::open_with(source, audio, Cards::here())
    }

    pub(crate) fn open_with(source: Source, audio: Rc<Audio>, cards: Cards) -> Result<Self> {
        let shared = Arc::new(Shared::default());
        shared.lock().fit = (u32::MAX, u32::MAX);
        let theirs = shared.clone();
        std::thread::Builder::new()
            .name("caelum-video".into())
            .spawn(move || {
                if let Err(e) = decode(&source, &theirs, &cards) {
                    log::info!("video: {e:#}");
                    theirs.lock().error = Some(format!("{e:#}"));
                }
            })
            .context("cannot start decoding")?;
        Ok(Self {
            shared,
            audio,
            clock: RefCell::new(Clock {
                base: 0,
                since: None,
                playing: true,
                waiting: true,
                then: None,
                finished: false,
                muted: false,
                sound: None,
                size: None,
                duration: None,
                shown: 0,
            }),
        })
    }

    /// Goes on, or starts again from the start at the end.
    pub fn play(&self) {
        let mut clock = self.clock.borrow_mut();
        if clock.finished {
            self.go_to(&mut clock, 0);
        }
        clock.playing = true;
        clock.run();
    }

    pub fn pause(&self) {
        let mut clock = self.clock.borrow_mut();
        clock.playing = false;
        clock.stop();
        self.shared.lock().now = None;
    }

    pub fn set_muted(&self, muted: bool) {
        let mut clock = self.clock.borrow_mut();
        clock.muted = muted;
        if let Some(sound) = &clock.sound {
            sound.set_volume(if muted { 0. } else { 1. });
        }
    }

    pub fn seek(&self, to: Duration) {
        let mut clock = self.clock.borrow_mut();
        let to = i64::try_from(to.as_micros()).unwrap_or(i64::MAX);
        let to = to.min(clock.duration.unwrap_or(i64::MAX));
        if clock.waiting {
            // While a finger drags along, each picture still gets to show.
            clock.base = to;
            clock.then = Some(to);
        } else {
            self.go_to(&mut clock, to);
        }
    }

    fn go_to(&self, clock: &mut Clock, to: Micros) {
        clock.stop();
        clock.base = to;
        clock.finished = false;
        clock.waiting = true;
        clock.then = None;
        let mut state = self.shared.lock();
        state.ready.clear();
        state.ended = false;
        state.seek = Some(to);
        state.now = None;
        self.shared.changed.notify_all();
    }

    pub fn status(&self) -> Status {
        let mut clock = self.clock.borrow_mut();
        Status {
            position: duration(clock.now().min(clock.duration.unwrap_or(i64::MAX))),
            duration: clock.duration.map(duration),
            playing: clock.playing,
            loading: clock.waiting,
            finished: clock.finished,
            muted: clock.muted,
            size: clock.size,
            error: self.shared.lock().error.clone(),
        }
    }

    /// The picture to show now, if it is another than the last one, made
    /// to show in `fit`, in the screen's pixels. To be called often enough
    /// for the video to play.
    pub fn frame(&self, fit: (u32, u32)) -> Option<VideoFrame> {
        let mut clock = self.clock.borrow_mut();
        let frame = self.due(&mut clock, fit)?;
        clock.shown = frame.width;
        Some(frame)
    }

    fn due(&self, clock: &mut Clock, fit: (u32, u32)) -> Option<VideoFrame> {
        let mut state = self.shared.lock();
        let before = std::mem::replace(&mut state.fit, fit);
        // Zoomed in while paused, the picture is decoded again, sharper.
        let blurred = clock.size.is_some_and(|(w, _)| clock.shown < w.min(fit.0));
        if fit.0 > before.0 && blurred && !clock.playing && !clock.waiting {
            drop(state);
            let (to, finished) = (clock.base, clock.finished);
            self.go_to(clock, to);
            clock.finished = finished;
            return None;
        }
        if clock.size.is_none()
            && let Some((size, length)) = state.opened
        {
            clock.size = Some(size);
            clock.duration = Some(length).filter(|&l| l > 0);
        }
        if let Some(track) = state.sound.take() {
            // Opening the sound device takes a moment.
            drop(state);
            match self.audio.load(track) {
                Ok(sound) => {
                    sound.set_volume(if clock.muted { 0. } else { 1. });
                    clock.sound = Some(sound);
                }
                Err(e) => log::warn!("playing without sound: {e:#}"),
            }
            state = self.shared.lock();
        }
        let mut due = None;
        if state.starved && state.ready.is_empty() && !clock.waiting {
            clock.stop();
            clock.waiting = true;
        }
        let there = state.ended || !state.ready.is_empty() && !state.starved;
        if clock.waiting && state.seek.is_none() && there {
            clock.waiting = false;
            due = state.ready.pop_front();
            if let Some(to) = clock.then.take() {
                drop(state);
                self.go_to(clock, to);
                return due.map(|(_, frame)| frame);
            }
            clock.run();
        }
        let now = clock.now();
        state.now = clock.since.is_some().then_some(now);
        while state.ready.front().is_some_and(|(at, _)| *at <= now) {
            due = state.ready.pop_front();
        }
        let over = state.ended && state.ready.is_empty();
        if clock.since.is_some() && over && now >= clock.duration.unwrap_or(0) {
            clock.stop();
            clock.base = clock.duration.unwrap_or(now);
            clock.playing = false;
            clock.finished = true;
            state.now = None;
        }
        drop(state);
        self.shared.changed.notify_all();
        due.map(|(_, frame)| frame)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.changed.notify_all();
    }
}

/// The decoding thread, from opening the file until the player goes.
fn decode(source: &Source, shared: &Shared, cards: &Cards) -> Result<()> {
    let mut media = media::open(source)?;
    let mut decoder = Decoder::new(&media.codec, media.color)?;
    decoder.speed_up(cards);
    let mut supply = None;
    let mut track = None;
    if let Some(sound) = media.sound.take() {
        let mut sounds = Supply::new(source, sound.pieces)?;
        while !sounds.tells() {
            if shared.lock().stop {
                return Ok(());
            }
            sounds.wait();
        }
        track = Track::new(sound.codec, sounds.feed.clone())
            .inspect_err(|e| log::info!("playing without sound: {e:#}"))
            .ok();
        supply = track.is_some().then_some(sounds);
    }
    {
        let mut state = shared.lock();
        state.sound = track;
        state.opened = Some((media.rotation.turned(media.size), media.duration));
    }
    let mut thread = Thread {
        file: source.input()?,
        shared,
        media: &media,
        converter: Converter::default(),
        from: Some(0),
        held: None,
        last: Micros::MIN,
        starved: None,
    };
    let mut next = 0;
    let mut encoded = Vec::new();
    let mut pictures = Vec::new();
    let mut damaged = 0;
    let mut worked = false;
    loop {
        if let Some(sounds) = &mut supply {
            sounds.go_on();
        }
        // Wait at the end for a seek back.
        let mut state = shared.lock();
        if state.ended
            && state.seek.is_none()
            && !state.stop
            && let Some(sounds) = supply.as_mut().filter(|s| !s.over())
        {
            // The sound may go on for longer.
            drop(state);
            sounds.wait();
            continue;
        }
        while state.ended && state.seek.is_none() && !state.stop {
            state = shared
                .changed
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
        if state.stop {
            return Ok(());
        }
        let seek = state.seek.take();
        let now = state.now;
        drop(state);
        if let Some(to) = seek {
            next = key_before(&media, to);
            decoder.jump()?;
            pictures.clear();
            thread.from = Some(to);
            thread.starved = None;
            shared.lock().starved = false;
            thread.held = None;
            thread.last = Micros::MIN;
        } else if let Some(now) = now
            && let Some(sample) = media.samples.get(next)
            && sample.at < now - FAR_BEHIND
        {
            let key = key_before(&media, now);
            if key > next {
                log::debug!("video: too slow, skipping {} pictures", key - next);
                next = key;
                decoder.jump()?;
                pictures.clear();
            }
        }

        if let Some(&sample) = media.samples.get(next) {
            if let Source::Arriving(file) = source
                && file.part(end_of(sample.offset, sample.size)) == Part::OnItsWay
            {
                let state = &mut *shared.lock();
                state.starved = true;
                thread.starved = Some(sample.at);
            }
            if let Some(from) = thread.starved
                && let Source::Arriving(file) = source
            {
                // Those until then take no longer to come than to play, at
                // worst.
                let enough = media.samples[next..]
                    .iter()
                    .take_while(|s| s.at < from.saturating_add(CUSHION))
                    .map(|s| end_of(s.offset, s.size))
                    .max()
                    .unwrap_or(0);
                if file.wait(enough, LOOK_UP) == Part::OnItsWay {
                    continue;
                }
                thread.starved = None;
                shared.lock().starved = false;
            }
            next += 1;
            let result = read(&mut *thread.file, sample.offset, sample.size, &mut encoded)
                .and_then(|()| decoder.decode(&encoded, sample.at, sample.key, &mut pictures));
            match result {
                Ok(()) => worked |= !pictures.is_empty(),
                Err(e) => {
                    log::debug!("video: {e:#}");
                    damaged += 1;
                    if !worked && (damaged >= MOST_DAMAGED || next == media.samples.len()) {
                        return Err(e);
                    }
                }
            }
        } else {
            decoder.finish(&mut pictures);
            worked |= !pictures.is_empty();
            ensure!(worked, "none of its pictures can be decoded");
        }
        let ended = next >= media.samples.len() && {
            decoder.finish(&mut pictures);
            true
        };
        if decoder.is_lost() {
            // Again from what showed last, on the processor.
            let from = thread.from.unwrap_or(thread.last);
            next = key_before(&media, from);
            decoder.jump()?;
            pictures.clear();
            thread.from = Some(from);
            thread.held = None;
            continue;
        }
        let color = decoder.color;
        let mut interrupted = false;
        for (at, picture) in pictures.drain(..) {
            if interrupted || !thread.show(at, picture, color)? {
                interrupted = true;
            }
        }
        if ended && !interrupted {
            // Sought past the last picture: that one.
            if let Some((at, picture)) = thread.held.take() {
                thread.from = None;
                interrupted = !thread.push(at, &picture, color)?;
            }
            let mut state = shared.lock();
            if !interrupted && state.seek.is_none() {
                state.ended = true;
            }
        }
    }
}

/// The key picture to start decoding at to show what is on at `at`.
fn key_before(media: &Media, at: Micros) -> usize {
    media
        .samples
        .iter()
        .rposition(|s| s.key && s.at <= at)
        .unwrap_or(0)
}

fn end_of(offset: u64, size: u32) -> u64 {
    offset.saturating_add(size.into())
}

/// Hands the sound over as it downloads.
struct Supply {
    source: Source,
    input: Box<dyn Input>,
    pieces: std::vec::IntoIter<Piece>,
    handed: usize,
    feed: Arc<Feed>,
}

impl Supply {
    fn new(source: &Source, pieces: Vec<Piece>) -> Result<Self> {
        let mut supply = Self {
            source: source.clone(),
            input: source.input()?,
            pieces: pieces.into_iter(),
            handed: 0,
            feed: Arc::default(),
        };
        supply.go_on();
        Ok(supply)
    }

    /// The whole sound is handed over.
    fn over(&self) -> bool {
        self.pieces.as_slice().is_empty()
    }

    /// Enough is handed over to tell the format.
    fn tells(&self) -> bool {
        self.over() || self.handed >= TELLING
    }

    /// Hands over what has come since.
    fn go_on(&mut self) {
        while let Some(&piece) = self.pieces.as_slice().first() {
            if let Source::Arriving(file) = &self.source
                && file.part(end_of(piece.offset, piece.size)) == Part::OnItsWay
            {
                return;
            }
            let mut data = Vec::new();
            if let Err(e) = read(&mut *self.input, piece.offset, piece.size, &mut data) {
                log::info!("the sound ends early: {e:#}");
                self.pieces = Vec::new().into_iter();
                break;
            }
            self.pieces.next();
            self.handed += 1;
            self.feed.push(Packet { at: piece.at, data });
        }
        self.feed.finish();
    }

    /// Waits a moment for the next piece, and hands it over if it came.
    fn wait(&mut self) {
        if let (Some(piece), Source::Arriving(file)) =
            (self.pieces.as_slice().first(), &self.source)
        {
            file.wait(end_of(piece.offset, piece.size), LOOK_UP);
        }
        self.go_on();
    }
}

fn read(input: &mut dyn Input, offset: u64, size: u32, into: &mut Vec<u8>) -> Result<()> {
    ensure!(size <= LARGEST_SAMPLE, "a sample of {size} bytes");
    into.resize(size as usize, 0);
    input.seek(SeekFrom::Start(offset))?;
    input
        .read_exact(into)
        .map_err(|e| anyhow!("cannot read the file: {e}"))
}

struct Thread<'a> {
    file: Box<dyn Input>,
    shared: &'a Shared,
    media: &'a Media,
    converter: Converter,
    /// Until the picture that is on at this time, none shows.
    from: Option<Micros>,
    /// The last picture before `from`, which is the one on then unless the
    /// next one starts by then too.
    held: Option<(Micros, Picture)>,
    /// When the last picture handed over shows.
    last: Micros,
    /// When the picture shows that the download has yet to reach.
    starved: Option<Micros>,
}

impl Thread<'_> {
    /// Hands a decoded picture over, or drops it if it is before what was
    /// sought. Says no once the player seeks again or goes.
    fn show(&mut self, at: Micros, picture: Picture, color: media::Color) -> Result<bool> {
        if let Some(from) = self.from {
            if at <= from {
                self.held = Some((at, picture));
                let state = self.shared.lock();
                return Ok(state.seek.is_none() && !state.stop);
            }
            self.from = None;
            if let Some((at, picture)) = self.held.take()
                && !self.push(at, &picture, color)?
            {
                return Ok(false);
            }
        }
        self.push(at, &picture, color)
    }

    fn push(&mut self, at: Micros, picture: &Picture, color: media::Color) -> Result<bool> {
        let fit = {
            let mut state = self.shared.lock();
            loop {
                if state.stop || state.seek.is_some() {
                    return Ok(false);
                }
                if state.ready.len() < AHEAD {
                    break;
                }
                state = self
                    .shared
                    .changed
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
            let late = state.now.is_some_and(|now| at < now - LATE);
            if late && at < self.last.saturating_add(AT_LEAST_EVERY) {
                return Ok(true);
            }
            state.fit
        };
        let frame = self
            .converter
            .convert(picture, color, self.media.rotation, fit)?;
        self.last = at;
        let mut state = self.shared.lock();
        if state.stop || state.seek.is_some() {
            return Ok(false);
        }
        state.ready.push_back((at, frame));
        Ok(true)
    }
}
