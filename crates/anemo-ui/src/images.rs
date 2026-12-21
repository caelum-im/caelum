//! Avatars and inline pictures. GPUI advances the frames of a RenderImage
//! while its window is active and respects the system's reduced-motion setting.
//! The pixels come from anemo-image.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use crate::zoom::px;
use gpui::{ImageCacheError, ImageSource, RenderImage, Styled as _, StyledImage as _};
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

    /// The kind of picture and its encoded bytes.
    pub fn data(&self) -> (ImageType, Arc<Vec<u8>>) {
        (self.kind, self.bytes.clone())
    }

    pub fn cover(self, width: f32, height: f32) -> gpui::Img {
        gpui::img(self.source(width, height))
            .w(px(width))
            .h(px(height))
            .object_fit(gpui::ObjectFit::Cover)
    }

    /// The whole picture, as large as fits `width` × `height`.
    pub fn contain(self, width: f32, height: f32) -> gpui::Img {
        gpui::img(self.source(width, height))
            .w(px(width))
            .h(px(height))
            .object_fit(gpui::ObjectFit::Contain)
    }

    /// Scope decoded frames to the visible element. Include the physical size
    /// so moving a window between screens picks up the new pixel density.
    fn source(self, width: f32, height: f32) -> ImageSource {
        let Self { kind, bytes, hash } = self;
        ImageSource::from(move |window: &mut gpui::Window, cx: &mut gpui::App| {
            let scale = window.scale_factor() * crate::zoom::factor();
            let pixels = |side: f32| ((side * scale).round() as u32).max(1);
            let target = (pixels(width), pixels(height));
            let mut key = DefaultHasher::new();
            (hash, target).hash(&mut key);
            let key = ("picture", key.finish());
            let state =
                window.use_keyed_state(key, cx, |_, cx: &mut gpui::Context<Option<Loaded>>| {
                    let bytes = bytes.clone();
                    #[cfg(not(target_family = "wasm"))]
                    let frames = cx
                        .background_executor()
                        .spawn(async move { anemo_image::decode_now(kind, &bytes, target) });
                    // The browser build's only thread decodes, in slices.
                    #[cfg(target_family = "wasm")]
                    let frames = async move { anemo_image::decode(kind, &bytes, target).await };
                    cx.spawn(async move |state, cx| {
                        let result = frames
                            .await
                            .map(|frames| Arc::new(RenderImage::new(frames)))
                            .map_err(ImageCacheError::from);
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
        let bytes = include_bytes!("../../anemo-image/tests/images/two.png");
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
    fn animated_previews_read_their_size() {
        for name in ["two.gif", "two.webp", "two.png", "two.avif"] {
            let path = format!(
                "{}/../anemo-image/tests/images/{name}",
                env!("CARGO_MANIFEST_DIR")
            );
            let bytes = std::fs::read(path).unwrap();
            assert!(
                matches!(
                    Preview::decode(Arc::new(bytes)),
                    Preview::Ready { size: (16, 16), .. }
                ),
                "{name}"
            );
        }
    }
}
