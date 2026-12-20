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

use std::io::Cursor;

use anyhow::{Context as _, Result, ensure};
use fast_image_resize::{ResizeOptions, Resizer};
use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
use image::{AnimationDecoder, Delay, DynamicImage, Frame, ImageDecoder, Rgba, RgbaImage};
use imagesize::ImageType;

const MAX_PIXELS: u32 = 16 * 1024 * 1024;
const MAX_FRAMES: usize = 1024;
const FRAME_BUDGET: usize = 64 * 1024 * 1024;

/// Decodes a picture to be shown at `target` device pixels, cropped like
/// GPUI's `ObjectFit::Cover`. Frames come out in BGRA, the channel order of
/// GPUI's textures, ready for `RenderImage::new`.
pub async fn decode(kind: ImageType, bytes: &[u8], target: (u32, u32)) -> Result<Vec<Frame>> {
    let mut frames = Frames::new(target);
    frames.decode(kind, bytes).await?;
    let mut frames = frames.items;
    ensure!(!frames.is_empty(), "No image frames");
    let mut pacer = Pacer::new();
    for frame in &mut frames {
        for pixel in frame.buffer_mut().pixels_mut() {
            pixel.0.swap(0, 2);
        }
        pacer.breathe().await;
    }
    Ok(frames)
}

/// A profile picture from an image file's content: its first frame, cut to
/// the middle square and scaled to `size` pixels, as PNG.
pub async fn avatar_png(bytes: &[u8], size: u32) -> Result<Vec<u8>> {
    let kind = imagesize::image_type(bytes).context("Not a picture Anemo can read")?;
    // Outside the browser in one go, so the future holds no decoder (which
    // is not `Send`) across an await.
    #[cfg(not(target_family = "wasm"))]
    let frames = decode_now(kind, bytes, (size, size))?;
    #[cfg(target_family = "wasm")]
    let frames = decode(kind, bytes, (size, size)).await?;
    let frame = frames.into_iter().next().context("No image frames")?;
    let mut image = frame.into_buffer();
    // Back from GPUI's BGRA.
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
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
    let size = imagesize::blob_size(bytes).context("Not a picture Anemo can read")?;
    let (width, height) = (size.width as u64, size.height as u64);
    ensure!(
        width.saturating_mul(height) <= u64::from(MAX_PIXELS),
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
    use std::task::{Context, Poll, Waker};
    let mut future = std::pin::pin!(decode(kind, bytes, target));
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
    let (w, h) = decoder.dimensions();
    ensure!(w.saturating_mul(h) <= MAX_PIXELS, "Image too large");
    Ok(())
}

struct Frames {
    target: (u32, u32),
    resizer: Resizer,
    items: Vec<Frame>,
    pacer: Pacer,
}

impl Frames {
    fn new(target: (u32, u32)) -> Self {
        Self {
            target,
            resizer: Resizer::new(),
            items: Vec::new(),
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
                check_size(&decoder)?;
                if decoder.has_animation() {
                    let _ = decoder.set_background_color(Rgba([0; 4]));
                    self.collect(decoder).await
                } else {
                    self.decode_still(decoder)
                }
            }
            ImageType::Png => {
                let decoder = PngDecoder::new(cursor)?;
                check_size(&decoder)?;
                if decoder.is_apng()? {
                    self.collect(decoder.apng()?).await
                } else {
                    self.decode_still(decoder)
                }
            }
            ImageType::Heif(imagesize::Compression::Av1) => self.avif(bytes).await,
            _ => anyhow::bail!("Unsupported image"),
        }
    }

    fn decode_still(&mut self, mut decoder: impl ImageDecoder) -> Result<()> {
        let orientation = decoder.orientation()?;
        let mut image = DynamicImage::from_decoder(decoder)?;
        image.apply_orientation(orientation);
        self.still(image.into_rgba8())
    }

    fn still(&mut self, pixels: RgbaImage) -> Result<()> {
        let frame = Frame::new(pixels);
        let size = self.cover_size(&frame);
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
    // crop that ObjectFit::Cover would show, directly to device pixels.
    fn cover_size(&self, frame: &Frame) -> (u32, u32) {
        let (w, h) = frame.buffer().dimensions();
        if w < self.target.0 || h < self.target.1 {
            (w, h)
        } else {
            self.target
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
        } else {
            let (w, h) = self.cover_size(&frame);
            let edge = w.max(h).max(480);
            let fit = |side: u32| ((u64::from(side) * 480 / u64::from(edge)) as u32).max(1);
            (fit(w), fit(h))
        };
        self.push(frame, size)?;
        Ok(true)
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
            self.still(rgba(image.frame())?)?;
        }
        Ok(())
    }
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
        let mut frames = Frames::new((40, 40));
        frames.still(wide).unwrap();
        let avatar = frames.items[0].buffer();
        assert_eq!(avatar.dimensions(), (40, 40));
        for x in 3..37 {
            let [r, g, b, a] = avatar.get_pixel(x, 20).0;
            assert!(r >= 250 && g == 0 && b == 0 && a.abs_diff(128) <= 2);
        }
        frames.still(RgbaImage::new(24, 16)).unwrap();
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
        let mut frames = Frames::new((960, 320));
        assert!(
            frames
                .append(Frame::from_parts(RgbaImage::new(960, 320), 0, 0, delay))
                .unwrap()
        );
        assert_eq!(frames.items[0].buffer().dimensions(), (480, 160));
        assert_eq!(frames.items[0].delay(), delay);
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
