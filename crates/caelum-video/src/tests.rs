// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Plays the videos in `tests/videos`. What their pictures decode to was
//! written down by FFmpeg, in the `.crc` files (`-f framecrc`; for the
//! 10-bit ones from the upper 8 bits).

use std::collections::BTreeSet;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use caelum_audio::Audio;
use caelum_audio::track::{Feed, Packet, Track};
use caelum_core::Arriving;

use crate::convert::Converter;
use crate::decode::{Chroma, Decoder, Picture};
use crate::hardware::{Cards, Helper};
use crate::helper::{Card, Gpu, Nv12, Pictures, serve};
use crate::media::{self, Media, Micros, Rotation, Source};
use crate::{Player, VideoFrame};

const VIDEOS: [&str; 7] = [
    "h264.mp4",
    "fragmented.mp4",
    "hevc10.mov",
    "vp9.webm",
    "vp8.webm",
    "av1.webm",
    "av1-10.mp4",
];

fn video(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/videos")
        .join(name)
}

fn film(name: &str) -> Source {
    Source::File(video(name))
}

/// The sound of the file at `path`, as far as it can be read.
fn feed(path: &Path, pieces: &[media::Piece]) -> Arc<Feed> {
    let mut file = std::fs::File::open(path).unwrap();
    let packets = pieces.iter().map_while(|piece| {
        let mut data = vec![0; piece.size as usize];
        file.seek(SeekFrom::Start(piece.offset)).ok()?;
        file.read_exact(&mut data).ok()?;
        Some(Packet { at: piece.at, data })
    });
    Feed::whole(packets.collect())
}

/// Decodes all pictures.
fn decoded(path: &Path) -> Result<(Media, Vec<(Micros, Picture)>)> {
    let media = media::open(&Source::File(path.to_owned()))?;
    let mut decoder = Decoder::new(&media.codec, media.color)?;
    let mut file = std::fs::File::open(path)?;
    let mut pictures = Vec::new();
    for sample in &media.samples {
        let mut data = vec![0; sample.size as usize];
        file.seek(SeekFrom::Start(sample.offset))?;
        file.read_exact(&mut data)?;
        decoder.decode(&data, sample.at, sample.key, &mut pictures)?;
    }
    decoder.finish(&mut pictures);
    Ok((media, pictures))
}

/// The checksum FFmpeg writes: Adler-32, but starting from zero.
fn checksum(picture: &Picture) -> u32 {
    let (w, h) = (picture.width as usize, picture.height as usize);
    let (color_width, color_height) = match picture.chroma {
        Chroma::Quarter => (w.div_ceil(2), h.div_ceil(2)),
        Chroma::Half => (w.div_ceil(2), h),
        Chroma::Full => (w, h),
    };
    let sizes = [
        (w, h),
        (color_width, color_height),
        (color_width, color_height),
    ];
    let (mut a, mut b) = (0u32, 0u32);
    for (i, (w, h)) in sizes.into_iter().enumerate() {
        for row in picture.planes[i].chunks(picture.strides[i]).take(h) {
            for &sample in &row[..w] {
                a = (a + u32::from(sample)) % 65521;
                b = (b + a) % 65521;
            }
        }
    }
    b << 16 | a
}

/// Checks the pictures of the video at `path` against FFmpeg's.
fn check(path: &Path) {
    let expected = std::fs::read_to_string(format!("{}.crc", path.display())).unwrap();
    let base = expected
        .lines()
        .find_map(|line| line.strip_prefix("#tb 0: "))
        .and_then(|base| base.split_once('/'))
        .map(|(n, d)| n.parse::<f64>().unwrap() / d.parse::<f64>().unwrap())
        .unwrap();
    let expected: Vec<(f64, u32)> = expected
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let fields: Vec<_> = line.split(',').map(str::trim).collect();
            let sum = u32::from_str_radix(&fields[5][2..], 16).unwrap();
            (fields[2].parse::<f64>().unwrap() * base, sum)
        })
        .collect();
    let (_, pictures) = decoded(path).unwrap();
    assert!(
        pictures.len() >= expected.len(),
        "{path:?}: {} pictures of {}",
        pictures.len(),
        expected.len()
    );
    for (i, ((at, picture), (time, sum))) in pictures.iter().zip(&expected).enumerate() {
        assert!(
            (*at as f64 / 1e6 - time).abs() < 0.002,
            "{path:?}: picture {i} at {at}, not {time}"
        );
        assert_eq!(checksum(picture), *sum, "{path:?}: picture {i}");
    }
}

#[test]
fn pictures_decode_as_in_ffmpeg() {
    for name in VIDEOS {
        check(&video(name));
    }
}

/// `CAELUM_VIDEOS=directory cargo test -p caelum-video -- --ignored`
#[test]
#[ignore = "needs videos with .crc files in CAELUM_VIDEOS"]
fn other_videos_decode_as_in_ffmpeg() {
    let directory = std::env::var("CAELUM_VIDEOS").unwrap();
    for entry in std::fs::read_dir(directory).unwrap() {
        let sums = entry.unwrap().path();
        if sums.extension().is_some_and(|e| e == "crc") {
            let path = sums.with_extension("");
            let start = Instant::now();
            check(&path);
            println!("{path:?}: {:?}", start.elapsed());
        }
    }
}

#[test]
fn sound_lasts_as_long_as_the_pictures() {
    for name in VIDEOS {
        let media = media::open(&film(name)).unwrap();
        let end = media.duration as f64 / 1e6;
        // The fragmented one starts two pictures late.
        assert!((1.95..2.15).contains(&end), "{name}: {end}");
        let sound = media.sound.unwrap();
        let track = Track::new(sound.codec, feed(&video(name), &sound.pieces)).unwrap();
        use caelum_audio::Source as _;
        let rate = f64::from(track.sample_rate().get()) * f64::from(track.channels().get());
        let samples: Vec<f32> = track.collect();
        let end = samples.len() as f64 / rate;
        assert!((1.95..2.2).contains(&end), "{name}: sound of {end}");
        let loudest = samples.iter().fold(0f32, |a, b| a.max(b.abs()));
        assert!((0.05..0.5).contains(&loudest), "{name}: {loudest}");
    }
}

#[test]
fn a_turned_video_says_so() {
    let media = media::open(&film("rotated.mp4")).unwrap();
    assert_eq!(media.rotation, Rotation::ThreeQuarters);
}

/// Plays until `until`, and returns the pictures it showed.
fn play(player: &Player, until: impl Fn(&Player) -> bool) -> Vec<(Duration, VideoFrame)> {
    let start = Instant::now();
    let mut frames = Vec::new();
    while !until(player) {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "{:?}",
            player.status()
        );
        if let Some(frame) = player.frame((96, 96)) {
            frames.push((player.status().position, frame));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    frames
}

#[test]
fn a_video_plays_seeks_and_plays_again() {
    let player = Player::open(film("rotated.mp4"), Rc::new(Audio::default())).unwrap();
    player.set_muted(true);
    let frames = play(&player, |p| p.status().finished);
    let status = player.status();
    assert_eq!(status.size, Some((108, 192)));
    assert_eq!(status.position, status.duration.unwrap());
    assert!(!status.playing);
    // Two seconds of 15 pictures each. A busy machine skips some.
    assert!((10..=30).contains(&frames.len()), "{}", frames.len());
    for (_, frame) in &frames {
        assert_eq!((frame.width, frame.height), (54, 96));
        assert_eq!(frame.bgra.len(), 54 * 96 * 4);
    }

    // The picture there shows although it is paused.
    player.seek(Duration::from_millis(1500));
    let frames = play(&player, |p| !p.status().loading);
    assert_eq!(frames.len(), 1);
    assert_eq!(player.status().position, Duration::from_millis(1500));
    std::thread::sleep(Duration::from_millis(50));
    assert!(player.frame((96, 96)).is_none());

    player.play();
    play(&player, |p| p.status().finished);
    player.play();
    play(&player, |p| {
        p.status().position > Duration::from_millis(100)
    });
    assert!(player.status().position < Duration::from_millis(1000));
}

/// The index of h264.mp4 moved to its start, as servers and apps that
/// prepare videos for this write them.
fn index_first(name: &str) -> Vec<u8> {
    let file = std::fs::read(video(name)).unwrap();
    let mut boxes = Vec::new();
    let mut at = 0;
    while at < file.len() {
        let size = u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        boxes.push(&file[at..at + size]);
        at += size;
    }
    let (index, rest): (Vec<&[u8]>, Vec<&[u8]>) = boxes.iter().partition(|b| &b[4..8] == b"moov");
    let mut index = index[0].to_vec();
    let before = file.windows(4).position(|w| w == b"moov").unwrap();
    let data = file.windows(4).position(|w| w == b"mdat").unwrap();
    if before > data {
        // The chunks move back by as much.
        let by = index.len() as u32;
        while let Some(at) = index.windows(4).position(|w| w == b"stco") {
            index[at..at + 4].copy_from_slice(b"STCO");
            let count = u32::from_be_bytes(index[at + 8..at + 12].try_into().unwrap());
            for i in 0..count as usize {
                let entry = &mut index[at + 12 + i * 4..][..4];
                let offset = u32::from_be_bytes((&*entry).try_into().unwrap());
                entry.copy_from_slice(&(offset + by).to_be_bytes());
            }
        }
        while let Some(at) = index.windows(4).position(|w| w == b"STCO") {
            index[at..at + 4].copy_from_slice(b"stco");
        }
    }
    [rest[0], &index]
        .into_iter()
        .chain(rest[1..].iter().copied())
        .flatten()
        .copied()
        .collect()
}

#[test]
fn a_video_plays_while_it_downloads() {
    let file = index_first("h264.mp4");
    let (arriving, mut sender) = Arriving::new(Some(file.len() as u64));
    let player = Player::open(Source::Arriving(arriving), Rc::new(Audio::default())).unwrap();
    player.set_muted(true);
    assert!(player.status().loading);
    // It plays what there is, then waits, and says so.
    let (start, end) = file.split_at(file.len() * 7 / 10);
    sender.push(start);
    play(&player, |p| !p.status().loading);
    play(&player, |p| p.status().loading);
    let stopped = player.status().position;
    assert!((500..1900).contains(&stopped.as_millis()), "{stopped:?}");
    std::thread::sleep(Duration::from_millis(100));
    assert!(player.frame((96, 96)).is_none());
    assert_eq!(player.status().position, stopped);
    sender.push(end);
    let shown = play(&player, |p| p.status().finished);
    assert!(!shown.is_empty());
    assert!(shown.iter().all(|(at, _)| *at >= stopped));
    sender.finish();
}

#[test]
fn a_video_whose_download_fails_says_so() {
    let file = index_first("h264.mp4");
    let (arriving, mut sender) = Arriving::new(Some(file.len() as u64));
    let player = Player::open(Source::Arriving(arriving), Rc::new(Audio::default())).unwrap();
    sender.push(&file[..100]);
    drop(sender);
    play(&player, |p| p.status().error.is_some());
}

#[test]
fn an_unknown_format_says_why() {
    let player = Player::open(film("unsupported.mp4"), Rc::new(Audio::default())).unwrap();
    play(&player, |p| p.status().error.is_some());
    println!("{:?}", player.status().error);
}

/// Opens, decodes and converts all there is at `path`. Errors are fine.
fn exercise(path: &Path) {
    let Ok(mut media) = media::open(&Source::File(path.to_owned())) else {
        return;
    };
    if let Some(sound) = media.sound.take()
        && let Ok(track) = Track::new(sound.codec, feed(path, &sound.pieces))
    {
        track.take(48_000 * 2 * 10).for_each(drop);
    }
    let Ok(mut decoder) = Decoder::new(&media.codec, media.color) else {
        return;
    };
    let mut file = std::fs::File::open(path).unwrap();
    let mut converter = Converter::default();
    let mut pictures = Vec::new();
    for sample in &media.samples {
        let mut encoded = Vec::new();
        let _ = file.seek(SeekFrom::Start(sample.offset));
        let _ = (&mut file)
            .take(sample.size.into())
            .read_to_end(&mut encoded);
        let _ = decoder.decode(&encoded, sample.at, sample.key, &mut pictures);
        for (_, picture) in pictures.drain(..) {
            let _ = converter.convert(&picture, decoder.color, media.rotation, (96, 96));
        }
    }
    decoder.finish(&mut pictures);
}

/// A sender can put anything in a file, and a panic would end Caelum. More
/// rounds: `CAELUM_ROUNDS=1000 CAELUM_SEED=1 cargo test -p caelum-video damaged`
#[test]
fn damaged_files_do_not_panic() {
    static PANICS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    let number = |name: &str, or: u64| std::env::var(name).map_or(or, |n| n.parse().unwrap());
    // Those of the decoders' own threads count too.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if info
            .location()
            .is_some_and(|l| !l.file().ends_with("tests.rs"))
        {
            PANICS.lock().unwrap().insert(info.to_string());
        }
        hook(info);
    }));
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("damaged");
    let mut random = 0x2545_f491_4f6c_dd1d_u64.wrapping_add(number("CAELUM_SEED", 0) << 32);
    let mut next = |below: usize| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        (random % below.max(1) as u64) as usize
    };
    for name in VIDEOS {
        let whole = std::fs::read(video(name)).unwrap();
        for round in 0..number("CAELUM_ROUNDS", 20) {
            let mut data = whole.clone();
            if round % 8 == 0 {
                data.truncate(1 + next(whole.len()));
            }
            // How the rest is laid out is at the start or the end.
            let part = if round % 2 == 0 { 2000 } else { data.len() };
            for _ in 0..=next(8) {
                let at = next(data.len().min(part));
                let at = if round % 3 == 0 {
                    data.len() - 1 - at
                } else {
                    at
                };
                data[at] = match next(4) {
                    0 => 0xff,
                    1 => 0,
                    _ => next(256) as u8,
                };
            }
            std::fs::write(&path, &data).unwrap();
            if std::panic::catch_unwind(|| exercise(&path)).is_err()
                && let Ok(keep) = std::env::var("CAELUM_KEEP")
            {
                std::fs::copy(&path, format!("{keep}/{round}-{name}")).unwrap();
            }
        }
    }
    let panics = PANICS.lock().unwrap();
    assert!(panics.is_empty(), "{panics:#?}");
}

/// What a stand-in for a graphics card does wrong, and after how many
/// pictures.
#[derive(Clone, Copy, Debug)]
enum Flaw {
    None,
    Absent,
    Wrong(usize),
    LeavesOut(usize),
    Fails(usize),
    Dies(usize),
    Hangs(usize),
}

/// Decodes as a graphics card does, on the processor.
struct StandIn {
    decoder: rust_h264::threading::ThreadedDecoder,
    times: BTreeSet<Micros>,
    to: Pictures,
    flaw: Flaw,
    fed: usize,
    given: usize,
}

impl StandIn {
    fn new(flaw: Flaw, to: Pictures) -> Self {
        Self {
            decoder: rust_h264::threading::ThreadedDecoder::with_max_depth(1, 2),
            times: BTreeSet::new(),
            to,
            flaw,
            fed: 0,
            given: 0,
        }
    }

    fn give(&mut self, frame: rust_h264::decoder::Frame) {
        let at = self.times.pop_first().unwrap();
        let mut data = frame.y;
        data.extend(frame.u.iter().zip(&frame.v).flat_map(|(u, v)| [*u, *v]));
        self.given += 1;
        match self.flaw {
            Flaw::Wrong(after) if self.given > after => data[0] ^= 1,
            Flaw::LeavesOut(after) if self.given > after => return,
            _ => {}
        }
        let (width, height) = (frame.width, frame.height);
        let picture = Nv12 {
            width,
            height,
            data,
        };
        (self.to)(at, picture);
    }
}

impl Card for StandIn {
    fn decode(&mut self, at: Micros, data: &[u8]) -> Result<()> {
        self.fed += 1;
        match self.flaw {
            Flaw::Fails(after) if self.fed > after => anyhow::bail!("it cannot"),
            // As a process does that is no more.
            Flaw::Dies(after) if self.fed > after => std::panic::panic_any("gone"),
            Flaw::Hangs(after) if self.fed > after => loop {
                std::thread::park();
            },
            _ => {}
        }
        self.times.insert(at);
        for nal in rust_h264::nal::parse_annex_b(data) {
            for frame in self.decoder.decode_nal(&nal)? {
                self.give(frame);
            }
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        for frame in self.decoder.flush() {
            self.give(frame);
        }
        self.times.clear();
        self.decoder = rust_h264::threading::ThreadedDecoder::with_max_depth(1, 2);
        Ok(())
    }
}

fn stand_in(flaw: Flaw) -> Cards {
    cards(move |to| Ok((!matches!(flaw, Flaw::Absent)).then(|| StandIn::new(flaw, to))))
}

/// Cards that `open` opens, without a process for it.
fn cards<C: Card>(
    open: impl Fn(Pictures) -> Result<Option<C>> + Copy + Send + Sync + 'static,
) -> Cards {
    Cards::new(move || {
        let (input, orders) = std::io::pipe()?;
        let (answers, output) = std::io::pipe()?;
        std::thread::spawn(move || {
            // Only its own thread ends.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                serve(input, output, open);
            }));
        });
        Ok(Helper {
            orders: Box::new(orders),
            answers: Box::new(answers),
            process: None,
        })
    })
}

/// When the pictures of a video show and what they are, decoded with the
/// help of a card, and whether the card did it in the end. It goes through
/// the video up to so many times, until the card did all of it once.
fn decoded_with(name: &str, cards: &Cards, times: usize) -> (Vec<(Micros, u32)>, bool) {
    let media = media::open(&film(name)).unwrap();
    let mut decoder = Decoder::new(&media.codec, media.color).unwrap();
    decoder.speed_up(cards);
    let mut file = std::fs::File::open(video(name)).unwrap();
    let mut all = std::collections::BTreeMap::new();
    let mut pictures = Vec::new();
    let mut next = 0;
    let mut time = 1;
    let mut on_card = false;
    while next < media.samples.len() {
        let sample = media.samples[next];
        let mut data = vec![0; sample.size as usize];
        file.seek(SeekFrom::Start(sample.offset)).unwrap();
        file.read_exact(&mut data).unwrap();
        decoder
            .decode(&data, sample.at, sample.key, &mut pictures)
            .unwrap();
        next += 1;
        if next == media.samples.len() {
            decoder.finish(&mut pictures);
        } else {
            // A little slower, for the card to keep up.
            std::thread::sleep(Duration::from_millis(5));
        }
        for (at, picture) in pictures.drain(..) {
            // Those from before a loss come again.
            let sum = checksum(&picture);
            assert_eq!(*all.entry(at).or_insert(sum), sum, "{name}: {at}");
        }
        if decoder.is_lost() {
            decoder.jump().unwrap();
            next = 0;
        } else if next == media.samples.len() && time < times && !on_card {
            time += 1;
            on_card = decoder.is_on_card();
            decoder.jump().unwrap();
            next = 0;
        }
    }
    (all.into_iter().collect(), decoder.is_on_card())
}

#[test]
fn a_graphics_card_shows_the_same() {
    for name in ["h264.mp4", "fragmented.mp4"] {
        let (_, pictures) = decoded(&video(name)).unwrap();
        let expected: Vec<_> = pictures.iter().map(|(at, p)| (*at, checksum(p))).collect();
        let (shown, on_card) = decoded_with(name, &stand_in(Flaw::None), 3);
        assert!(on_card);
        assert_eq!(shown, expected, "{name}");
    }
}

/// `cargo test -p caelum-video -- --ignored graphics_card`
#[test]
#[ignore = "needs a graphics card that decodes H.264"]
fn this_computers_graphics_card_shows_the_same() {
    let cards = cards(Gpu::open);
    for name in ["h264.mp4", "fragmented.mp4"] {
        let (_, pictures) = decoded(&video(name)).unwrap();
        let expected: Vec<_> = pictures.iter().map(|(at, p)| (*at, checksum(p))).collect();
        // Opening the card takes longer than so short a video.
        let (shown, on_card) = decoded_with(name, &cards, 50);
        assert!(on_card, "the card does not decode it, or not the same");
        assert_eq!(shown, expected, "{name}");
    }
}

#[test]
fn a_graphics_card_that_does_not_do_changes_nothing() {
    let (_, pictures) = decoded(&video("h264.mp4")).unwrap();
    let expected: Vec<_> = pictures.iter().map(|(at, p)| (*at, checksum(p))).collect();
    let flaws = [
        // Seen by the comparison.
        (Flaw::Absent, true),
        (Flaw::Wrong(0), false),
        (Flaw::Wrong(9), false),
        (Flaw::LeavesOut(3), false),
        (Flaw::Fails(2), false),
        (Flaw::Dies(2), true),
        (Flaw::Hangs(2), false),
        // Once it is trusted.
        (Flaw::Fails(24), false),
        (Flaw::Dies(24), true),
        (Flaw::LeavesOut(24), false),
        (Flaw::Hangs(24), true),
    ];
    std::thread::scope(|scope| {
        for (flaw, given_up) in flaws {
            let expected = &expected;
            scope.spawn(move || {
                let cards = stand_in(flaw);
                let (shown, on_card) = decoded_with("h264.mp4", &cards, 1);
                assert!(!on_card, "{flaw:?}");
                assert_eq!(&shown, expected, "{flaw:?}");
                assert_eq!(cards.are_given_up(), given_up, "{flaw:?}");
            });
        }
    });
}

/// Plays, jumps back and forth and plays to the end.
#[test]
fn a_video_plays_on_whatever_the_graphics_card_does() {
    let plays_on = |flaw| {
        let audio = Rc::new(Audio::default());
        let player = Player::open_with(film("rotated.mp4"), audio, stand_in(flaw)).unwrap();
        player.set_muted(true);
        let frames = play(&player, |p| p.status().finished);
        assert!(
            (10..=31).contains(&frames.len()),
            "{flaw:?}: {}",
            frames.len()
        );
        for to in [1500, 200] {
            player.seek(Duration::from_millis(to));
            let frames = play(&player, |p| !p.status().loading);
            assert_eq!(frames.len(), 1, "{flaw:?}");
        }
        player.play();
        let frames = play(&player, |p| p.status().finished);
        assert!(frames.len() >= 8, "{flaw:?}: {}", frames.len());
        assert_eq!(player.status().error, None);
    };
    std::thread::scope(|scope| {
        for flaw in [Flaw::None, Flaw::Dies(20), Flaw::Fails(35), Flaw::Hangs(40)] {
            scope.spawn(move || plays_on(flaw));
        }
    });
}
