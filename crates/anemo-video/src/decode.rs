//! Decodes the pictures of a video, one format or another, into YUV in the
//! order they are shown in.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use rust_h264::nal::{NalUnitType, parse_avcc, parse_avcc_config, parse_sps_info};
use rust_h264::threading::ThreadedDecoder;

use crate::media::{Color, Micros, VideoCodec};

/// Larger pictures than 8K are refused: they would take gigabytes.
const MOST_PIXELS: u64 = 8192 * 4352;
/// Pictures decoded at once, where there are as many cores.
const THREADS: usize = 8;
/// The most pictures an H.264 stream reorders, for one that does not say.
const DEEPEST_REORDER: usize = 16;
/// The most memory for the pictures of an AV1 stream.
const AV1_MEMORY: usize = 2 << 30;

/// A decoded picture: 8 bits a sample, however many the stream has.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub planes: [Vec<u8>; 3],
    pub strides: [usize; 3],
    pub chroma: Chroma,
}

/// How many pixels share a sample of color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chroma {
    /// Two by two.
    Quarter,
    /// Two side by side.
    Half,
    /// Each has its own.
    Full,
}

pub struct Decoder {
    kind: Kind,
    /// When the pictures being decoded are shown. They come out in that
    /// order.
    times: BinaryHeap<Reverse<Micros>>,
    /// A picture was damaged, so `times` may hold one that never comes out.
    damaged: bool,
    pub color: Color,
}

enum Kind {
    H264 {
        decoder: Box<ThreadedDecoder>,
        config: Vec<u8>,
        length_size: usize,
    },
    H265 {
        decoder: Box<rust_h265::Decoder>,
        length_size: u8,
    },
    Vp8(Box<vp8_decoder::Decoder>),
    Vp9(Box<rusty_vp9::Vp9Decoder>),
    Av1 {
        decoder: Box<av1oxide::Decoder>,
        /// The stream's header, for one that does not repeat it.
        header: Vec<u8>,
    },
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(THREADS))
}

impl Decoder {
    pub fn new(codec: &VideoCodec, mut color: Color) -> Result<Self> {
        let kind = match codec {
            VideoCodec::H264(config) => h264(config, &mut color)?,
            VideoCodec::H265(config) => h265(config)?,
            VideoCodec::Vp8 => {
                let mut decoder = vp8_decoder::Decoder::new();
                decoder.set_max_pixels(MOST_PIXELS);
                Kind::Vp8(Box::new(decoder))
            }
            VideoCodec::Vp9 => Kind::Vp9(Box::new(rusty_vp9::Vp9Decoder::new())),
            VideoCodec::Av1(config) => av1(config, &mut color)?,
        };
        Ok(Self {
            kind,
            times: BinaryHeap::new(),
            damaged: false,
            color,
        })
    }

    /// Decodes the encoded picture `data`, shown at `at`, and adds the
    /// pictures that are ready to `out`. After an error it can go on with
    /// the next one. `key` says decoding can start with this one.
    pub fn decode(
        &mut self,
        data: &[u8],
        at: Micros,
        key: bool,
        out: &mut Vec<(Micros, Picture)>,
    ) -> Result<()> {
        if key && self.damaged {
            // Nothing after this needs what came before.
            self.finish(out);
            self.times.clear();
            self.damaged = false;
        }
        let result = self.feed(data, at, out);
        self.damaged |= result.is_err();
        result
    }

    fn feed(&mut self, data: &[u8], at: Micros, out: &mut Vec<(Micros, Picture)>) -> Result<()> {
        match &mut self.kind {
            Kind::H264 {
                decoder,
                length_size,
                ..
            } => {
                self.times.push(Reverse(at));
                for nal in parse_avcc(data, *length_size) {
                    if nal.nal_unit_type == NalUnitType::Sps {
                        let sps = parse_sps_info(&nal)?;
                        ensure_size(sps.coded_width, sps.coded_height)?;
                    }
                    for frame in decoder.decode_nal(&nal)? {
                        push(&mut self.times, out, frame.try_into()?);
                    }
                }
            }
            Kind::H265 {
                decoder,
                length_size,
            } => {
                self.times.push(Reverse(at));
                for nal in rust_h265::parse_hvcc(data, *length_size) {
                    decoder.decode_nal(&nal)?;
                }
                while let Some(frame) = decoder.next_output() {
                    push(&mut self.times, out, frame.try_into()?);
                }
            }
            Kind::Vp8(decoder) => {
                if let Some(picture) = decoder.decode(data)? {
                    out.push((at, picture.into()));
                }
            }
            Kind::Vp9(decoder) => {
                if let Some((w, h)) = vp9_size(data) {
                    ensure_size(w, h)?;
                }
                decoder.push(data, Some(at)).map_err(vp9_error)?;
                loop {
                    match decoder.next_frame() {
                        Ok(frame) => out.push((at, frame.try_into()?)),
                        Err(rusty_vp9::Error::Again) => break,
                        Err(e) => return Err(vp9_error(e)),
                    }
                }
            }
            Kind::Av1 { decoder, .. } => {
                decoder.send_packet(&av1oxide::Packet::with_timestamp(data, at))?;
                av1_pictures(decoder, out)?;
            }
        }
        Ok(())
    }

    /// Adds the pictures still on their way, at the end of the stream or
    /// before a jump in it.
    pub fn finish(&mut self, out: &mut Vec<(Micros, Picture)>) {
        match &mut self.kind {
            Kind::H264 {
                decoder, config, ..
            } => {
                for frame in decoder.flush() {
                    if let Ok(picture) = frame.try_into() {
                        push(&mut self.times, out, picture);
                    }
                }
                // Flushed, it starts again.
                if let Ok(kind) = h264(config, &mut Color::default()) {
                    self.kind = kind;
                }
            }
            Kind::H265 { decoder, .. } => {
                while let Some(frame) = decoder.flush() {
                    if let Ok(picture) = frame.try_into() {
                        push(&mut self.times, out, picture);
                    }
                }
            }
            Kind::Vp8(_) | Kind::Vp9(_) => {}
            Kind::Av1 { decoder, header } => {
                decoder.flush();
                // A damaged one says so and is gone; the others still come.
                for _ in 0..=THREADS {
                    if av1_pictures(decoder, out).is_ok() {
                        break;
                    }
                }
                decoder.reset();
                let _ = decoder.send_packet(&av1oxide::Packet::new(header));
            }
        }
    }
}

fn push(
    times: &mut BinaryHeap<Reverse<Micros>>,
    out: &mut Vec<(Micros, Picture)>,
    picture: Picture,
) {
    // A sample holds one picture, so there is a time for each.
    if let Some(Reverse(at)) = times.pop() {
        out.push((at, picture));
    }
}

fn ensure_size(width: u32, height: u32) -> Result<()> {
    ensure!(
        u64::from(width) * u64::from(height) <= MOST_PIXELS,
        "pictures of {width} × {height} are too large"
    );
    Ok(())
}

fn h264(config: &[u8], color: &mut Color) -> Result<Kind> {
    let parsed = parse_avcc_config(config).map_err(|e| anyhow!("{e}"))?;
    let mut reorder = DEEPEST_REORDER;
    if let Some(sps) = parsed.sps_nals.first() {
        let sps = parse_sps_info(sps)?;
        ensure_size(sps.coded_width, sps.coded_height)?;
        if let Some(most) = sps.max_reorder_frames {
            reorder = (most as usize).clamp(1, DEEPEST_REORDER);
        }
        // 2 is "unspecified".
        color.matrix = color.matrix.or(Some(sps.matrix).filter(|&m| m != 2));
        color.full_range = color.full_range.or(Some(sps.full_range));
    }
    let mut decoder = ThreadedDecoder::with_max_depth(threads(), reorder);
    for nal in parsed.sps_nals.iter().chain(&parsed.pps_nals) {
        decoder.decode_nal(nal)?;
    }
    Ok(Kind::H264 {
        decoder: Box::new(decoder),
        length_size: parsed.length_size,
        config: config.to_vec(),
    })
}

/// From an `hvcC` box: after what the parameter sets say too, how long the
/// lengths in the samples are, then the parameter sets.
fn h265(config: &[u8]) -> Result<Kind> {
    const DAMAGED: &str = "the decoder's configuration is damaged";
    fn split<'a>(rest: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
        let (head, tail) = rest.split_at_checked(len).context(DAMAGED)?;
        *rest = tail;
        Ok(head)
    }
    let mut rest = config;
    let head = split(&mut rest, 23)?;
    let length_size = (head[21] & 3) + 1;
    let mut decoder = rust_h265::Decoder::with_limits(rust_h265::DecodeLimits {
        max_picture_pixels: MOST_PIXELS,
        ..Default::default()
    })
    .with_display_order()
    .with_threads(threads());
    for _ in 0..head[22] {
        let array = split(&mut rest, 3)?;
        for _ in 0..u16::from_be_bytes([array[1], array[2]]) {
            let len = split(&mut rest, 2)?;
            let nal = split(&mut rest, u16::from_be_bytes([len[0], len[1]]).into())?;
            if let Some(nal) = rust_h265::parse_nal(nal) {
                decoder.decode_nal(&nal)?;
            }
        }
    }
    Ok(Kind::H265 {
        decoder: Box::new(decoder),
        length_size,
    })
}

/// From an `av1C` box: four bytes of what the stream's header says too, and
/// mostly the header itself.
fn av1(config: &[u8], color: &mut Color) -> Result<Kind> {
    let mut decoder = av1oxide::Decoder::new(av1oxide::Config {
        n_threads: threads(),
        allocation_limit: Some(AV1_MEMORY),
        frame_size_limit: MOST_PIXELS,
        ..Default::default()
    })?;
    let header = config.get(4..).unwrap_or_default().to_vec();
    if let Err(e) = decoder.send_packet(&av1oxide::Packet::new(&header)) {
        // Then the one with the first picture has to do.
        log::debug!("video: {e}");
        decoder.reset();
    }
    if let Some(said) = decoder.sequence_header() {
        // 2 is "unspecified".
        color.matrix = color.matrix.or(Some(said.mtrx).filter(|&m| m != 2));
        color.full_range = color.full_range.or(Some(said.color_range == 1));
    }
    Ok(Kind::Av1 {
        decoder: Box::new(decoder),
        header,
    })
}

/// Adds the pictures that are ready.
fn av1_pictures(decoder: &mut av1oxide::Decoder, out: &mut Vec<(Micros, Picture)>) -> Result<()> {
    while let Some(frame) = decoder.receive_frame()? {
        let at = frame.metadata().timestamp;
        out.push((
            at.context("a picture without a time")?,
            (&frame).try_into()?,
        ));
    }
    Ok(())
}

fn vp9_error(e: rusty_vp9::Error) -> anyhow::Error {
    anyhow!("{e:?}")
}

/// The size in the header of a VP9 key picture (section 6.2 of its
/// specification), or `None` for another, which has the size of one before.
fn vp9_size(data: &[u8]) -> Option<(u32, u32)> {
    let mut at = 0;
    let mut bits = |count: u32| {
        let mut value = 0;
        for _ in 0..count {
            let byte = data.get(at / 8)?;
            value = value << 1 | u32::from(byte >> (7 - at % 8) & 1);
            at += 1;
        }
        Some(value)
    };
    if bits(2)? != 2 {
        return None;
    }
    let profile = bits(1)? | bits(1)? << 1;
    if profile == 3 {
        bits(1)?;
    }
    // An existing picture shown again, then a picture that is no key.
    if bits(1)? == 1 || bits(1)? == 1 {
        return None;
    }
    bits(2)?;
    if bits(24)? != 0x49_8342 {
        return None;
    }
    if profile >= 2 {
        bits(1)?;
    }
    if bits(3)? == 7 {
        // RGB.
        if profile & 1 == 1 {
            bits(1)?;
        }
    } else {
        bits(1)?;
        if profile & 1 == 1 {
            bits(3)?;
        }
    }
    Some((bits(16)? + 1, bits(16)? + 1))
}

/// Samples of `depth` bits as 8 bits.
fn narrow(samples: impl Iterator<Item = u16>, depth: u32) -> Vec<u8> {
    let shift = depth.saturating_sub(8);
    samples.map(|s| (s >> shift).min(255) as u8).collect()
}

fn little_endian(bytes: &[u8]) -> impl Iterator<Item = u16> {
    let (pairs, _) = bytes.as_chunks();
    pairs.iter().map(|&pair| u16::from_le_bytes(pair))
}

impl TryFrom<rust_h264::decoder::Frame> for Picture {
    type Error = anyhow::Error;

    fn try_from(frame: rust_h264::decoder::Frame) -> Result<Self> {
        use rust_h264::decoder::ChromaFormat;
        let half = frame.chroma_width() as usize;
        let depth = u32::from(frame.bit_depth);
        let mut planes = [frame.y, frame.u, frame.v];
        if depth > 8 {
            planes = planes.map(|plane| narrow(little_endian(&plane), depth));
        }
        Ok(Self {
            width: frame.width,
            height: frame.height,
            planes,
            strides: [frame.width as usize, half, half],
            chroma: match frame.chroma_format {
                ChromaFormat::Yuv420 => Chroma::Quarter,
                ChromaFormat::Yuv422 => Chroma::Half,
            },
        })
    }
}

impl TryFrom<rust_h265::Frame> for Picture {
    type Error = anyhow::Error;

    fn try_from(frame: rust_h265::Frame) -> Result<Self> {
        use rust_h265::PixelData;
        let (chroma, color_width) = match frame.chroma_format_idc {
            1 => (Chroma::Quarter, frame.width / 2),
            3 => (Chroma::Full, frame.width),
            other => bail!("unknown chroma format {other}"),
        };
        let depth = u32::from(frame.bit_depth);
        let planes = [frame.y, frame.u, frame.v].map(|plane| match plane {
            PixelData::U8(plane) => plane,
            PixelData::U16(plane) => narrow(plane.into_iter(), depth),
        });
        let color_width = color_width as usize;
        Ok(Self {
            width: frame.width,
            height: frame.height,
            planes,
            strides: [frame.width as usize, color_width, color_width],
            chroma,
        })
    }
}

impl From<vp8_decoder::Picture<'_>> for Picture {
    fn from(picture: vp8_decoder::Picture<'_>) -> Self {
        Self {
            width: picture.width,
            height: picture.height,
            planes: [picture.y, picture.u, picture.v].map(<[u8]>::to_vec),
            strides: [picture.y_stride, picture.uv_stride, picture.uv_stride],
            chroma: Chroma::Quarter,
        }
    }
}

impl TryFrom<rusty_vp9::DecodedFrame> for Picture {
    type Error = anyhow::Error;

    fn try_from(frame: rusty_vp9::DecodedFrame) -> Result<Self> {
        let chroma = match (frame.subsampling_x, frame.subsampling_y) {
            (1, 1) => Chroma::Quarter,
            (1, 0) => Chroma::Half,
            (0, 0) => Chroma::Full,
            _ => bail!("unknown chroma format"),
        };
        let mut strides: [usize; 3] = frame.strides.try_into().ok().context("no picture")?;
        let mut planes: [Vec<u8>; 3] = frame.planes.try_into().ok().context("no picture")?;
        if frame.bit_depth > 8 {
            planes = planes.map(|plane| narrow(little_endian(&plane), frame.bit_depth));
            strides = strides.map(|stride| stride / 2);
        }
        Ok(Self {
            width: frame.width,
            height: frame.height,
            planes,
            strides,
            chroma,
        })
    }
}

impl TryFrom<&av1oxide::Frame> for Picture {
    type Error = anyhow::Error;

    fn try_from(frame: &av1oxide::Frame) -> Result<Self> {
        use av1oxide::ChromaFormat;
        let (width, height) = (frame.width(), frame.height());
        let depth = frame.bit_depth().bits();
        let mut planes = [const { Vec::new() }; 3];
        let mut strides = [0; 3];
        for (i, plane) in frame.planes().iter().take(3).enumerate() {
            (planes[i], strides[i]) = if depth > 8 {
                let samples = narrow(little_endian(plane.data()), depth);
                (samples, plane.stride() / 2)
            } else {
                (plane.data().to_vec(), plane.stride())
            };
        }
        let chroma = match frame.chroma_format() {
            ChromaFormat::C420 => Chroma::Quarter,
            ChromaFormat::C422 => Chroma::Half,
            ChromaFormat::C444 => Chroma::Full,
            ChromaFormat::Monochrome => {
                let (w, h) = (width.div_ceil(2), height.div_ceil(2));
                for i in 1..3 {
                    (planes[i], strides[i]) = (vec![128; w * h], w);
                }
                Chroma::Quarter
            }
        };
        Ok(Self {
            width: u32::try_from(width)?,
            height: u32::try_from(height)?,
            planes,
            strides,
            chroma,
        })
    }
}
