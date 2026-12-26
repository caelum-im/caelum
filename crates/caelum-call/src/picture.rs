// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The pictures of a call: the camera's and the screen's go out as VP8, as
//! large and as many as the network and the processor allow, and those that
//! arrive are decoded to show.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, ensure};
use vp8_encoder::{Encoder, EncoderConfig};
use yuv::{
    BufferStoreMut, YuvConversionMode, YuvPlanarImage, YuvPlanarImageMut, YuvRange,
    YuvStandardMatrix,
};

use crate::peer::Turned;
use crate::{Layer, Picture, View};

/// The most pictures a second, of the camera and of the screen, where
/// reading matters more than smooth movement.
const RATE: u32 = 30;
const SCREEN_RATE: u32 = 15;
/// The bitrates at which pictures get larger, and how many pixels they have
/// then.
const SIZES: [(u64, u32); 4] = [
    (0, 320 * 180),
    (250_000, 480 * 270),
    (500_000, 640 * 360),
    (1_100_000, 1280 * 720),
];
/// The same where they go out in several sizes at once: how many pixels the
/// largest has then, with one for each [`Layer`].
const LAYERED_SIZES: [(u64, u32); 3] = [
    (0, 320 * 180),
    (350_000, 640 * 360),
    (1_100_000, 1280 * 720),
];
/// The same for a screen, on which text is to stay readable.
const SCREEN_SIZES: [(u64, u32); 3] = [
    (0, 960 * 540),
    (300_000, 1280 * 720),
    (700_000, 1920 * 1080),
];
/// More than this makes a call look no better.
pub const MOST_BITRATE: u64 = 2_500_000;
/// Encoding may take this much of the time between two pictures.
const BUSY: f64 = 0.7;
/// Larger ones than 4K do not come from a call.
const MOST_PIXELS: u64 = 4096 * 2304;
/// Pictures waiting to be decoded. More means that this device is too slow,
/// and they are left out up to the next that stands alone.
const MOST_WAITING: u64 = 12;
/// How often to ask for a picture that stands alone.
const ASK_AGAIN: Duration = Duration::from_millis(700);
/// How wide the user's own picture is shown at most.
const OWN_WIDTH: u32 = 480;
/// A camera that sends nothing for this long is broken.
const NO_PICTURES: Duration = Duration::from_secs(10);
/// A screen on which nothing moves is sent again as often as this, sharper
/// each time, for as many times; then only to say that it is still there.
const STILL: Duration = Duration::from_millis(400);
const STILL_TIMES: u32 = 6;
const STILL_THERE: Duration = Duration::from_secs(1);

fn bit(layer: Layer) -> u8 {
    1 << layer as u8
}

/// A picture as VP8 takes it: brightness, then the two colors at half the
/// size, without padding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct I420 {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// The size of a color plane's side.
fn half(side: u32) -> usize {
    side.div_ceil(2) as usize
}

impl I420 {
    pub fn length(width: u32, height: u32) -> usize {
        width as usize * height as usize + 2 * half(width) * half(height)
    }

    /// From lines of blue, green, red and alpha without padding.
    pub fn from_bgra(width: u32, height: u32, bgra: &[u8]) -> Result<Self> {
        let whole = bgra.len() == width as usize * height as usize * 4;
        ensure!(whole, "a picture of another size than it says");
        Self::from_pixels(width, height, width * 4, bgra, yuv::bgra_to_yuv420)
    }

    /// From lines of red, green, blue and alpha, each `stride` bytes after
    /// the one before.
    pub fn from_rgba(width: u32, height: u32, stride: u32, rgba: &[u8]) -> Result<Self> {
        Self::from_pixels(width, height, stride, rgba, yuv::rgba_to_yuv420)
    }

    fn from_pixels(
        width: u32,
        height: u32,
        stride: u32,
        pixels: &[u8],
        convert: impl FnOnce(
            &mut YuvPlanarImageMut<'_, u8>,
            &[u8],
            u32,
            YuvRange,
            YuvStandardMatrix,
            YuvConversionMode,
        ) -> Result<(), yuv::YuvError>,
    ) -> Result<Self> {
        // The last line may end with its last pixel.
        let row = width as usize * 4;
        let needed = (height as usize).saturating_sub(1) * stride as usize + row;
        ensure!(
            width > 0 && height > 0 && stride as usize >= row && pixels.len() >= needed,
            "a picture of another size than it says"
        );
        let mut padded;
        let full = stride as usize * height as usize;
        let pixels = match pixels.get(..full) {
            Some(pixels) => pixels,
            None => {
                padded = pixels.to_vec();
                padded.resize(full, 0);
                &padded[..]
            }
        };
        let mut data = vec![0; Self::length(width, height)];
        let (y, colors) = data.split_at_mut(width as usize * height as usize);
        let (u, v) = colors.split_at_mut(half(width) * half(height));
        let mut image = YuvPlanarImageMut {
            y_plane: BufferStoreMut::Borrowed(y),
            y_stride: width,
            u_plane: BufferStoreMut::Borrowed(u),
            u_stride: half(width) as u32,
            v_plane: BufferStoreMut::Borrowed(v),
            v_stride: half(width) as u32,
            width,
            height,
        };
        convert(
            &mut image,
            pixels,
            stride,
            YuvRange::Limited,
            YuvStandardMatrix::Bt601,
            YuvConversionMode::Balanced,
        )
        .context("cannot convert the picture")?;
        Ok(Self {
            width,
            height,
            data,
        })
    }

    fn view(&self) -> Option<vp8_encoder::Picture<'_>> {
        vp8_encoder::Picture::from_i420(&self.data, self.width, self.height)
    }

    /// As large as fits `pixels`, with even sides.
    fn shrink(self, pixels: u32) -> Self {
        let have = f64::from(self.width) * f64::from(self.height);
        let by = (f64::from(pixels) / have).sqrt().min(1.);
        let side = |side: u32| ((f64::from(side) * by / 2.).round() as u32 * 2).max(16);
        let (width, height) = (side(self.width), side(self.height));
        if (width, height) == (self.width, self.height) {
            return self;
        }
        let Some(view) = self.view() else {
            return self;
        };
        let mut data = Vec::new();
        vp8_encoder::scale_i420(&view, width, height, &mut data);
        Self {
            width,
            height,
            data,
        }
    }

    /// Upright, where the camera was turned.
    pub fn upright(self, turned: Turned) -> Self {
        if turned == Turned::Upright {
            return self;
        }
        let (w, h) = (self.width, self.height);
        let sideways = turned != Turned::Half;
        let (width, height) = if sideways { (h, w) } else { (w, h) };
        let mut data = Vec::with_capacity(self.data.len());
        let mut start = 0;
        for (w, h) in [
            (w as usize, h as usize),
            (half(w), half(h)),
            (half(w), half(h)),
        ] {
            let plane = &self.data[start..start + w * h];
            start += w * h;
            match turned {
                Turned::Upright => {}
                Turned::Quarter => {
                    for x in 0..w {
                        data.extend((0..h).rev().map(|y| plane[y * w + x]));
                    }
                }
                Turned::Half => data.extend(plane.iter().rev()),
                Turned::ThreeQuarters => {
                    for x in (0..w).rev() {
                        data.extend((0..h).map(|y| plane[y * w + x]));
                    }
                }
            }
        }
        Self {
            width,
            height,
            data,
        }
    }

    pub fn to_picture(&self) -> Result<Picture> {
        let luma = self.width as usize * self.height as usize;
        let color = half(self.width) * half(self.height);
        ensure!(
            luma > 0 && self.data.len() >= luma + 2 * color,
            "a picture smaller than it says"
        );
        let image = YuvPlanarImage {
            y_plane: &self.data[..luma],
            y_stride: self.width,
            u_plane: &self.data[luma..luma + color],
            u_stride: half(self.width) as u32,
            v_plane: &self.data[luma + color..],
            v_stride: half(self.width) as u32,
            width: self.width,
            height: self.height,
        };
        let mut bgra = vec![0; luma * 4];
        yuv::yuv420_to_bgra(
            &image,
            &mut bgra,
            self.width * 4,
            YuvRange::Limited,
            YuvStandardMatrix::Bt601,
        )?;
        Ok(Picture {
            width: self.width,
            height: self.height,
            bgra,
        })
    }
}

/// A camera that is on, or a screen that is shared, until this is dropped.
pub trait Camera {
    /// The next picture, upright, or `None` if there is none within `wait`.
    /// The error is for the user.
    fn next(&mut self, wait: Duration) -> Result<Option<I420>, String>;

    /// Whether a camera looks at the user, who then sees themselves as in a
    /// mirror. Not asked of a screen.
    fn looks_at_user(&self) -> bool {
        true
    }

    /// Whether the user put an end to it outside of Caelum, as systems let
    /// them with a shared screen.
    fn is_over(&self) -> bool {
        false
    }

    /// Hands over what the computer plays from now on, besides the call
    /// itself. Says whether it can. Not asked of a camera.
    fn listen(&mut self, _: Listen) -> bool {
        false
    }
}

/// Takes sound that is to go out with a screen: mono, with
/// [`crate::sound::RATE`] samples a second. Called on any thread, and not to
/// wait.
pub type Listen = Arc<dyn Fn(&[f32]) + Send + Sync>;

/// Turns a camera on, on the thread that then uses it. The error is for the
/// user.
pub type OpenCamera = Arc<dyn Fn() -> Result<Box<dyn Camera>, String> + Send + Sync>;

/// Lets the user choose a screen or a window to share, on the thread that
/// then uses it. None if they chose nothing. Its pictures come as it
/// changes. The error is for the user.
pub type OpenScreen = Arc<dyn Fn() -> Result<Option<Box<dyn Camera>>, String> + Send + Sync>;

/// What a film shows, and how it goes out.
#[derive(Clone)]
pub enum Subject {
    Camera(OpenCamera),
    /// The same in all of [`Layer`] at once, as far as they get through.
    LayeredCamera(OpenCamera),
    /// With what the computer plays, where it can be had.
    Screen(OpenScreen, Listen),
}

impl Subject {
    fn is_screen(&self) -> bool {
        matches!(self, Self::Screen(..))
    }

    fn is_layered(&self) -> bool {
        matches!(self, Self::LayeredCamera(_))
    }

    fn open(&self) -> Result<Option<Box<dyn Camera>>, String> {
        match self {
            Self::Camera(open) | Self::LayeredCamera(open) => open().map(Some),
            Self::Screen(open, _) => open(),
        }
    }

    fn rate(&self) -> u32 {
        match self {
            Self::Screen(..) => SCREEN_RATE,
            _ => RATE,
        }
    }

    fn sizes(&self) -> &'static [(u64, u32)] {
        match self {
            Self::Camera(_) => &SIZES,
            Self::LayeredCamera(_) => &LAYERED_SIZES,
            Self::Screen(..) => &SCREEN_SIZES,
        }
    }
}

/// An encoded picture to send, at its time in 90000ths of a second.
pub struct Encoded {
    pub time: u64,
    /// Which of the sizes it is, where there are several.
    pub layer: Option<Layer>,
    pub data: Vec<u8>,
}

/// How a film goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Filmed {
    /// The camera is on, or the user chose what to share.
    Began,
    /// The screen's sound goes out too.
    Sounds,
    /// It is over: with what to say to the user, or because they want it so.
    Over(Option<String>),
}

struct Filming {
    stop: AtomicBool,
    /// The layers of which the next picture has to stand alone, and those
    /// someone looks at, one bit each.
    keyframes: AtomicU8,
    wanted: AtomicU8,
    bitrate: AtomicU64,
    /// The user sees something else as their own picture.
    hidden: AtomicBool,
    /// The bitrate from which there would be another layer, or 0.
    next: AtomicU64,
}

/// The user's camera or screen, sending until this is dropped.
pub struct Film(Arc<Filming>);

const ALL_LAYERS: u8 = 0b111;
/// What a film may use until it is known how much gets through.
const FIRST_BITRATE: u64 = 500_000;

impl Film {
    /// Turns the camera on, or asks for a screen. `tell` is told how that
    /// goes, from the thread that films.
    pub fn start(
        subject: Subject,
        started: Instant,
        own: Arc<View>,
        mut send: impl FnMut(Encoded) + Send + 'static,
        tell: impl Fn(Filmed) + Send + 'static,
    ) -> Result<Self> {
        let filming = Arc::new(Filming {
            stop: false.into(),
            keyframes: 0.into(),
            wanted: ALL_LAYERS.into(),
            bitrate: FIRST_BITRATE.into(),
            hidden: false.into(),
            next: 0.into(),
        });
        let state = filming.clone();
        std::thread::Builder::new()
            .name("caelum-call-camera".into())
            .spawn(move || {
                let filmed = subject.open().and_then(|camera| {
                    let Some(mut camera) = camera else {
                        return Ok(());
                    };
                    if state.stop.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    tell(Filmed::Began);
                    if let Subject::Screen(_, listen) = &subject
                        && camera.listen(listen.clone())
                    {
                        tell(Filmed::Sounds);
                    }
                    film(&mut *camera, &subject, &state, started, &own, &mut send)
                });
                if !state.stop.load(Ordering::Relaxed) {
                    tell(Filmed::Over(filmed.err()));
                }
            })?;
        Ok(Self(filming))
    }

    /// The next picture has to stand alone, of one layer or of all.
    pub fn want_keyframe(&self, layer: Option<Layer>) {
        let layers = layer.map_or(ALL_LAYERS, bit);
        self.0.keyframes.fetch_or(layers, Ordering::Relaxed);
    }

    /// Someone looks at these layers only.
    pub fn set_wanted(&self, layers: &[Layer]) {
        let layers = layers.iter().fold(0, |all, layer| all | bit(*layer));
        self.0.wanted.store(layers, Ordering::Relaxed);
    }

    /// Whether the user's own picture shows something else.
    pub fn set_hidden(&self, hidden: bool) {
        self.0.hidden.store(hidden, Ordering::Relaxed);
    }

    /// The bitrate from which there would be another layer someone looks at.
    /// Whether that much gets through does not show by itself, as those there
    /// are use less.
    pub fn next_bitrate(&self) -> Option<u64> {
        Some(self.0.next.load(Ordering::Relaxed)).filter(|rate| *rate > 0)
    }

    /// How many bits a second get through.
    pub fn set_bitrate(&self, bitrate: u64) {
        self.0.bitrate.store(bitrate, Ordering::Relaxed);
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        self.0.stop.store(true, Ordering::Relaxed);
    }
}

/// How large pictures are to be, by what gets through and how fast this
/// device encodes.
struct Sizer {
    sizes: &'static [(u64, u32)],
    rate: u32,
    step: usize,
    /// Never larger than this again, as it took too long.
    most: usize,
    changed: Instant,
    /// Seconds a picture takes to encode, on average.
    took: f64,
}

impl Sizer {
    fn new(sizes: &'static [(u64, u32)], rate: u32, now: Instant) -> Self {
        let first = sizes.iter().rposition(|(from, _)| FIRST_BITRATE >= *from);
        Self {
            sizes,
            rate,
            step: first.unwrap_or(0),
            most: sizes.len() - 1,
            changed: now,
            took: 0.,
        }
    }

    fn encoded(&mut self, took: Duration) {
        self.took += (took.as_secs_f64() - self.took) * 0.1;
    }

    /// Which of the sizes to use.
    fn step(&mut self, bitrate: u64, now: Instant) -> usize {
        let since = now.saturating_duration_since(self.changed);
        if self.took * f64::from(self.rate) > BUSY
            && self.step > 0
            && since > Duration::from_secs(1)
        {
            self.step -= 1;
            self.most = self.step;
            self.changed = now;
            self.took = 0.;
        }
        let fits = self.sizes.iter().rposition(|(from, _)| bitrate >= *from);
        let fits = fits.unwrap_or(0).min(self.most);
        // Down at once, up only after a while, so that it does not go back
        // and forth.
        if fits < self.step || (fits > self.step && since > Duration::from_secs(4)) {
            self.step = fits;
            self.changed = now;
            log::debug!(
                "call: pictures of {} pixels for {bitrate} bits a second",
                self.sizes[fits].1
            );
        }
        self.step
    }
}

/// What the layers up to the one at `top` may use of the bitrate, each.
fn layer_bitrates(top: usize, bitrate: u64) -> impl Iterator<Item = (Layer, u64)> {
    let mut left = bitrate;
    Layer::ALL.into_iter().take(top + 1).map(move |layer| {
        // The largest there is has what the smaller ones leave.
        let rate = match (layer as usize) < top {
            true => left.min(layer.bitrate().into()),
            false => left,
        };
        left -= rate;
        (layer, rate)
    })
}

/// Encodes the pictures of one size.
struct Encoding {
    encoder: Encoder,
    layer: Option<Layer>,
}

impl Encoding {
    /// For pictures like this, unless `before` is.
    fn fitting(
        before: Option<Self>,
        layer: Option<Layer>,
        picture: &I420,
        rate: u32,
        bitrate: u64,
    ) -> Option<Self> {
        let fits = before.filter(|e| {
            let config = e.encoder.config();
            (config.width, config.height) == (picture.width, picture.height)
        });
        if fits.is_some() {
            return fits;
        }
        let config = EncoderConfig::new(picture.width, picture.height, rate, bitrate as u32);
        let encoder = Encoder::new(config)
            .inspect_err(|e| log::warn!("call: cannot encode pictures: {e}"))
            .ok()?;
        Some(Self { encoder, layer })
    }
}

fn film(
    camera: &mut dyn Camera,
    subject: &Subject,
    state: &Filming,
    started: Instant,
    own: &View,
    send: &mut dyn FnMut(Encoded),
) -> Result<(), String> {
    let mut encodings: Vec<Encoding> = Vec::new();
    let mut sizer = Sizer::new(subject.sizes(), subject.rate(), Instant::now());
    let mut last: Option<Instant> = None;
    let mut seen = Instant::now();
    // What a screen showed last, and how often it was sent again.
    let mut still: Option<(I420, u32)> = None;
    // A little early is fine, as cameras are not that even.
    let spacing = Duration::from_secs(1) / (subject.rate() + 3);
    while !state.stop.load(Ordering::Relaxed) {
        if camera.is_over() {
            return Ok(());
        }
        let next = camera.next(Duration::from_millis(100))?;
        let now = Instant::now();
        let early = last.is_some_and(|last| now - last < spacing);
        let picture = match next {
            Some(picture) => {
                seen = now;
                if subject.is_screen() {
                    // The last before it stands still must not get lost.
                    still = Some((picture.clone(), 0));
                }
                picture
            }
            None => {
                if !subject.is_screen() {
                    if seen.elapsed() > NO_PICTURES {
                        return Err("The camera sends no pictures.".into());
                    }
                    continue;
                }
                let Some((picture, again)) = &mut still else {
                    continue;
                };
                let wanted = state.keyframes.load(Ordering::Relaxed) != 0;
                let wait = if *again < STILL_TIMES {
                    STILL
                } else {
                    STILL_THERE
                };
                let due = last.is_none_or(|last| now - last > wait);
                // The first time right away: the one before may have been
                // left out as too early.
                if !wanted && !due && *again > 0 {
                    continue;
                }
                *again = (*again + 1).min(STILL_TIMES);
                picture.clone()
            }
        };
        if early {
            continue;
        }
        last = Some(now);
        let bitrate = state
            .bitrate
            .load(Ordering::Relaxed)
            .clamp(80_000, MOST_BITRATE);
        let top = sizer.step(bitrate, now);
        let next = (top + 1..=sizer.most).next().filter(|next| {
            let wanted = state.wanted.load(Ordering::Relaxed);
            subject.is_layered() && wanted & bit(Layer::ALL[*next]) != 0
        });
        let next = next.map_or(0, |next| subject.sizes()[next].0);
        state.next.store(next, Ordering::Relaxed);
        let time = now.saturating_duration_since(started).as_micros() as u64 * 9 / 100;
        let mut picture = picture.shrink(subject.sizes()[top].1);
        if !state.hidden.load(Ordering::Relaxed) {
            let mirror = !subject.is_screen() && camera.looks_at_user();
            show_own(&picture, mirror, own);
        }
        let mut layers: Vec<(Option<Layer>, u64)> = if subject.is_layered() {
            let wanted = state.wanted.load(Ordering::Relaxed);
            // Without those that no one looks at. One that comes back starts
            // with a picture that stands alone, as its encoder is a new one.
            let looked_at = |layer: Layer| wanted & bit(layer) != 0;
            layer_bitrates(top, bitrate)
                .filter(|(layer, _)| looked_at(*layer))
                .map(|(layer, rate)| (Some(layer), rate))
                .collect()
        } else {
            vec![(None, bitrate)]
        };
        // The largest first, of which the others are made.
        layers.reverse();
        encodings.retain(|e| layers.iter().any(|(layer, _)| *layer == e.layer));
        let encoding = Instant::now();
        let full = picture.width * picture.height;
        for (layer, bitrate) in layers {
            if let Some(layer) = layer {
                let below = Layer::ALL[top].smaller();
                let by = layer.smaller() / below;
                picture = picture.shrink(full / (by * by));
            }
            let before = encodings.iter().position(|e| e.layer == layer);
            let before = before.map(|at| encodings.swap_remove(at));
            let fitting = Encoding::fitting(before, layer, &picture, subject.rate(), bitrate);
            let (Some(mut one), Some(view)) = (fitting, picture.view()) else {
                return Err(match subject {
                    Subject::Screen(..) => "What you share cannot be sent.".into(),
                    _ => "The camera's pictures cannot be sent.".into(),
                });
            };
            one.encoder.set_rates(bitrate as u32, subject.rate());
            let bits = layer.map_or(ALL_LAYERS, bit);
            let keyframe = state.keyframes.fetch_and(!bits, Ordering::Relaxed) & bits != 0;
            match one.encoder.encode(&view, keyframe) {
                Ok(Some(frame)) => send(Encoded {
                    time,
                    layer,
                    data: frame.data,
                }),
                // Left out to stay within the bitrate.
                Ok(None) => {
                    if keyframe {
                        state.keyframes.fetch_or(bits, Ordering::Relaxed);
                    }
                }
                Err(e) => log::warn!("call: cannot encode a picture: {e}"),
            }
            encodings.push(one);
        }
        sizer.encoded(encoding.elapsed());
    }
    Ok(())
}

/// Shows the user what they send, themselves as a mirror does.
fn show_own(picture: &I420, mirror: bool, own: &View) {
    let pixels = OWN_WIDTH * OWN_WIDTH * picture.height / picture.width.max(1);
    let shown = picture.clone().shrink(pixels).to_picture();
    let Ok(mut shown) = shown else { return };
    if mirror {
        let pixels = shown.bgra.as_chunks_mut::<4>().0;
        for row in pixels.chunks_exact_mut(shown.width as usize) {
            row.reverse();
        }
    }
    own.show(shown);
}

/// An encoded picture that arrived.
pub struct Arrived {
    pub data: Arc<[u8]>,
    /// Nothing is missing between it and the one before.
    pub follows: bool,
    pub turned: Turned,
}

/// Decodes someone's pictures until it is dropped.
pub struct Screen {
    pictures: Sender<Arrived>,
    waiting: Arc<AtomicU64>,
}

impl Screen {
    /// `ask` asks the sender for a picture that stands alone.
    pub fn start(view: Arc<View>, ask: impl Fn() + Send + 'static) -> Result<Self> {
        let (pictures, arrived) = channel();
        let waiting = Arc::new(AtomicU64::new(0));
        let left = waiting.clone();
        std::thread::Builder::new()
            .name("caelum-call-pictures".into())
            .spawn(move || show(&arrived, &left, &view, &ask))?;
        Ok(Self { pictures, waiting })
    }

    pub fn receive(&self, picture: Arrived) {
        self.waiting.fetch_add(1, Ordering::Relaxed);
        let _ = self.pictures.send(picture);
    }
}

fn show(arrived: &Receiver<Arrived>, waiting: &AtomicU64, view: &View, ask: &dyn Fn()) {
    let mut decoder = vp8_decoder::Decoder::new();
    decoder.set_max_pixels(MOST_PIXELS);
    // Nothing can be made of the pictures until one stands alone.
    let mut lost = true;
    let mut asked: Option<Instant> = None;
    loop {
        let next = arrived.recv_timeout(ASK_AGAIN);
        let left = match &next {
            Ok(_) => waiting.fetch_sub(1, Ordering::Relaxed) - 1,
            Err(RecvTimeoutError::Timeout) => 0,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if let Ok(picture) = next {
            let alone = picture.data.first().is_some_and(|b| b & 1 == 0);
            lost |= !picture.follows || left > MOST_WAITING;
            if alone || !lost {
                match decoder.decode(&picture.data) {
                    Ok(shown) => {
                        lost = false;
                        // Only the latest is worth showing.
                        if left < 3
                            && let Some(shown) = shown
                        {
                            let i420 = I420 {
                                width: shown.width,
                                height: shown.height,
                                data: shown.to_i420(),
                            };
                            match i420.upright(picture.turned).to_picture() {
                                Ok(picture) => view.show(picture),
                                Err(e) => log::debug!("call: a picture cannot show: {e:#}"),
                            }
                        }
                    }
                    Err(e) => {
                        log::debug!("call: a damaged picture: {e}");
                        lost = true;
                    }
                }
            }
            if lost && asked.is_none_or(|at| at.elapsed() > ASK_AGAIN) {
                asked = Some(Instant::now());
                ask();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// A bright square on a dark ground, further right in each picture.
    fn scene(width: u32, height: u32, step: u32) -> I420 {
        let mut bgra = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let left = (step * 4) % (width - 40);
                let inside = (left..left + 40).contains(&x) && (20..60).contains(&y);
                bgra.extend(if inside {
                    [40, 40, 220, 255]
                } else {
                    [90, 50, (x / 4) as u8, 255]
                });
            }
        }
        I420::from_bgra(width, height, &bgra).unwrap()
    }

    #[test]
    fn lines_may_be_padded() {
        let line = [220, 40, 40, 255].repeat(16);
        let blue = [40, 40, 220, 255].repeat(16);
        let expected = I420::from_bgra(16, 2, &blue.repeat(2)).unwrap();
        // The last line may end early.
        let padded = [&line[..], &[7; 12], &line[..]].concat();
        assert_eq!(I420::from_rgba(16, 2, 76, &padded).unwrap(), expected);
        assert!(I420::from_rgba(16, 2, 76, &padded[1..]).is_err());
        assert!(I420::from_rgba(16, 2, 60, &padded).is_err());
        assert!(I420::from_rgba(0, 2, 60, &padded).is_err());
    }

    /// So many so far, of this size.
    struct Scenes(u32, u32, u32);

    impl Camera for Scenes {
        fn next(&mut self, _: Duration) -> Result<Option<I420>, String> {
            std::thread::sleep(Duration::from_millis(33));
            self.0 += 1;
            Ok(Some(scene(self.1, self.2, self.0)))
        }
    }

    #[test]
    fn turning_moves_the_corners() {
        let picture = I420 {
            width: 4,
            height: 2,
            data: vec![1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 20, 21],
        };
        let turned = picture.clone().upright(Turned::Quarter);
        assert_eq!((turned.width, turned.height), (2, 4));
        assert_eq!(turned.data, [5, 1, 6, 2, 7, 3, 8, 4, 10, 11, 20, 21]);
        let back = turned.upright(Turned::ThreeQuarters);
        assert_eq!(back, picture);
        let over = picture.clone().upright(Turned::Half);
        assert_eq!(over.data, [8, 7, 6, 5, 4, 3, 2, 1, 11, 10, 21, 20]);
    }

    #[test]
    fn colors_survive_the_way_there_and_back() {
        let bgra: Vec<u8> = [40u8, 80, 200, 255].repeat(64 * 48);
        let picture = I420::from_bgra(64, 48, &bgra)
            .unwrap()
            .to_picture()
            .unwrap();
        for (a, b) in picture.bgra.iter().zip(&bgra) {
            assert!(a.abs_diff(*b) < 6, "{a} {b}");
        }
    }

    #[test]
    fn pictures_shrink_to_what_gets_through() {
        let mut now = Instant::now();
        let mut sizer = Sizer::new(&SIZES, RATE, now);
        assert_eq!(SIZES[sizer.step(600_000, now)].1, 640 * 360);
        assert_eq!(SIZES[sizer.step(100_000, now)].1, 320 * 180);
        assert_eq!(
            SIZES[sizer.step(2_000_000, now)].1,
            320 * 180,
            "not up at once"
        );
        now += Duration::from_secs(5);
        assert_eq!(SIZES[sizer.step(2_000_000, now)].1, 1280 * 720);
        // Too much for this device.
        for _ in 0..100 {
            sizer.encoded(Duration::from_millis(50));
        }
        now += Duration::from_secs(5);
        assert_eq!(SIZES[sizer.step(2_000_000, now)].1, 640 * 360);
        now += Duration::from_secs(60);
        assert_eq!(SIZES[sizer.step(2_000_000, now)].1, 640 * 360, "not again");

        let small = scene(1280, 720, 0).shrink(480 * 270);
        assert_eq!((small.width, small.height), (480, 270));
        assert_eq!(small.data.len(), I420::length(480, 270));
    }

    #[test]
    fn a_camera_goes_out_in_as_many_sizes_as_get_through() {
        let (send, sent) = channel::<Encoded>();
        let camera = Arc::new(|| Ok(Box::new(Scenes(0, 320, 180)) as Box<dyn Camera>));
        let film = Film::start(
            Subject::LayeredCamera(camera),
            Instant::now(),
            View::new(),
            move |one| {
                let _ = send.send(one);
            },
            |_| {},
        )
        .unwrap();
        film.set_bitrate(2_000_000);
        // Goes on until the pictures of one time come in these layers, each
        // this wide.
        let until = |expected: &[(Layer, u16)]| {
            let deadline = Instant::now() + Duration::from_secs(30);
            let (mut time, mut layers) = (0, Vec::new());
            while layers != expected {
                assert!(Instant::now() < deadline, "{layers:?}");
                let one = sent.recv_timeout(Duration::from_secs(5)).unwrap();
                if one.time != time {
                    (time, layers) = (one.time, Vec::new());
                }
                // The size is in the pictures that stand alone.
                if one.data[0] & 1 == 0 {
                    let width = u16::from_le_bytes([one.data[6], one.data[7]]) & 0x3fff;
                    layers.push((one.layer.unwrap(), width));
                }
                film.want_keyframe(None);
            }
        };
        use Layer::{High, Low, Middle};
        until(&[(High, 320), (Middle, 160), (Low, 80)]);
        // Nobody looks at the largest.
        film.set_wanted(&[Low, Middle]);
        until(&[(Middle, 160), (Low, 80)]);
    }

    #[test]
    fn a_shared_screen_is_not_mirrored() {
        let own = View::new();
        let screen = Arc::new(|| Ok(Some(Box::new(Scenes(0, 640, 360)) as Box<dyn Camera>)));
        let film = Film::start(
            Subject::Screen(screen, Arc::new(|_| {})),
            Instant::now(),
            own.clone(),
            |_| {},
            |_| {},
        )
        .unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        let shown = loop {
            if let Some(shown) = own.take() {
                break shown;
            }
            assert!(Instant::now() < until, "no picture");
            std::thread::sleep(Duration::from_millis(2));
        };
        drop(film);
        // The ground gets redder to the right.
        let row = shown.bgra.chunks_exact(4 * shown.width as usize);
        let row = row.last().unwrap();
        assert!(row[2] < 30 && row[row.len() - 2] > 100);
    }

    #[test]
    fn the_smaller_layers_leave_the_rest_to_the_largest() {
        let of = |top, rate| {
            let rates = layer_bitrates(top, rate).map(|(_, rate)| rate);
            rates.collect::<Vec<_>>()
        };
        assert_eq!(of(0, 100_000), [100_000]);
        assert_eq!(of(1, 400_000), [130_000, 270_000]);
        assert_eq!(of(2, 2_000_000), [130_000, 400_000, 1_470_000]);
    }

    /// From one camera to the other's screen, with a picture lost on the
    /// way: it asks for a new one and goes on.
    #[test]
    fn a_film_shows_and_recovers_from_a_loss() {
        let view = View::new();
        let film: Arc<Mutex<Option<Film>>> = Arc::default();
        let asked = Arc::new(AtomicU64::new(0));
        let screen = {
            let (film, asked) = (film.clone(), asked.clone());
            Screen::start(view.clone(), move || {
                asked.fetch_add(1, Ordering::Relaxed);
                if let Some(film) = &*film.lock().unwrap() {
                    film.want_keyframe(None);
                }
            })
            .unwrap()
        };
        let own = View::new();
        let mut count = 0;
        let mut times = Vec::new();
        let started = Instant::now();
        *film.lock().unwrap() = Some(
            Film::start(
                Subject::Camera(Arc::new(|| Ok(Box::new(Scenes(0, 640, 360))))),
                started,
                own.clone(),
                move |encoded| {
                    count += 1;
                    times.push(encoded.time);
                    assert!(times.is_sorted());
                    if count != 10 {
                        screen.receive(Arrived {
                            data: encoded.data.into(),
                            follows: count != 11,
                            turned: Turned::Upright,
                        });
                    }
                },
                |filmed| assert_eq!(filmed, Filmed::Began),
            )
            .unwrap(),
        );
        let mut picture = None;
        for _ in 0..25 {
            let until = Instant::now() + Duration::from_secs(5);
            picture = loop {
                if let Some(picture) = view.take() {
                    break Some(picture);
                }
                assert!(Instant::now() < until, "no picture");
                std::thread::sleep(Duration::from_millis(2));
            };
        }
        assert!(asked.load(Ordering::Relaxed) >= 1);
        let picture = picture.unwrap();
        assert_eq!((picture.width, picture.height), (640, 360));
        // The ground at the left, away from the square.
        let at = (300 * 640 + 4) * 4;
        let [b, g, r] = [0, 1, 2].map(|i| picture.bgra[at + i]);
        assert!(
            b.abs_diff(90) < 20 && g.abs_diff(50) < 20 && r < 25,
            "{b} {g} {r}"
        );
        let mirror = own.take().unwrap();
        assert_eq!((mirror.width, mirror.height), (480, 270));
        // The ground gets redder to the right, so in the mirror to the left.
        assert!(mirror.bgra[4 * 480 * 260 + 2] > 100);
    }
}
