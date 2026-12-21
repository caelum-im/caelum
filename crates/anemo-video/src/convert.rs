//! From a decoded picture to one to draw: in BGRA, no larger than it
//! shows, and turned upright.

use anyhow::{Result, ensure};
use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use yuv::{YuvPlanarImage, YuvRange, YuvStandardMatrix};

use crate::VideoFrame;
use crate::decode::{Chroma, Picture};
use crate::media::{Color, Rotation};

/// Shrinking by less than this is left to the GPU.
const WORTH_SHRINKING: f64 = 1.25;

#[derive(Default)]
pub struct Converter {
    resizer: Resizer,
    /// The picture in its own size, before it shrinks or turns.
    whole: Vec<u8>,
    shrunk: Vec<u8>,
}

impl Converter {
    /// `picture` as large as fits in `fit`, but not larger than it is.
    pub fn convert(
        &mut self,
        picture: &Picture,
        color: Color,
        rotation: Rotation,
        fit: (u32, u32),
    ) -> Result<VideoFrame> {
        let (w, h) = (picture.width, picture.height);
        let size = shrunk((w, h), rotation.turned(fit));
        let turns = rotation != Rotation::None;
        let shrinks = size != (w, h);
        // Straight into what is handed out, where nothing comes after.
        let mut last = Vec::new();
        let whole = if turns || shrinks {
            &mut self.whole
        } else {
            &mut last
        };
        whole.resize(w as usize * h as usize * 4, 0);
        to_bgra(picture, color, whole)?;
        if shrinks {
            let out = if turns { &mut self.shrunk } else { &mut last };
            out.resize(size.0 as usize * size.1 as usize * 4, 0);
            let from = ImageRef::new(w, h, &self.whole, PixelType::U8x4)?;
            let mut to = Image::from_slice_u8(size.0, size.1, out, PixelType::U8x4)?;
            let options = ResizeOptions::new()
                .resize_alg(ResizeAlg::Convolution(FilterType::Bilinear))
                .use_alpha(false);
            self.resizer.resize(&from, &mut to, &options)?;
        }
        if turns {
            let from = if shrinks { &self.shrunk } else { &self.whole };
            last = turn(from, size, rotation);
        }
        let (width, height) = rotation.turned(size);
        Ok(VideoFrame {
            width,
            height,
            bgra: last,
        })
    }
}

/// The size of a picture of `size` that shows in `fit`.
fn shrunk((w, h): (u32, u32), fit: (u32, u32)) -> (u32, u32) {
    let by = (f64::from(w) / f64::from(fit.0.max(1))).max(f64::from(h) / f64::from(fit.1.max(1)));
    if by < WORTH_SHRINKING {
        return (w, h);
    }
    let side = |side: u32| ((f64::from(side) / by).round() as u32).max(1);
    (side(w), side(h))
}

fn to_bgra(picture: &Picture, color: Color, out: &mut [u8]) -> Result<()> {
    let (w, h) = (picture.width as usize, picture.height as usize);
    let (color_width, color_height) = match picture.chroma {
        Chroma::Quarter => (w.div_ceil(2), h.div_ceil(2)),
        Chroma::Half => (w.div_ceil(2), h),
        Chroma::Full => (w, h),
    };
    // The converter panics on planes that are too small.
    let holds = |plane: usize, w: usize, h: usize| {
        let stride = picture.strides[plane];
        w > 0 && h > 0 && stride >= w && picture.planes[plane].len() >= stride * h
    };
    ensure!(
        holds(0, w, h)
            && holds(1, color_width, color_height)
            && holds(2, color_width, color_height),
        "a picture smaller than it says"
    );
    let image = YuvPlanarImage {
        y_plane: &picture.planes[0],
        y_stride: picture.strides[0] as u32,
        u_plane: &picture.planes[1],
        u_stride: picture.strides[1] as u32,
        v_plane: &picture.planes[2],
        v_stride: picture.strides[2] as u32,
        width: picture.width,
        height: picture.height,
    };
    let range = if color.full_range == Some(true) {
        YuvRange::Full
    } else {
        YuvRange::Limited
    };
    let matrix = match color.matrix {
        Some(1) => YuvStandardMatrix::Bt709,
        Some(5 | 6) => YuvStandardMatrix::Bt601,
        Some(9) => YuvStandardMatrix::Bt2020,
        // Those that do not say: HD video has HD's colors.
        _ if w.max(h) >= 1280 || w.min(h) >= 720 => YuvStandardMatrix::Bt709,
        _ => YuvStandardMatrix::Bt601,
    };
    let convert = match picture.chroma {
        Chroma::Quarter => yuv::yuv420_to_bgra,
        Chroma::Half => yuv::yuv422_to_bgra,
        Chroma::Full => yuv::yuv444_to_bgra,
    };
    convert(&image, out, picture.width * 4, range, matrix)?;
    Ok(())
}

/// Turns the pixels of a picture of `size`.
fn turn(pixels: &[u8], (w, h): (u32, u32), rotation: Rotation) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let (pixels, _) = pixels.as_chunks::<4>();
    let mut out = vec![0; w * h * 4];
    let (to, _) = out.as_chunks_mut::<4>();
    match rotation {
        Rotation::None => to.copy_from_slice(pixels),
        Rotation::Half => {
            for (to, from) in to.iter_mut().zip(pixels.iter().rev()) {
                *to = *from;
            }
        }
        // Row by row of the result, each a column of the picture.
        Rotation::Quarter | Rotation::ThreeQuarters => {
            for (row, line) in to.chunks_exact_mut(h).enumerate() {
                for (column, to) in line.iter_mut().enumerate() {
                    let (x, y) = if rotation == Rotation::Quarter {
                        (row, h - 1 - column)
                    } else {
                        (w - 1 - row, column)
                    };
                    *to = pixels[y * w + x];
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_shrink_to_fit_but_never_grow() {
        assert_eq!(shrunk((1920, 1080), (960, 960)), (960, 540));
        assert_eq!(shrunk((640, 360), (1920, 1080)), (640, 360));
        // By a little: not worth it.
        assert_eq!(shrunk((1920, 1080), (1800, 1080)), (1920, 1080));
        assert_eq!(shrunk((4000, 2), (100, 100)), (100, 1));
    }

    #[test]
    fn a_quarter_turn_puts_the_left_side_up() {
        // 2 × 1: left, right.
        let pixels = [[1; 4], [2; 4]].concat();
        assert_eq!(turn(&pixels, (2, 1), Rotation::Quarter), pixels);
        let three = [[2; 4], [1; 4]].concat();
        assert_eq!(turn(&pixels, (2, 1), Rotation::ThreeQuarters), three);
        assert_eq!(turn(&pixels, (2, 1), Rotation::Half), three);
        // 1 × 2: top, bottom. The bottom comes to the left.
        assert_eq!(turn(&pixels, (1, 2), Rotation::Quarter), three);
    }

    #[test]
    fn a_picture_smaller_than_it_says_is_refused() {
        let picture = Picture {
            width: 4,
            height: 4,
            planes: [vec![0; 16], vec![0; 4], vec![0; 3]],
            strides: [4, 2, 2],
            chroma: Chroma::Quarter,
        };
        let color = Color::default();
        let result = Converter::default().convert(&picture, color, Rotation::None, (4, 4));
        assert!(result.is_err());
    }
}
