//! Plays the videos in `tests/videos`. What their pictures decode to was
//! written down by FFmpeg, in the `.crc` files (`-f framecrc`; for the
//! 10-bit ones from the upper 8 bits).

use std::collections::BTreeSet;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anemo_audio::Audio;
use anemo_audio::track::{Feed, Packet, Track};
use anemo_core::Arriving;
use anyhow::Result;

use crate::convert::Converter;
use crate::decode::{Chroma, Decoder, Picture};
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

/// `ANEMO_VIDEOS=directory cargo test -p anemo-video -- --ignored`
#[test]
#[ignore = "needs videos with .crc files in ANEMO_VIDEOS"]
fn other_videos_decode_as_in_ffmpeg() {
    let directory = std::env::var("ANEMO_VIDEOS").unwrap();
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
        use anemo_audio::Source as _;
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

/// A sender can put anything in a file, and a panic would end Anemo. More
/// rounds: `ANEMO_ROUNDS=1000 ANEMO_SEED=1 cargo test -p anemo-video damaged`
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
    let mut random = 0x2545_f491_4f6c_dd1d_u64.wrapping_add(number("ANEMO_SEED", 0) << 32);
    let mut next = |below: usize| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        (random % below.max(1) as u64) as usize
    };
    for name in VIDEOS {
        let whole = std::fs::read(video(name)).unwrap();
        for round in 0..number("ANEMO_ROUNDS", 20) {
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
                && let Ok(keep) = std::env::var("ANEMO_KEEP")
            {
                std::fs::copy(&path, format!("{keep}/{round}-{name}")).unwrap();
            }
        }
    }
    let panics = PANICS.lock().unwrap();
    assert!(panics.is_empty(), "{panics:#?}");
}
