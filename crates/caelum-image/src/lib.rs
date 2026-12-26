// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Decoding of avatars and inline pictures, animations included, into frames
//! sized for the screen.
//!
//! This is a crate of its own so that debug builds can optimize it: decoders
//! are generic over their reader and get compiled where they are used, and
//! unoptimized they take many seconds for a short animation.
//!
//! The browser build runs "background" tasks on its only thread, so decoding
//! there is a future that pauses between frames and lets the page paint and
//! take input. Elsewhere it runs on a background thread in one go.

pub mod qr;

use std::io::Cursor;

use anyhow::{Context as _, Result, ensure};
use fast_image_resize::{ResizeOptions, Resizer};
use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
use image::{AnimationDecoder, Delay, DynamicImage, Frame, ImageDecoder, Rgba, RgbaImage};
use imagesize::ImageType;

const MAX_PIXELS: u32 = 16 * 1024 * 1024;
/// The most a picture without animation may have where someone opened it,
/// or sends it: as many as the largest cameras make.
const MAX_STILL_PIXELS: u32 = if cfg!(target_family = "wasm") {
    // The page's memory never shrinks again.
    64 * 1024 * 1024
} else if cfg!(target_os = "android") {
    128 * 1024 * 1024
} else {
    256 * 1024 * 1024
};
/// The most it may have to be kept in all its detail, which takes four
/// bytes for each.
const MAX_DETAIL_PIXELS: u32 = if cfg!(any(target_family = "wasm", target_os = "android")) {
    64 * 1024 * 1024
} else {
    128 * 1024 * 1024
};
const MAX_FRAMES: usize = 1024;
const FRAME_BUDGET: usize = 64 * 1024 * 1024;
/// The smallest copy [`decode_levels`] makes is no larger than this either
/// way.
const SMALLEST_LEVEL: u32 = 512;

/// Decodes a picture to be shown at `target` device pixels, cropped like
/// GPUI's `ObjectFit::Cover`. Frames come out in BGRA, the channel order of
/// GPUI's textures, ready for `RenderImage::new`.
pub async fn decode(kind: ImageType, bytes: &[u8], target: (u32, u32)) -> Result<Vec<Frame>> {
    let mut frames = Frames::new(Fit::Cover(target));
    frames.decode(kind, bytes).await?;
    let mut frames = frames.items;
    ensure!(!frames.is_empty(), "No image frames");
    to_bgra(&mut frames).await;
    Ok(frames)
}

/// A whole picture, as [`decode_levels`] gives it.
pub struct Whole {
    /// Its own width and height, which the first level may be smaller than.
    pub size: (u32, u32),
    pub levels: Vec<Vec<Frame>>,
}

/// Part of a picture, as [`decode_tiles`] cuts it.
pub struct Tile {
    /// Where its left upper corner is in the picture.
    pub x: u32,
    pub y: u32,
    pub frame: Frame,
}

/// Decodes a whole picture to look at on its own, zoomed in and out: turned
/// as its file says, no larger than `max` pixels either way, and after it
/// smaller copies, each half the size of the one before, down to one that
/// fits within [`SMALLEST_LEVEL`]. The atlas has no mipmaps, so showing the
/// copy nearest in size keeps fine detail from flickering when it shrinks.
/// An animation gets no copies. Frames come out in BGRA, as from [`decode`].
pub async fn decode_levels(kind: ImageType, bytes: &[u8], max: u32) -> Result<Whole> {
    let mut frames = Frames::new(Fit::Within(max.max(1)));
    frames.decode(kind, bytes).await?;
    let mut whole = frames.items;
    ensure!(!whole.is_empty(), "No image frames");
    let size = (frames.natural).unwrap_or_else(|| whole[0].buffer().dimensions());
    to_bgra(&mut whole).await;
    let mut levels = vec![whole];
    let mut resizer = Resizer::new();
    let mut pacer = Pacer::new();
    while let [frame] = levels[levels.len() - 1].as_slice() {
        let (w, h) = frame.buffer().dimensions();
        if w.max(h) <= SMALLEST_LEVEL {
            break;
        }
        let half = filtered(&mut resizer, frame, ((w / 2).max(1), (h / 2).max(1)))?;
        levels.push(vec![half]);
        pacer.breathe().await;
    }
    Ok(Whole { size, levels })
}

/// Decodes a picture without animation in all its detail, for one larger
/// than [`decode_levels`] made it: turned as its file says, and cut into
/// tiles that show `side` pixels each way, as textures only grow so large.
/// Each has a pixel more of what is beside it, so that no seam shows
/// between two.
pub async fn decode_tiles(kind: ImageType, bytes: &[u8], side: u32) -> Result<Vec<Tile>> {
    let mut frames = Frames::new(Fit::Tiles(side.max(1)));
    frames.decode(kind, bytes).await?;
    ensure!(!frames.tiles.is_empty(), "No picture to cut");
    Ok(frames.tiles)
}

/// [`decode_tiles`] in one go, for a background thread.
#[cfg(not(target_family = "wasm"))]
pub fn decode_tiles_now(kind: ImageType, bytes: &[u8], side: u32) -> Result<Vec<Tile>> {
    now(decode_tiles(kind, bytes, side))
}

/// [`decode_levels`] in one go, for a background thread.
#[cfg(not(target_family = "wasm"))]
pub fn decode_levels_now(kind: ImageType, bytes: &[u8], max: u32) -> Result<Whole> {
    now(decode_levels(kind, bytes, max))
}

/// From the decoders' RGBA to the BGRA of GPUI's textures.
async fn to_bgra(frames: &mut [Frame]) {
    let mut pacer = Pacer::new();
    for frame in frames {
        for pixel in frame.buffer_mut().pixels_mut() {
            pixel.0.swap(0, 2);
        }
        pacer.breathe().await;
    }
}

/// A profile picture from an image file's content: its first frame, cut to
/// the middle square and scaled to `size` pixels, as PNG.
pub async fn avatar_png(bytes: &[u8], size: u32) -> Result<Vec<u8>> {
    // Outside the browser in one go, so the future holds no decoder (which
    // is not `Send`) across an await.
    #[cfg(not(target_family = "wasm"))]
    let image = now(first_frame(bytes, size))?;
    #[cfg(target_family = "wasm")]
    let image = first_frame(bytes, size).await?;
    png(image)
}

/// A profile picture as notifications show it: its first frame, cut to a
/// circle no wider than `size` pixels, as PNG.
pub async fn round_png(bytes: &[u8], size: u32) -> Result<Vec<u8>> {
    let image = first_frame(bytes, size).await?;
    // A picture smaller than `size` comes in its own shape.
    let (width, height) = image.dimensions();
    let side = width.min(height);
    let (left, top) = ((width - side) / 2, (height - side) / 2);
    let mut image = image::imageops::crop_imm(&image, left, top, side, side).to_image();
    let radius = side as f32 / 2.;
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        let from_center = (x as f32 + 0.5 - radius).hypot(y as f32 + 0.5 - radius);
        // The edge fades over one pixel.
        let covered = (radius - from_center + 0.5).clamp(0., 1.);
        pixel.0[3] = (f32::from(pixel.0[3]) * covered).round() as u8;
    }
    png(image)
}

/// [`round_png`] in one go, for a background thread.
#[cfg(not(target_family = "wasm"))]
pub fn round_png_now(bytes: &[u8], size: u32) -> Result<Vec<u8>> {
    now(round_png(bytes, size))
}

/// The width, height and RGBA pixels of a PNG, for interfaces that take no
/// picture files.
pub fn png_pixels(png: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let decoder = PngDecoder::new(Cursor::new(png))?;
    check_size(&decoder)?;
    let image = DynamicImage::from_decoder(decoder)?.into_rgba8();
    let (width, height) = image.dimensions();
    Ok((width, height, image.into_raw()))
}

/// A picture's first frame, cut to the middle square and scaled to `size`
/// pixels, or as it is where it is smaller.
async fn first_frame(bytes: &[u8], size: u32) -> Result<RgbaImage> {
    let kind = imagesize::image_type(bytes).context("Not a picture this app can read")?;
    let mut frames = Frames::new(Fit::Cover((size, size)));
    frames.first_only = true;
    frames.decode(kind, bytes).await?;
    let frame = frames.items.into_iter().next().context("No image frames")?;
    Ok(frame.into_buffer())
}

fn png(image: RgbaImage) -> Result<Vec<u8>> {
    let mut png = Vec::new();
    DynamicImage::ImageRgba8(image)
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .context("Could not write the picture")?;
    Ok(png)
}

/// A smaller copy of a picture, for others to show before or instead of
/// the whole.
pub struct Thumbnail {
    pub data: Vec<u8>,
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
}

/// A picture's first frame, turned as its file says and scaled to fit
/// within `max` pixels both ways, keeping its shape: as JPEG, or PNG where
/// it is see-through. `None` when the picture fits already. It decodes the
/// whole picture, so it belongs on a background thread.
pub fn thumbnail(bytes: &[u8], max: u32) -> Result<Option<Thumbnail>> {
    let size = imagesize::blob_size(bytes).context("Not a picture this app can read")?;
    let (width, height) = (size.width as u64, size.height as u64);
    ensure!(
        width.saturating_mul(height) <= u64::from(MAX_STILL_PIXELS),
        "Image too large"
    );
    if width <= u64::from(max) && height <= u64::from(max) {
        return Ok(None);
    }
    let mut decoder = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()?
        .into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    let pixels = image.thumbnail(max, max).into_rgba8();
    let (width, height) = pixels.dimensions();
    let see_through = pixels.pixels().any(|p| p.0[3] < u8::MAX);
    let mut data = Vec::new();
    let mime = if see_through {
        DynamicImage::ImageRgba8(pixels)
            .write_to(&mut Cursor::new(&mut data), image::ImageFormat::Png)
            .context("Could not write the thumbnail")?;
        "image/png"
    } else {
        let rgb = DynamicImage::ImageRgba8(pixels).into_rgb8();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, 80)
            .encode_image(&rgb)
            .context("Could not write the thumbnail")?;
        "image/jpeg"
    };
    Ok(Some(Thumbnail {
        data,
        mime,
        width,
        height,
    }))
}

/// [`decode`] in one go, for a background thread. Only the browser build
/// pauses, so the future is done the first time it is polled.
#[cfg(not(target_family = "wasm"))]
pub fn decode_now(kind: ImageType, bytes: &[u8], target: (u32, u32)) -> Result<Vec<Frame>> {
    now(decode(kind, bytes, target))
}

/// The result of a decoding future, which outside the browser never pauses.
#[cfg(not(target_family = "wasm"))]
fn now<T>(future: impl Future<Output = T>) -> T {
    use std::task::{Context, Poll, Waker};
    let mut future = std::pin::pin!(future);
    match future
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        Poll::Ready(result) => result,
        Poll::Pending => unreachable!("Decoding paused outside the browser"),
    }
}

/// Hands the thread back to the browser's event loop every few milliseconds.
struct Pacer {
    #[cfg(target_family = "wasm")]
    since: web_time::Instant,
}

impl Pacer {
    fn new() -> Self {
        Self {
            #[cfg(target_family = "wasm")]
            since: web_time::Instant::now(),
        }
    }

    async fn breathe(&mut self) {
        #[cfg(target_family = "wasm")]
        if self.since.elapsed() >= std::time::Duration::from_millis(8) {
            YieldNow(false).await;
            self.since = web_time::Instant::now();
        }
    }
}

/// Pending once, after asking to be polled again. The browser build's GPUI
/// executor runs the next poll from a new event loop task (setTimeout), so
/// the page can paint in between.
#[cfg(target_family = "wasm")]
struct YieldNow(bool);

#[cfg(target_family = "wasm")]
impl Future for YieldNow {
    type Output = ();

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        if self.0 {
            return std::task::Poll::Ready(());
        }
        self.0 = true;
        cx.waker().wake_by_ref();
        std::task::Poll::Pending
    }
}

fn check_size(decoder: &impl ImageDecoder) -> Result<()> {
    check_pixels(decoder, MAX_PIXELS)
}

fn check_pixels(decoder: &impl ImageDecoder, most: u32) -> Result<()> {
    let (w, h) = decoder.dimensions();
    ensure!(w.saturating_mul(h) <= most, "Image too large");
    Ok(())
}

/// How decoded frames are sized.
#[derive(Clone, Copy)]
enum Fit {
    /// For a box of these device pixels, cropped like `ObjectFit::Cover`.
    Cover((u32, u32)),
    /// Whole, no larger than this either way.
    Within(u32),
    /// As large as it is, in tiles of this size: see [`decode_tiles`].
    Tiles(u32),
}

struct Frames {
    fit: Fit,
    /// Leave out all but an animation's first frame.
    first_only: bool,
    resizer: Resizer,
    items: Vec<Frame>,
    tiles: Vec<Tile>,
    /// The size of a picture without animation, before it shrinks.
    natural: Option<(u32, u32)>,
    pacer: Pacer,
}

impl Frames {
    fn new(fit: Fit) -> Self {
        Self {
            fit,
            first_only: false,
            resizer: Resizer::new(),
            items: Vec::new(),
            tiles: Vec::new(),
            natural: None,
            pacer: Pacer::new(),
        }
    }

    async fn decode(&mut self, kind: ImageType, bytes: &[u8]) -> Result<()> {
        let cursor = Cursor::new(bytes);
        let still =
            |format| image::ImageReader::with_format(Cursor::new(bytes), format).into_decoder();
        match kind {
            ImageType::Jpeg => self.decode_still(still(image::ImageFormat::Jpeg)?),
            ImageType::Bmp => self.decode_still(still(image::ImageFormat::Bmp)?),
            ImageType::Tiff => self.decode_still(still(image::ImageFormat::Tiff)?),
            ImageType::Gif => {
                let decoder = GifDecoder::new(cursor)?;
                check_size(&decoder)?;
                self.collect(decoder).await
            }
            ImageType::Webp => {
                let mut decoder = WebPDecoder::new(cursor)?;
                if decoder.has_animation() {
                    check_size(&decoder)?;
                    let _ = decoder.set_background_color(Rgba([0; 4]));
                    self.collect(decoder).await
                } else {
                    self.check_preview(&decoder)?;
                    self.decode_still(decoder)
                }
            }
            ImageType::Png => {
                let decoder = PngDecoder::new(cursor)?;
                if decoder.is_apng()? {
                    check_size(&decoder)?;
                    self.collect(decoder.apng()?).await
                } else {
                    self.check_preview(&decoder)?;
                    self.decode_still(decoder)
                }
            }
            ImageType::Heif(imagesize::Compression::Av1) => self.avif(bytes).await,
            _ => anyhow::bail!("Unsupported image"),
        }
    }

    /// Previews decode unasked, and formats that pack well can hide a huge
    /// picture in a small file.
    fn check_preview(&self, decoder: &impl ImageDecoder) -> Result<()> {
        match self.fit {
            Fit::Cover(_) => check_size(decoder),
            _ => Ok(()),
        }
    }

    fn decode_still(&mut self, mut decoder: impl ImageDecoder) -> Result<()> {
        let most = match self.fit {
            Fit::Tiles(_) => MAX_DETAIL_PIXELS,
            _ => MAX_STILL_PIXELS,
        };
        check_pixels(&decoder, most)?;
        let orientation = decoder.orientation()?;
        let mut image = DynamicImage::from_decoder(decoder)?;
        image.apply_orientation(orientation);
        self.still(image)
    }

    fn still(&mut self, image: DynamicImage) -> Result<()> {
        self.natural = Some((image.width(), image.height()));
        if let Fit::Tiles(side) = self.fit {
            self.tiles = tiles(&image, side);
            return Ok(());
        }
        let frame = Frame::new(image.into_rgba8());
        let size = self.size(&frame);
        self.push(frame, size)
    }

    fn push(&mut self, frame: Frame, size: (u32, u32)) -> Result<()> {
        self.items.push(if frame.buffer().dimensions() == size {
            frame
        } else {
            filtered(&mut self.resizer, &frame, size)?
        });
        Ok(())
    }

    // Let GPUI enlarge small originals. Otherwise filter the same centered
    // crop that ObjectFit::Cover would show, directly to device pixels, or
    // the whole picture to the largest size allowed.
    fn size(&self, frame: &Frame) -> (u32, u32) {
        let (w, h) = frame.buffer().dimensions();
        match self.fit {
            Fit::Cover(target) if w < target.0 || h < target.1 => (w, h),
            Fit::Cover(target) => target,
            Fit::Within(max) => within((w, h), max),
            Fit::Tiles(_) => (w, h),
        }
    }

    async fn collect<'a>(&mut self, decoder: impl AnimationDecoder<'a>) -> Result<()> {
        for frame in decoder.into_frames() {
            if !self.append(frame?)? {
                break;
            }
            self.pacer.breathe().await;
        }
        Ok(())
    }

    /// Scale composited canvases, never individual frame patches. When a long
    /// animation fills the budget, halve the resolution and keep its timing.
    fn append(&mut self, frame: Frame) -> Result<bool> {
        if let Fit::Tiles(_) = self.fit {
            return Ok(false);
        }
        if self.items.len() >= MAX_FRAMES {
            self.items.truncate(1);
            return Ok(false);
        }
        let size = if let Some(first) = self.items.first() {
            let (w, h) = first.buffer().dimensions();
            if (self.items.len() + 1) * first.buffer().len() > FRAME_BUDGET {
                let smaller = ((w / 2).max(1), (h / 2).max(1));
                for old in &mut self.items {
                    *old = filtered(&mut self.resizer, old, smaller)?;
                }
                smaller
            } else {
                (w, h)
            }
        } else if let Fit::Cover(_) = self.fit {
            within(self.size(&frame), 480)
        } else {
            self.size(&frame)
        };
        self.push(frame, size)?;
        Ok(!self.first_only)
    }

    async fn avif(&mut self, bytes: &[u8]) -> Result<()> {
        use avif_rust::{
            NativeDecodeLimits, StrictAvifSequenceDecoder, decode_frame_bytes_strict_with_limits,
        };
        let limits = NativeDecodeLimits::new(
            bytes.len(),
            16384,
            16384,
            MAX_PIXELS as usize,
            FRAME_BUDGET,
            8 << 20,
            4 << 20,
            4096,
            4096,
            1024,
            8,
            MAX_FRAMES,
        )
        .with_max_live_allocation_bytes(256 << 20)?;
        let rgba = |frame: &avif_rust::DecodedFrame| -> Result<RgbaImage> {
            let image = frame.to_rgba8()?;
            RgbaImage::from_raw(
                image.width.try_into()?,
                image.height.try_into()?,
                image.rgba,
            )
            .context("Invalid AVIF frame")
        };
        if let Ok(mut sequence) = StrictAvifSequenceDecoder::new(bytes, limits) {
            while let Some(frame) = sequence.prepare_next_frame()? {
                let delay = Delay::from_numer_denom_ms(frame.timing().duration_ms.try_into()?, 1);
                let pixels = rgba(frame.frame().context("Missing AVIF frame")?)?;
                if !self.append(Frame::from_parts(pixels, 0, 0, delay))? {
                    break;
                }
                frame.commit()?;
                self.pacer.breathe().await;
            }
        } else {
            let image = decode_frame_bytes_strict_with_limits(bytes, &limits)?;
            self.still(rgba(image.frame())?.into())?;
        }
        Ok(())
    }
}

/// Cuts a picture into tiles, in BGRA.
fn tiles(image: &DynamicImage, side: u32) -> Vec<Tile> {
    let (width, height) = (image.width(), image.height());
    let spans = |length: u32| {
        (0..length.div_ceil(side)).map(move |n| {
            let start = (n * side).saturating_sub(1);
            (start, ((n + 1) * side + 1).min(length) - start)
        })
    };
    spans(height)
        .flat_map(|(y, h)| spans(width).map(move |(x, w)| (x, y, w, h)))
        .map(|(x, y, w, h)| {
            let mut pixels = image.crop_imm(x, y, w, h).into_rgba8();
            for pixel in pixels.pixels_mut() {
                pixel.0.swap(0, 2);
            }
            Tile {
                x,
                y,
                frame: Frame::new(pixels),
            }
        })
        .collect()
}

/// `size` scaled down, keeping its shape, until it is no larger than `max`
/// either way.
fn within((w, h): (u32, u32), max: u32) -> (u32, u32) {
    let edge = w.max(h);
    if edge <= max {
        return (w, h);
    }
    let fit = |side: u32| ((u64::from(side) * u64::from(max) / u64::from(edge)) as u32).max(1);
    (fit(w), fit(h))
}

// The atlas has no mipmaps. A single bilinear lookup skips fine detail when
// shrinking, so use alpha-aware Lanczos filtering before uploading each frame.
fn filtered(resizer: &mut Resizer, frame: &Frame, (w, h): (u32, u32)) -> Result<Frame> {
    let mut pixels = RgbaImage::new(w, h);
    let options = ResizeOptions::new().fit_into_destination(None);
    resizer.resize(frame.buffer(), &mut pixels, &options)?;
    Ok(Frame::from_parts(pixels, 0, 0, frame.delay()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(bytes: &[u8], target: (u32, u32)) -> Vec<Frame> {
        decode_now(imagesize::image_type(bytes).unwrap(), bytes, target).unwrap()
    }

    #[test]
    fn profile_pictures_are_square_pngs_in_rgba() {
        // Red in the middle, blue at the sides that the crop cuts.
        let wide = RgbaImage::from_fn(300, 100, |x, _| {
            if (100..200).contains(&x) {
                Rgba([255, 0, 0, 255])
            } else {
                Rgba([0, 0, 255, 255])
            }
        });
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(wide)
            .to_rgb8()
            .write_to(&mut bytes, image::ImageFormat::Jpeg)
            .unwrap();
        let png = decode_now_png(&bytes.into_inner());
        let out = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .unwrap()
            .to_rgba8();
        assert_eq!(out.dimensions(), (64, 64));
        let pixel = out.get_pixel(32, 32).0;
        assert!(pixel[0] > 200 && pixel[2] < 60, "{pixel:?}");
    }

    #[test]
    fn notification_pictures_are_round_and_still() {
        let wide = RgbaImage::from_pixel(300, 100, Rgba([255, 0, 0, 255]));
        for (size, side) in [(64, 64), (192, 100)] {
            let round = round_png_now(&png(wide.clone()).unwrap(), size).unwrap();
            let (width, height, pixels) = png_pixels(&round).unwrap();
            assert_eq!((width, height), (side, side));
            let pixel = |x: u32, y: u32| &pixels[((y * side + x) * 4) as usize..][..4];
            assert_eq!(pixel(side / 2, side / 2), [255, 0, 0, 255]);
            assert_eq!(pixel(side / 2, 1), [255, 0, 0, 255]);
            assert_eq!(pixel(0, 0)[3], 0);
            assert_eq!(pixel(side - 1, side - 1)[3], 0);
        }
        for bytes in [
            &include_bytes!("../tests/images/two.gif")[..],
            include_bytes!("../tests/images/two.webp"),
            include_bytes!("../tests/images/two.png"),
            include_bytes!("../tests/images/two.avif"),
        ] {
            let round = round_png_now(bytes, 192).unwrap();
            assert_eq!(png_pixels(&round).unwrap().0, 16);
        }
        assert!(round_png_now(b"no picture", 64).is_err());
    }

    fn decode_now_png(bytes: &[u8]) -> Vec<u8> {
        use std::task::{Context, Poll, Waker};
        let mut future = std::pin::pin!(avatar_png(bytes, 64));
        match future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(result) => result.unwrap(),
            Poll::Pending => unreachable!(),
        }
    }

    #[test]
    fn fine_stripes_average_to_gray_in_still_previews() {
        // A point or bilinear sample at 5:1 would alternate black and white.
        let stripes = image::RgbImage::from_fn(200, 200, |x, _| {
            image::Rgb([if x % 2 == 0 { 0 } else { 255 }; 3])
        });
        for format in [
            image::ImageFormat::Png,
            image::ImageFormat::Jpeg,
            image::ImageFormat::Bmp,
            image::ImageFormat::Tiff,
            image::ImageFormat::WebP,
        ] {
            let mut bytes = Cursor::new(Vec::new());
            stripes.write_to(&mut bytes, format).unwrap();
            let frames = decode(&bytes.into_inner(), (40, 40));
            let image = frames[0].buffer();
            assert_eq!(image.dimensions(), (40, 40));
            for x in 3..37 {
                let pixel = image.get_pixel(x, 20).0;
                assert!(pixel[0].abs_diff(128) <= 4, "{format:?} {pixel:?}");
            }
        }
    }

    #[test]
    fn avatar_crop_is_centered_and_ignores_hidden_colors() {
        let wide = RgbaImage::from_fn(320, 160, |x, _| {
            if !(80..240).contains(&x) {
                Rgba([0, 255, 0, 255])
            } else if x % 2 == 0 {
                Rgba([255, 0, 0, 255])
            } else {
                Rgba([0, 0, 255, 0])
            }
        });
        let mut frames = Frames::new(Fit::Cover((40, 40)));
        frames.still(wide.into()).unwrap();
        let avatar = frames.items[0].buffer();
        assert_eq!(avatar.dimensions(), (40, 40));
        for x in 3..37 {
            let [r, g, b, a] = avatar.get_pixel(x, 20).0;
            assert!(r >= 250 && g == 0 && b == 0 && a.abs_diff(128) <= 2);
        }
        frames.still(RgbaImage::new(24, 16).into()).unwrap();
        assert_eq!(frames.items[1].buffer().dimensions(), (24, 16));
    }

    #[test]
    fn animations_keep_timing_and_come_out_in_bgra() {
        for bytes in [
            &include_bytes!("../tests/images/two.gif")[..],
            include_bytes!("../tests/images/two.webp"),
            include_bytes!("../tests/images/two.png"),
            include_bytes!("../tests/images/two.avif"),
        ] {
            let kind = imagesize::image_type(bytes).unwrap();
            let frames = decode(bytes, (8, 8));
            assert_eq!(frames.len(), 2, "{kind:?}");
            // A red frame, then a blue one.
            for (index, ms) in [100, 200].into_iter().enumerate() {
                let frame = &frames[index];
                assert_eq!(
                    std::time::Duration::from(frame.delay()).as_millis(),
                    ms,
                    "{kind:?}"
                );
                assert_eq!(frame.buffer().width(), 8);
                let pixel = frame.buffer().get_pixel(0, 0).0;
                assert!(
                    pixel[2 - 2 * index] > 230 && pixel[2 * index] < 25 && pixel[3] == 255,
                    "{kind:?} {pixel:?}"
                );
            }
        }
    }

    #[test]
    fn scaling_preserves_aspect_ratio_and_delay() {
        let delay = Delay::from_numer_denom_ms(50, 1);
        let mut frames = Frames::new(Fit::Cover((960, 320)));
        assert!(
            frames
                .append(Frame::from_parts(RgbaImage::new(960, 320), 0, 0, delay))
                .unwrap()
        );
        assert_eq!(frames.items[0].buffer().dimensions(), (480, 160));
        assert_eq!(frames.items[0].delay(), delay);
    }

    #[test]
    fn whole_pictures_come_with_halved_copies_down_to_the_smallest() {
        let photo = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            3000,
            1500,
            image::Rgb([200, 120, 40]),
        ));
        let mut bytes = Cursor::new(Vec::new());
        photo.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        let whole = decode_levels_now(ImageType::Png, bytes.get_ref(), 2048).unwrap();
        assert_eq!(whole.size, (3000, 1500));
        let levels = whole.levels;
        let sizes: Vec<_> = levels
            .iter()
            .map(|level| {
                assert_eq!(level.len(), 1);
                level[0].buffer().dimensions()
            })
            .collect();
        assert_eq!(sizes, [(2048, 1024), (1024, 512), (512, 256)]);
        // In BGRA, the copies too.
        assert_eq!(levels[2][0].buffer().get_pixel(0, 0).0, [40, 120, 200, 255]);
    }

    #[test]
    fn whole_pictures_turn_as_their_file_says() {
        // A 4 × 2 picture stored on its side: EXIF orientation 6 turns it
        // a quarter clockwise, to 2 × 4.
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode_image(&image::RgbImage::new(4, 2))
            .unwrap();
        let exif = [
            b"Exif\0\0".as_slice(),
            b"MM\0\x2a\0\0\0\x08",
            b"\0\x01",
            b"\x01\x12\0\x03\0\0\0\x01\0\x06\0\0",
            b"\0\0\0\0",
        ]
        .concat();
        let len = u16::try_from(exif.len() + 2).unwrap().to_be_bytes();
        let turned = [&jpeg[..2], &[0xFF, 0xE1], &len, &exif, &jpeg[2..]].concat();
        let whole = decode_levels_now(ImageType::Jpeg, &turned, 4096).unwrap();
        assert_eq!((whole.size, whole.levels.len()), ((2, 4), 1));
        assert_eq!(whole.levels[0][0].buffer().dimensions(), (2, 4));
        let tiles = decode_tiles_now(ImageType::Jpeg, &turned, 4096).unwrap();
        assert_eq!(tiles.len(), 1);
        assert_eq!(tiles[0].frame.buffer().dimensions(), (2, 4));
    }

    #[test]
    fn tiles_hold_all_of_a_picture_and_a_pixel_of_what_is_beside_them() {
        let picture = RgbaImage::from_fn(25, 10, |x, y| Rgba([x as u8, y as u8, 7, 255]));
        let mut bytes = Cursor::new(Vec::new());
        picture
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        let tiles = decode_tiles_now(ImageType::Png, bytes.get_ref(), 10).unwrap();
        let places: Vec<_> = tiles
            .iter()
            .map(|t| (t.x, t.y, t.frame.buffer().dimensions()))
            .collect();
        assert_eq!(
            places,
            [(0, 0, (11, 10)), (9, 0, (12, 10)), (19, 0, (6, 10))]
        );
        for tile in &tiles {
            for (x, y, pixel) in tile.frame.buffer().enumerate_pixels() {
                assert_eq!(pixel.0, [7, (y + tile.y) as u8, (x + tile.x) as u8, 255]);
            }
        }
        // An animation shows as it is.
        let gif = include_bytes!("../tests/images/two.gif");
        assert!(decode_tiles_now(ImageType::Gif, gif, 10).is_err());
    }

    #[test]
    fn animations_come_whole_without_copies() {
        let bytes = include_bytes!("../tests/images/two.gif");
        let levels = decode_levels_now(ImageType::Gif, bytes, 4096)
            .unwrap()
            .levels;
        assert_eq!(levels.len(), 1);
        assert_eq!(levels[0].len(), 2);
        assert_eq!(levels[0][0].buffer().dimensions(), (16, 16));
    }

    #[test]
    fn still_avif() {
        let bytes = include_bytes!("../tests/images/still.avif");
        assert_eq!(decode(bytes, (32, 32)).len(), 1);
    }
}

#[cfg(test)]
mod thumbnail_tests {
    use super::*;

    fn encoded(image: DynamicImage, format: image::ImageFormat) -> Vec<u8> {
        let mut bytes = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut bytes), format)
            .unwrap();
        bytes
    }

    #[test]
    fn large_pictures_get_a_smaller_copy_of_the_same_shape() {
        let photo = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            1600,
            1000,
            image::Rgb([200, 120, 40]),
        ));
        let thumb = thumbnail(&encoded(photo, image::ImageFormat::Jpeg), 800)
            .unwrap()
            .unwrap();
        assert_eq!((thumb.width, thumb.height), (800, 500));
        assert_eq!(thumb.mime, "image/jpeg");
        assert_eq!(
            imagesize::blob_size(&thumb.data).unwrap(),
            imagesize::ImageSize {
                width: 800,
                height: 500
            }
        );
    }

    #[test]
    fn see_through_pictures_stay_png_and_small_ones_need_none() {
        let clear = DynamicImage::ImageRgba8(RgbaImage::from_pixel(900, 1800, Rgba([0, 0, 0, 0])));
        let thumb = thumbnail(&encoded(clear, image::ImageFormat::Png), 800)
            .unwrap()
            .unwrap();
        assert_eq!(
            (thumb.width, thumb.height, thumb.mime),
            (400, 800, "image/png")
        );
        let small = DynamicImage::ImageRgba8(RgbaImage::new(640, 480));
        assert!(
            thumbnail(&encoded(small, image::ImageFormat::Png), 800)
                .unwrap()
                .is_none()
        );
    }
}
