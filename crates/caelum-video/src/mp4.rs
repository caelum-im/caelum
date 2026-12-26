// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Reads MP4 and QuickTime files, fragmented ones included: where each
//! picture of the video track lies, and the sound track.
//!
//! The files come from other people, and a panic ends the app, so every
//! read is checked, and tables that say more than the file holds are
//! refused.

use std::io::{Read, Seek, SeekFrom};

use anyhow::{Context as _, Result, bail, ensure};
use caelum_audio::track::Codec as AudioCodec;

use crate::media::{Color, Media, Micros, Piece, Rotation, Sample, Sound, VideoCodec};

/// The index of a file, its `moov` box, is no larger than this.
const LARGEST_INDEX: u64 = 128 * 1024 * 1024;
/// More pictures or pieces of sound than this are refused: half a day at
/// 60 a second.
const MOST_SAMPLES: usize = 3_000_000;

/// Reads big-endian numbers off the front of a box, or `None` past its end.
#[derive(Clone, Copy)]
struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(head)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn u8(&mut self) -> Option<u8> {
        self.array::<1>().map(|[b]| b)
    }

    fn u16(&mut self) -> Option<u16> {
        self.array().map(u16::from_be_bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_be_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.array().map(u64::from_be_bytes)
    }

    /// A number that is 64 bits wide from version 1 of a box on.
    fn wide(&mut self, version: u8) -> Option<u64> {
        if version == 0 {
            self.u32().map(u64::from)
        } else {
            self.u64()
        }
    }

    /// The version and flags that full boxes start with.
    fn version(&mut self) -> Option<(u8, u32)> {
        let word = self.u32()?;
        Some(((word >> 24) as u8, word & 0xff_ffff))
    }
}

/// The boxes in `data`, by type, up to the first damaged one.
fn boxes(data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut rest = Cursor(data);
    std::iter::from_fn(move || {
        let start = rest.0;
        let size = rest.u32()?;
        let kind = rest.array()?;
        let (header, size) = match size {
            0 => (8, start.len()),
            1 => (16, usize::try_from(rest.u64()?).ok()?),
            size => (8, size as usize),
        };
        let body = start.get(header..size)?;
        rest = Cursor(&start[size..]);
        Some((kind, body))
    })
}

fn find<'a>(data: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    path.iter().try_fold(data, |data, kind| {
        boxes(data).find(|(k, _)| k == *kind).map(|(_, body)| body)
    })
}

/// A track's index entry for one picture or piece of sound, in its own
/// time units.
#[derive(Clone, Copy)]
struct Entry {
    offset: u64,
    size: u32,
    decoded: i64,
    shown: i64,
    lasts: u32,
    key: bool,
}

struct Track<'a> {
    id: u32,
    video: bool,
    timescale: u32,
    rotation: Rotation,
    /// What comes before the track starts, in microseconds.
    delay: Micros,
    /// Where in its own time the track starts.
    start: i64,
    /// How long it plays, in microseconds, where its edit list says.
    lasts: Option<Micros>,
    description: &'a [u8],
    entries: Vec<Entry>,
}

pub fn read(input: &mut (impl Read + Seek)) -> Result<Media> {
    let len = input.seek(SeekFrom::End(0))?;
    let mut moov = None;
    let mut fragments = Vec::new();
    let mut index = 0;
    let mut at = 0;
    while let Some((kind, body, end)) = top_level(input, at, len)? {
        if matches!(&kind, b"moov" | b"moof") {
            index += end - body;
            ensure!(index <= LARGEST_INDEX, "the index is too large");
            input.seek(SeekFrom::Start(body))?;
            let mut data = vec![0; usize::try_from(end - body)?];
            input.read_exact(&mut data)?;
            if &kind == b"moov" {
                let fragmented = find(&data, &[b"mvex"]).is_some();
                moov.get_or_insert(data);
                if !fragmented {
                    // The rest is no index, and may still be on its way.
                    break;
                }
            } else {
                fragments.push((at, data));
            }
        }
        at = end;
    }
    let moov = moov.context("the file has no index")?;
    let mut mvhd = Cursor(find(&moov, &[b"mvhd"]).context("the file has no header")?);
    let movie_scale = mvhd
        .version()
        .and_then(|(version, _)| {
            mvhd.wide(version)?;
            mvhd.wide(version)?;
            mvhd.u32()
        })
        .filter(|&scale| scale > 0)
        .context("the file's header is damaged")?;

    let mut tracks: Vec<Track> = boxes(&moov)
        .filter(|(kind, _)| kind == b"trak")
        .filter_map(|(_, body)| track(body, movie_scale, len))
        .collect();
    let defaults: Vec<Defaults> = find(&moov, &[b"mvex"])
        .into_iter()
        .flat_map(boxes)
        .filter(|(kind, _)| kind == b"trex")
        .filter_map(|(_, body)| Defaults::read(body))
        .collect();
    for (start, data) in &fragments {
        for (_, traf) in boxes(data).filter(|(kind, _)| kind == b"traf") {
            fragment(traf, *start, &defaults, &mut tracks);
        }
    }

    let picked = tracks
        .iter()
        .filter(|t| t.video && !t.entries.is_empty())
        .find_map(|t| Some((t, video_format(t.description)?)));
    let Some((track, format)) = picked else {
        ensure!(
            !tracks.iter().any(|t| t.video),
            "its pictures are in a format this app does not play"
        );
        bail!("the file has no video");
    };
    let mut end = 0;
    let samples = track
        .entries
        .iter()
        .filter(|e| e.offset.saturating_add(e.size.into()) <= len)
        .map(|e| {
            let at = track.time(e.shown);
            end = end.max(track.time(e.shown.saturating_add(e.lasts.into())));
            Sample {
                at,
                offset: e.offset,
                size: e.size,
                key: e.key,
            }
        })
        .collect();
    if let Some(lasts) = track.lasts {
        end = end.min(track.delay.saturating_add(lasts));
    }
    let mut media = Media {
        codec: format.codec,
        size: format.size,
        rotation: track.rotation,
        color: format.color,
        samples,
        sound: None,
        duration: end,
    };
    let sound = tracks
        .iter()
        .filter(|t| !t.video && !t.entries.is_empty())
        .find_map(|t| Some((t, sound_format(t.description)?)));
    if let Some((track, codec)) = sound {
        let mut pieces = Vec::with_capacity(track.entries.len());
        let mut total = 0;
        for e in &track.entries {
            total += u64::from(e.size);
            if e.offset.saturating_add(e.size.into()) > len || total > len {
                break;
            }
            pieces.push(Piece {
                at: track.time(e.shown),
                offset: e.offset,
                size: e.size,
            });
            media.duration = media
                .duration
                .max(track.time(e.shown.saturating_add(e.lasts.into())));
        }
        media.sound = Some(Sound { codec, pieces });
    }
    Ok(media)
}

/// The type, start and end of what the box at `at` holds, or `None` at the
/// end of the file or where it was cut off.
fn top_level(
    input: &mut (impl Read + Seek),
    at: u64,
    len: u64,
) -> Result<Option<([u8; 4], u64, u64)>> {
    if at + 8 > len {
        return Ok(None);
    }
    input.seek(SeekFrom::Start(at))?;
    let mut head = [0; 16];
    let have = (len - at).min(16) as usize;
    input.read_exact(&mut head[..have])?;
    let mut cursor = Cursor(&head[..have]);
    let (Some(size), Some(kind)) = (cursor.u32(), cursor.array()) else {
        return Ok(None);
    };
    let (header, size) = match size {
        0 => (8, len - at),
        1 => match cursor.u64() {
            Some(size) => (16, size),
            None => return Ok(None),
        },
        size => (8, u64::from(size)),
    };
    let end = at.checked_add(size).filter(|&end| end <= len);
    Ok(end
        .filter(|_| size >= header)
        .map(|end| (kind, at + header, end)))
}

impl Track<'_> {
    /// A time of the track's own, in microseconds of the film.
    fn time(&self, time: i64) -> Micros {
        micros(time.saturating_sub(self.start), self.timescale).saturating_add(self.delay)
    }
}

fn micros(time: i64, timescale: u32) -> Micros {
    let time = i128::from(time) * 1_000_000 / i128::from(timescale.max(1));
    time.clamp(-i128::from(i64::MAX / 4), i128::from(i64::MAX / 4)) as Micros
}

fn track(data: &[u8], movie_scale: u32, len: u64) -> Option<Track<'_>> {
    let mut tkhd = Cursor(find(data, &[b"tkhd"])?);
    let (version, _) = tkhd.version()?;
    tkhd.wide(version)?;
    tkhd.wide(version)?;
    let id = tkhd.u32()?;
    tkhd.u32()?;
    tkhd.wide(version)?;
    // Reserved, layer, group, volume, reserved.
    tkhd.take(16)?;
    let mut matrix = [0i32; 5];
    for value in &mut matrix {
        *value = tkhd.u32()? as i32;
    }
    let mdia = find(data, &[b"mdia"])?;
    let mut hdlr = Cursor(find(mdia, &[b"hdlr"])?);
    hdlr.take(8)?;
    let video = match &hdlr.array::<4>()? {
        b"vide" => true,
        b"soun" => false,
        _ => return None,
    };
    let mut mdhd = Cursor(find(mdia, &[b"mdhd"])?);
    let (version, _) = mdhd.version()?;
    mdhd.wide(version)?;
    mdhd.wide(version)?;
    let timescale = mdhd.u32().filter(|&scale| scale > 0)?;
    let stbl = find(mdia, &[b"minf", b"stbl"])?;
    let mut stsd = Cursor(find(stbl, &[b"stsd"])?);
    stsd.take(8)?;
    let mut track = Track {
        id,
        video,
        timescale,
        rotation: Rotation::from_matrix(matrix[0], matrix[1], matrix[3], matrix[4]),
        delay: 0,
        start: 0,
        lasts: None,
        description: stsd.0,
        entries: entries(stbl, len).unwrap_or_default(),
    };
    if let Some(list) = find(data, &[b"edts", b"elst"]) {
        edits(list, movie_scale, &mut track);
    }
    Some(track)
}

/// When the track starts, from its edit list: empty edits delay it, and
/// the first other one says where in it to start. Later ones, which only
/// editing programs write, are passed over.
fn edits(list: &[u8], movie_scale: u32, track: &mut Track) -> Option<()> {
    let mut list = Cursor(list);
    let (version, _) = list.version()?;
    for _ in 0..list.u32()? {
        let lasts = i64::try_from(list.wide(version)?).ok()?;
        let start = if version == 0 {
            i64::from(list.u32()? as i32)
        } else {
            list.u64()? as i64
        };
        list.u32()?;
        let lasts = micros(lasts, movie_scale);
        if start >= 0 {
            track.start = start;
            track.lasts = Some(lasts).filter(|&l| l > 0);
            break;
        }
        track.delay = track.delay.saturating_add(lasts);
    }
    Some(())
}

/// A table of runs, each a count and a value, that answers for one entry
/// after the other.
struct Runs<'a> {
    table: Cursor<'a>,
    left: u32,
    value: u32,
}

impl<'a> Runs<'a> {
    fn new(table: &'a [u8]) -> Option<Self> {
        let mut table = Cursor(table);
        table.take(8)?;
        Some(Self {
            table,
            left: 0,
            value: 0,
        })
    }

    /// The value of the next entry; the last one again past the end.
    fn next(&mut self) -> u32 {
        while self.left == 0 {
            let (Some(count), Some(value)) = (self.table.u32(), self.table.u32()) else {
                return self.value;
            };
            (self.left, self.value) = (count, value);
        }
        self.left -= 1;
        self.value
    }
}

/// Every sample of a track that is not in fragments, from the tables of
/// its `stbl` box.
fn entries(stbl: &[u8], len: u64) -> Option<Vec<Entry>> {
    let mut sizes = Cursor(find(stbl, &[b"stsz"])?);
    sizes.version()?;
    let each = sizes.u32()?;
    let count = sizes.u32()? as usize;
    // What the file cannot hold is not there.
    let held = if each == 0 {
        sizes.0.len() / 4
    } else {
        usize::try_from(len / u64::from(each)).unwrap_or(usize::MAX)
    };
    let count = count.min(held);
    if count > MOST_SAMPLES {
        return None;
    }
    let (chunks, wide) = match find(stbl, &[b"stco"]) {
        Some(table) => (table, false),
        None => (find(stbl, &[b"co64"])?, true),
    };
    let mut chunks = Cursor(chunks);
    chunks.take(8)?;
    // The first chunk of each run of chunks, and how many samples each
    // chunk of it holds.
    let mut runs = Cursor(find(stbl, &[b"stsc"])?);
    runs.take(8)?;
    let run = |runs: &mut Cursor| {
        let run = (runs.u32()?, runs.u32()?);
        runs.u32()?;
        Some(run)
    };
    let mut in_chunk = run(&mut runs)?.1;
    let mut following = run(&mut runs);
    let mut lasts = Runs::new(find(stbl, &[b"stts"])?)?;
    let mut shifts = find(stbl, &[b"ctts"]).and_then(Runs::new);
    let mut keys = find(stbl, &[b"stss"]).map(|table| {
        let mut table = Cursor(table);
        table.take(8);
        table
    });
    let mut next_key = keys.as_mut().and_then(Cursor::u32);

    let mut entries = Vec::with_capacity(count);
    let mut decoded = 0i64;
    let mut chunk = 0u32;
    while entries.len() < count {
        let offset = if wide {
            chunks.u64()
        } else {
            chunks.u32().map(u64::from)
        };
        let Some(mut offset) = offset else { break };
        chunk += 1;
        while let Some((first, holds)) = following.filter(|&(first, _)| first <= chunk) {
            debug_assert!(first <= chunk);
            in_chunk = holds;
            following = run(&mut runs);
        }
        for _ in 0..in_chunk {
            if entries.len() == count {
                break;
            }
            let size = if each == 0 { sizes.u32()? } else { each };
            let lasts = lasts.next();
            // Version 0 of the box says the shifts are positive, but
            // QuickTime writes negative ones there too.
            let shift = shifts.as_mut().map_or(0, |s| s.next() as i32);
            let number = entries.len() as u32 + 1;
            let key = match &mut keys {
                None => true,
                Some(table) => {
                    while next_key.is_some_and(|key| key < number) {
                        next_key = table.u32();
                    }
                    next_key == Some(number)
                }
            };
            entries.push(Entry {
                offset,
                size,
                decoded,
                shown: decoded.saturating_add(shift.into()),
                lasts,
                key,
            });
            offset = offset.saturating_add(size.into());
            decoded = decoded.saturating_add(lasts.into());
        }
    }
    Some(entries)
}

/// What a fragment leaves out about its samples.
#[derive(Clone, Copy, Default)]
struct Defaults {
    track: u32,
    lasts: u32,
    size: u32,
    flags: u32,
}

impl Defaults {
    fn read(body: &[u8]) -> Option<Self> {
        let mut body = Cursor(body);
        body.version()?;
        let track = body.u32()?;
        body.u32()?;
        Some(Self {
            track,
            lasts: body.u32()?,
            size: body.u32()?,
            flags: body.u32()?,
        })
    }
}

/// Adds the samples of one track's part of a fragment that starts at
/// `start` in the file.
fn fragment(traf: &[u8], start: u64, defaults: &[Defaults], tracks: &mut [Track]) -> Option<()> {
    let mut tfhd = Cursor(find(traf, &[b"tfhd"])?);
    let (_, flags) = tfhd.version()?;
    let id = tfhd.u32()?;
    let track = tracks.iter_mut().find(|t| t.id == id)?;
    let mut default = defaults
        .iter()
        .find(|d| d.track == id)
        .copied()
        .unwrap_or_default();
    let base = if flags & 0x1 != 0 { tfhd.u64()? } else { start };
    if flags & 0x2 != 0 {
        tfhd.u32()?;
    }
    if flags & 0x8 != 0 {
        default.lasts = tfhd.u32()?;
    }
    if flags & 0x10 != 0 {
        default.size = tfhd.u32()?;
    }
    if flags & 0x20 != 0 {
        default.flags = tfhd.u32()?;
    }
    let mut decoded = match find(traf, &[b"tfdt"]) {
        Some(body) => {
            let mut body = Cursor(body);
            let (version, _) = body.version()?;
            i64::try_from(body.wide(version)?).ok()?
        }
        None => track
            .entries
            .last()
            .map_or(0, |e| e.decoded.saturating_add(e.lasts.into())),
    };
    let mut offset = base;
    for (_, trun) in boxes(traf).filter(|(kind, _)| kind == b"trun") {
        let mut trun = Cursor(trun);
        let (_, flags) = trun.version()?;
        let count = trun.u32()?;
        if flags & 0x1 != 0 {
            offset = base.checked_add_signed(i64::from(trun.u32()? as i32))?;
        }
        let first = if flags & 0x4 != 0 {
            Some(trun.u32()?)
        } else {
            None
        };
        // Without a word of its own for each, nothing bounds the count.
        let described = flags & 0xf00 != 0;
        if !described && count > 1 && default.size == 0 {
            return None;
        }
        for i in 0..count {
            if track.entries.len() >= MOST_SAMPLES {
                return None;
            }
            let mut or = |bit, default| {
                if flags & bit != 0 {
                    trun.u32()
                } else {
                    Some(default)
                }
            };
            let lasts = or(0x100, default.lasts)?;
            let size = or(0x200, default.size)?;
            let its = or(0x400, first.filter(|_| i == 0).unwrap_or(default.flags))?;
            let shift = or(0x800, 0)? as i32;
            track.entries.push(Entry {
                offset,
                size,
                decoded,
                shown: decoded.saturating_add(shift.into()),
                lasts,
                // Marked as no key picture, or as depending on others.
                key: its & 0x1_0000 == 0 && its >> 24 & 3 != 1,
            });
            offset = offset.checked_add(size.into())?;
            decoded = decoded.saturating_add(lasts.into());
        }
    }
    Some(())
}

struct Format {
    codec: VideoCodec,
    size: (u32, u32),
    color: Color,
}

/// How the pictures of a track are encoded, if Caelum knows how to decode
/// them.
fn video_format(description: &[u8]) -> Option<Format> {
    let (kind, entry) = boxes(description).next()?;
    let mut head = Cursor(entry);
    head.take(24)?;
    let size = (head.u16()?.into(), head.u16()?.into());
    head.take(50)?;
    let inside = head.0;
    let codec = match &kind {
        b"avc1" | b"avc3" => VideoCodec::H264(find(inside, &[b"avcC"])?.to_vec()),
        // Dolby Vision that plays as plain HEVC too says so with `hvcC`.
        b"hvc1" | b"hev1" | b"dvh1" | b"dvhe" => {
            VideoCodec::H265(find(inside, &[b"hvcC"])?.to_vec())
        }
        b"vp08" => VideoCodec::Vp8,
        b"vp09" => VideoCodec::Vp9,
        b"av01" => VideoCodec::Av1(find(inside, &[b"av1C"]).map_or_else(Vec::new, <[u8]>::to_vec)),
        _ => return None,
    };
    let mut color = Color::default();
    if let Some(colr) = find(inside, &[b"colr"]) {
        let mut colr = Cursor(colr);
        let kind = colr.array::<4>();
        if matches!(kind.as_ref(), Some(b"nclx" | b"nclc")) && colr.take(4).is_some() {
            color.matrix = colr.u16().and_then(|m| u8::try_from(m).ok());
            if kind.as_ref() == Some(b"nclx") {
                color.full_range = colr.u8().map(|b| b & 0x80 != 0);
            }
        }
    }
    Some(Format { codec, size, color })
}

/// How the sound of a track is encoded, if Caelum knows how to decode it.
fn sound_format(description: &[u8]) -> Option<AudioCodec> {
    let (kind, entry) = boxes(description).next()?;
    let mut head = Cursor(entry);
    head.take(8)?;
    let version = head.u16()?;
    head.take(18)?;
    // QuickTime's longer descriptions.
    match version {
        1 => head.take(16)?,
        2 => head.take(36)?,
        _ => &[],
    };
    match &kind {
        b"mp4a" => {
            let esds = find(head.0, &[b"esds"]).or_else(|| find(head.0, &[b"wave", b"esds"]))?;
            elementary(esds)
        }
        b"Opus" => Some(AudioCodec::Opus),
        b".mp3" => Some(AudioCodec::Mp3),
        _ => None,
    }
}

/// The codec an `esds` box describes, through its nested descriptors.
fn elementary(esds: &[u8]) -> Option<AudioCodec> {
    /// The tag of a descriptor and what it holds.
    fn descriptor<'a>(data: &mut Cursor<'a>) -> Option<(u8, Cursor<'a>)> {
        let tag = data.u8()?;
        let mut len = 0;
        for _ in 0..4 {
            let byte = data.u8()?;
            len = len << 7 | usize::from(byte & 0x7f);
            if byte & 0x80 == 0 {
                break;
            }
        }
        let len = len.min(data.0.len());
        Some((tag, Cursor(data.take(len)?)))
    }
    let mut data = Cursor(esds);
    data.version()?;
    let (3, mut stream) = descriptor(&mut data)? else {
        return None;
    };
    stream.u16()?;
    let flags = stream.u8()?;
    if flags & 0x80 != 0 {
        stream.u16()?;
    }
    if flags & 0x40 != 0 {
        let len = stream.u8()?;
        stream.take(len.into())?;
    }
    if flags & 0x20 != 0 {
        stream.u16()?;
    }
    let (4, mut config) = descriptor(&mut stream)? else {
        return None;
    };
    let kind = config.u8()?;
    config.take(12)?;
    match kind {
        0x40 | 0x66..=0x68 => {
            let (5, specific) = descriptor(&mut config)? else {
                return None;
            };
            Some(AudioCodec::Aac(specific.0.to_vec()))
        }
        0x69 | 0x6b => Some(AudioCodec::Mp3),
        _ => None,
    }
}
