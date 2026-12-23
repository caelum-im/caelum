//! The pictures of a call: the camera's go out as VP8, as large and as many
//! as the network and the processor allow, and those that arrive are
//! decoded to show.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, ensure};
use vp8_encoder::{Encoder, EncoderConfig};
use yuv::{
    BufferStoreMut, YuvConversionMode, YuvPlanarImage, YuvPlanarImageMut, YuvRange,
    YuvStandardMatrix,
};

use crate::peer::Turned;
use crate::{Picture, View};

/// The most pictures a second.
const RATE: u32 = 30;
/// The bitrates at which pictures get larger, and how many pixels they have
/// then.
const SIZES: [(u64, u32); 4] = [
    (0, 320 * 180),
    (250_000, 480 * 270),
    (500_000, 640 * 360),
    (1_100_000, 1280 * 720),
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

    pub fn from_bgra(width: u32, height: u32, bgra: &[u8]) -> Result<Self> {
        ensure!(
            width > 0 && height > 0 && bgra.len() == width as usize * height as usize * 4,
            "a picture of another size than it says"
        );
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
        yuv::bgra_to_yuv420(
            &mut image,
            bgra,
            width * 4,
            YuvRange::Limited,
            YuvStandardMatrix::Bt601,
            YuvConversionMode::Balanced,
        )
        .context("cannot convert the camera's picture")?;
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

/// A camera that is on until this is dropped.
pub trait Camera {
    /// The next picture, upright, or `None` if there is none within `wait`.
    /// The error is for the user.
    fn next(&mut self, wait: Duration) -> Result<Option<I420>, String>;

    /// Whether it looks at the user, who then sees themselves as in a
    /// mirror.
    fn looks_at_user(&self) -> bool {
        true
    }
}

/// Turns a camera on, on the thread that then uses it. The error is for the
/// user.
pub type OpenCamera = Arc<dyn Fn() -> Result<Box<dyn Camera>, String> + Send + Sync>;

/// An encoded picture to send, at its time in 90000ths of a second.
pub struct Encoded {
    pub time: u64,
    pub data: Vec<u8>,
}

struct Filming {
    stop: AtomicBool,
    keyframe: AtomicBool,
    bitrate: AtomicU64,
}

/// The user's camera, sending until this is dropped.
pub struct Film(Arc<Filming>);

impl Film {
    /// Turns the camera on. `failed` is told what to say to the user if
    /// that does not work, or stops working.
    pub fn start(
        open: OpenCamera,
        started: Instant,
        own: Arc<View>,
        mut send: impl FnMut(Encoded) + Send + 'static,
        failed: impl FnOnce(String) + Send + 'static,
    ) -> Result<Self> {
        let filming = Arc::new(Filming {
            stop: false.into(),
            keyframe: false.into(),
            bitrate: SIZES[2].0.into(),
        });
        let state = filming.clone();
        std::thread::Builder::new()
            .name("anemo-call-camera".into())
            .spawn(move || {
                let filmed = open()
                    .and_then(|mut camera| film(&mut *camera, &state, started, &own, &mut send));
                if let Err(e) = filmed
                    && !state.stop.load(Ordering::Relaxed)
                {
                    failed(e);
                }
            })?;
        Ok(Self(filming))
    }

    /// The next picture has to stand alone.
    pub fn want_keyframe(&self) {
        self.0.keyframe.store(true, Ordering::Relaxed);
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
    step: usize,
    /// Never larger than this again, as it took too long.
    most: usize,
    changed: Instant,
    /// Seconds a picture takes to encode, on average.
    took: f64,
}

impl Sizer {
    fn new(now: Instant) -> Self {
        Self {
            step: 2,
            most: SIZES.len() - 1,
            changed: now,
            took: 0.,
        }
    }

    fn encoded(&mut self, took: Duration) {
        self.took += (took.as_secs_f64() - self.took) * 0.1;
    }

    fn pixels(&mut self, bitrate: u64, now: Instant) -> u32 {
        let since = now.saturating_duration_since(self.changed);
        if self.took * f64::from(RATE) > BUSY && self.step > 0 && since > Duration::from_secs(1) {
            self.step -= 1;
            self.most = self.step;
            self.changed = now;
            self.took = 0.;
        }
        let fits = SIZES.iter().rposition(|(from, _)| bitrate >= *from);
        let fits = fits.unwrap_or(0).min(self.most);
        // Down at once, up only after a while, so that it does not go back
        // and forth.
        if fits < self.step || (fits > self.step && since > Duration::from_secs(4)) {
            self.step = fits;
            self.changed = now;
        }
        SIZES[self.step].1
    }
}

fn film(
    camera: &mut dyn Camera,
    state: &Filming,
    started: Instant,
    own: &View,
    send: &mut dyn FnMut(Encoded),
) -> Result<(), String> {
    let mut encoder: Option<Encoder> = None;
    let mut sizer = Sizer::new(Instant::now());
    let mut last: Option<Instant> = None;
    let mut seen = Instant::now();
    while !state.stop.load(Ordering::Relaxed) {
        let Some(picture) = camera.next(Duration::from_millis(200))? else {
            if seen.elapsed() > Duration::from_secs(10) {
                return Err("The camera sends no pictures.".into());
            }
            continue;
        };
        let now = Instant::now();
        seen = now;
        // A little early is fine, as cameras are not that even.
        let spacing = Duration::from_secs(1) / (RATE + 3);
        if last.is_some_and(|last| now - last < spacing) {
            continue;
        }
        last = Some(now);
        let bitrate = state
            .bitrate
            .load(Ordering::Relaxed)
            .clamp(80_000, MOST_BITRATE);
        let picture = picture.shrink(sizer.pixels(bitrate, now));
        show_own(&picture, camera.looks_at_user(), own);
        let encoding = Instant::now();
        let fits = encoder.as_ref().is_some_and(|e| {
            let config = e.config();
            (config.width, config.height) == (picture.width, picture.height)
        });
        if !fits {
            let config = EncoderConfig::new(picture.width, picture.height, RATE, bitrate as u32);
            encoder = Encoder::new(config)
                .inspect_err(|e| log::warn!("call: cannot encode pictures: {e}"))
                .ok();
        }
        let (Some(encoder), Some(view)) = (&mut encoder, picture.view()) else {
            return Err("The camera's pictures cannot be sent.".into());
        };
        encoder.set_rates(bitrate as u32, RATE);
        let keyframe = state.keyframe.swap(false, Ordering::Relaxed);
        match encoder.encode(&view, keyframe) {
            Ok(Some(frame)) => {
                let time = now.saturating_duration_since(started).as_micros() as u64 * 9 / 100;
                send(Encoded {
                    time,
                    data: frame.data,
                });
            }
            // Left out to stay within the bitrate.
            Ok(None) => {
                if keyframe {
                    state.keyframe.store(true, Ordering::Relaxed);
                }
            }
            Err(e) => log::warn!("call: cannot encode a picture: {e}"),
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
            .name("anemo-call-pictures".into())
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

    struct Scenes(u32, Turned);

    impl Camera for Scenes {
        fn next(&mut self, _: Duration) -> Result<Option<I420>, String> {
            std::thread::sleep(Duration::from_millis(33));
            self.0 += 1;
            Ok(Some(scene(640, 360, self.0).upright(self.1)))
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
        let mut sizer = Sizer::new(now);
        assert_eq!(sizer.pixels(600_000, now), 640 * 360);
        assert_eq!(sizer.pixels(100_000, now), 320 * 180);
        assert_eq!(sizer.pixels(2_000_000, now), 320 * 180, "not up at once");
        now += Duration::from_secs(5);
        assert_eq!(sizer.pixels(2_000_000, now), 1280 * 720);
        // Too much for this device.
        for _ in 0..100 {
            sizer.encoded(Duration::from_millis(50));
        }
        now += Duration::from_secs(5);
        assert_eq!(sizer.pixels(2_000_000, now), 640 * 360);
        now += Duration::from_secs(60);
        assert_eq!(sizer.pixels(2_000_000, now), 640 * 360, "not again");

        let small = scene(1280, 720, 0).shrink(480 * 270);
        assert_eq!((small.width, small.height), (480, 270));
        assert_eq!(small.data.len(), I420::length(480, 270));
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
                    film.want_keyframe();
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
                Arc::new(|| Ok(Box::new(Scenes(0, Turned::Upright)))),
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
                |e| panic!("{e}"),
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
