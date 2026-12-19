//! Avatars and inline pictures. GPUI advances the frames of a RenderImage
//! while its window is active and respects the system's reduced-motion setting.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Cursor;
use std::sync::Arc;

use anyhow::{Context as _, Result, ensure};
use fast_image_resize::{ResizeOptions, Resizer};
use gpui::{ImageCacheError, ImageSource, RenderImage, Styled as _, StyledImage as _, px};
use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
use image::{AnimationDecoder, Delay, DynamicImage, Frame, ImageDecoder, Rgba, RgbaImage};
use imagesize::ImageType;

type Loaded = Result<Arc<RenderImage>, ImageCacheError>;

/// Keep the encoded picture so the same avatar can be shown at different sizes.
#[derive(Clone)]
pub struct Picture {
    kind: ImageType,
    bytes: Arc<Vec<u8>>,
    hash: u64,
}

impl Picture {
    pub fn new(kind: ImageType, bytes: Arc<Vec<u8>>) -> Self {
        let mut hash = DefaultHasher::new();
        bytes.hash(&mut hash);
        Self {
            kind,
            bytes,
            hash: hash.finish(),
        }
    }

    pub fn cover(self, width: f32, height: f32) -> gpui::Img {
        gpui::img(self.source(width, height))
            .w(px(width))
            .h(px(height))
            .object_fit(gpui::ObjectFit::Cover)
    }

    /// Scope decoded frames to the visible element. Include the physical size
    /// so moving a window between screens picks up the new pixel density.
    fn source(self, width: f32, height: f32) -> ImageSource {
        let Self { kind, bytes, hash } = self;
        ImageSource::from(move |window: &mut gpui::Window, cx: &mut gpui::App| {
            let pixels = |side: f32| ((side * window.scale_factor()).round() as u32).max(1);
            let target = (pixels(width), pixels(height));
            let mut key = DefaultHasher::new();
            (hash, target).hash(&mut key);
            let key = ("picture", key.finish());
            let state =
                window.use_keyed_state(key, cx, |_, cx: &mut gpui::Context<Option<Loaded>>| {
                    let bytes = bytes.clone();
                    let task = cx.background_executor().spawn(async move {
                        decode(kind, &bytes, target)
                            .map(Arc::new)
                            .map_err(ImageCacheError::from)
                    });
                    cx.spawn(async move |state, cx| {
                        let result = task.await;
                        let _ = state.update(cx, |slot, cx| {
                            *slot = Some(result);
                            cx.notify();
                        });
                    })
                    .detach();
                    cx.on_release(|slot, cx| {
                        if let Some(Ok(image)) = slot.take() {
                            cx.drop_image(image, None);
                        }
                    })
                    .detach();
                    None
                });
            state.read(cx).clone()
        })
    }
}

const MAX_PIXELS: u32 = 16 * 1024 * 1024;
const MAX_FRAMES: usize = 1024;
const FRAME_BUDGET: usize = 64 * 1024 * 1024;

fn decode(kind: ImageType, bytes: &[u8], target: (u32, u32)) -> Result<RenderImage> {
    let cursor = Cursor::new(bytes);
    let still = |format| image::ImageReader::with_format(Cursor::new(bytes), format).into_decoder();
    let mut frames = Frames::new(target);
    match kind {
        ImageType::Jpeg => frames.decode_still(still(image::ImageFormat::Jpeg)?)?,
        ImageType::Bmp => frames.decode_still(still(image::ImageFormat::Bmp)?)?,
        ImageType::Tiff => frames.decode_still(still(image::ImageFormat::Tiff)?)?,
        ImageType::Gif => {
            let decoder = GifDecoder::new(cursor)?;
            check_size(&decoder)?;
            frames.collect(decoder)?;
        }
        ImageType::Webp => {
            let mut decoder = WebPDecoder::new(cursor)?;
            check_size(&decoder)?;
            if decoder.has_animation() {
                let _ = decoder.set_background_color(Rgba([0; 4]));
                frames.collect(decoder)?;
            } else {
                frames.decode_still(decoder)?;
            }
        }
        ImageType::Png => {
            let decoder = PngDecoder::new(cursor)?;
            check_size(&decoder)?;
            if decoder.is_apng()? {
                frames.collect(decoder.apng()?)?;
            } else {
                frames.decode_still(decoder)?;
            }
        }
        ImageType::Heif(imagesize::Compression::Av1) => avif(bytes, &mut frames)?,
        _ => anyhow::bail!("Unsupported image"),
    }
    let mut frames = frames.items;
    ensure!(!frames.is_empty(), "No image frames");
    for frame in &mut frames {
        // GPUI textures use BGRA.
        for pixel in frame.buffer_mut().pixels_mut() {
            pixel.0.swap(0, 2);
        }
    }
    Ok(RenderImage::new(frames))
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
}

impl Frames {
    fn new(target: (u32, u32)) -> Self {
        Self {
            target,
            resizer: Resizer::new(),
            items: Vec::new(),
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

    fn collect<'a>(&mut self, decoder: impl AnimationDecoder<'a>) -> Result<()> {
        for frame in decoder.into_frames() {
            if !self.append(frame?)? {
                break;
            }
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
}

// The atlas has no mipmaps. A single bilinear lookup skips fine detail when
// shrinking, so use alpha-aware Lanczos filtering before uploading each frame.
fn filtered(resizer: &mut Resizer, frame: &Frame, (w, h): (u32, u32)) -> Result<Frame> {
    let mut pixels = RgbaImage::new(w, h);
    let options = ResizeOptions::new().fit_into_destination(None);
    resizer.resize(frame.buffer(), &mut pixels, &options)?;
    Ok(Frame::from_parts(pixels, 0, 0, frame.delay()))
}

fn avif(bytes: &[u8], frames: &mut Frames) -> Result<()> {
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
            if !frames.append(Frame::from_parts(pixels, 0, 0, delay))? {
                break;
            }
            frame.commit()?;
        }
    } else {
        let image = decode_frame_bytes_strict_with_limits(bytes, &limits)?;
        frames.still(rgba(image.frame())?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Preview;

    #[gpui::test]
    fn visible_image_advances_and_releases_frames(cx: &mut gpui::TestAppContext) {
        use gpui::{Context, InteractiveElement as _, IntoElement, Render, Window, img};
        use std::{cell::RefCell, rc::Rc};

        struct View(Option<ImageSource>);
        impl Render for View {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                match &self.0 {
                    Some(source) => img(source.clone()).id("attachment").into_any_element(),
                    None => gpui::div().into_any_element(),
                }
            }
        }
        let bytes = include_bytes!("../tests/images/two.png");
        let ImageSource::Custom(load) =
            Picture::new(ImageType::Png, Arc::new(bytes.to_vec())).source(6., 6.)
        else {
            unreachable!()
        };
        let loaded = Rc::new(RefCell::new(None));
        let capture = loaded.clone();
        let picture = ImageSource::from(move |window: &mut Window, cx: &mut gpui::App| {
            let result = load(window, cx)?;
            capture.replace(Some(result.as_ref().unwrap().clone()));
            Some(result)
        });
        let (view, cx) = cx.add_window_view(|_, _| View(Some(picture)));
        cx.update(|window, _| window.activate_window());
        cx.simulate_scale_factor_change(1.);
        cx.run_until_parked();
        let first = loaded.take().expect("image decoded");
        assert_eq!(first.size(0).width.0, 6);
        cx.simulate_scale_factor_change(2.);
        cx.run_until_parked();
        let frames = loaded.take().expect("image decoded at new scale");
        assert_eq!(frames.size(0).width.0, 12);
        assert_eq!(frames.frame_count(), 2);
        std::thread::sleep(std::time::Duration::from_millis(110));
        cx.update(|window, cx| assert!(window.simulate_next_frame(cx) > 0));
        cx.run_until_parked();
        cx.update(|window, _| assert!(window.has_image_atlas_entry(&frames)));
        view.update(cx, |view, cx| {
            view.0 = None;
            cx.notify();
        });
        cx.run_until_parked();
        // GPUI releases entities dropped during a test draw on the next update.
        cx.update(|_, _| {});
        cx.update(|window, _| assert!(!window.has_image_atlas_entry(&frames)));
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
            let bytes = bytes.into_inner();
            let kind = imagesize::image_type(&bytes).unwrap();
            let image = decode(kind, &bytes, (40, 40)).unwrap();
            let (pixels, _) = image.as_bytes(0).unwrap().as_chunks::<4>();
            assert_eq!(pixels.len(), 40 * 40);
            for pixel in &pixels[20 * 40 + 3..20 * 40 + 37] {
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
    fn animated_previews_keep_timing_and_colors() {
        for bytes in [
            &include_bytes!("../tests/images/two.gif")[..],
            include_bytes!("../tests/images/two.webp"),
            include_bytes!("../tests/images/two.png"),
            include_bytes!("../tests/images/two.avif"),
        ] {
            let kind = imagesize::image_type(bytes).unwrap();
            assert!(
                matches!(
                    Preview::decode(Arc::new(bytes.to_vec())),
                    Preview::Ready { size: (16, 16), .. }
                ),
                "{kind:?}"
            );
            let image = decode(kind, bytes, (8, 8)).unwrap();
            assert_eq!(image.frame_count(), 2, "{kind:?}");
            for (index, ms) in [100, 200].into_iter().enumerate() {
                assert_eq!(
                    std::time::Duration::from(image.delay(index)).as_millis(),
                    ms,
                    "{kind:?}"
                );
                assert_eq!(image.size(index).width.0, 8);
                let pixel = &image.as_bytes(index).unwrap()[..4];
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
        let image = decode(imagesize::image_type(bytes).unwrap(), bytes, (32, 32)).unwrap();
        assert_eq!(image.frame_count(), 1);
    }
}
