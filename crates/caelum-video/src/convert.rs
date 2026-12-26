// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! From a decoded picture to one to draw: no larger than it shows, in BGRA,
//! and turned upright.

use anyhow::{Result, ensure};
use fast_image_resize::images::{CroppedImage, Image, ImageRef};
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
    /// The picture before it turns.
    lying: Vec<u8>,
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
        ensure_whole(picture)?;
        let matrix = matrix(picture, color);
        let size = shrunk((picture.width, picture.height), rotation.turned(fit));
        // Before it has colors, there is half as much to shrink, and then
        // less to give colors to.
        let smaller = if size == (picture.width, picture.height) {
            None
        } else {
            Some(self.shrink(picture, size)?)
        };
        let picture = smaller.as_ref().unwrap_or(picture);
        // Straight into what is handed out, where nothing comes after.
        let mut last = Vec::new();
        let turns = rotation != Rotation::None;
        let out = if turns { &mut self.lying } else { &mut last };
        out.resize(size.0 as usize * size.1 as usize * 4, 0);
        to_bgra(picture, color, matrix, out)?;
        if turns {
            last = turn(&self.lying, size, rotation);
        }
        let (width, height) = rotation.turned(size);
        Ok(VideoFrame {
            width,
            height,
            bgra: last,
        })
    }

    fn shrink(&mut self, picture: &Picture, (width, height): (u32, u32)) -> Result<Picture> {
        let from = plane_sizes(picture.chroma, picture.width, picture.height);
        let to = plane_sizes(picture.chroma, width, height);
        let mut planes = [const { Vec::new() }; 3];
        for (i, plane) in planes.iter_mut().enumerate() {
            let ((w, h), (to_w, to_h)) = (from[i], to[i]);
            let stride = picture.strides[i];
            let lines = &picture.planes[i][..stride * h as usize];
            let lines = ImageRef::new(u32::try_from(stride)?, h, lines, PixelType::U8)?;
            // Without what pads them.
            let lines = CroppedImage::new(&lines, 0, 0, w, h)?;
            plane.resize(to_w as usize * to_h as usize, 0);
            let mut out = Image::from_slice_u8(to_w, to_h, plane, PixelType::U8)?;
            let options =
                ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear));
            self.resizer.resize(&lines, &mut out, &options)?;
        }
        Ok(Picture {
            width,
            height,
            planes,
            strides: to.map(|(w, _)| w as usize),
            chroma: picture.chroma,
        })
    }
}

/// The width and height of each plane of a picture.
fn plane_sizes(chroma: Chroma, w: u32, h: u32) -> [(u32, u32); 3] {
    let color = match chroma {
        Chroma::Quarter => (w.div_ceil(2), h.div_ceil(2)),
        Chroma::Half => (w.div_ceil(2), h),
        Chroma::Full => (w, h),
    };
    [(w, h), color, color]
}

/// The converter panics on planes that are too small.
fn ensure_whole(picture: &Picture) -> Result<()> {
    let sizes = plane_sizes(picture.chroma, picture.width, picture.height);
    let whole = sizes.into_iter().enumerate().all(|(i, (w, h))| {
        let stride = picture.strides[i];
        let holds = stride.checked_mul(h as usize);
        w > 0
            && h > 0
            && stride >= w as usize
            && holds.is_some_and(|holds| picture.planes[i].len() >= holds)
    });
    ensure!(whole, "a picture smaller than it says");
    Ok(())
}

/// What its colors mean, by its size before it shrank if it does not say.
fn matrix(picture: &Picture, color: Color) -> YuvStandardMatrix {
    let (w, h) = (picture.width, picture.height);
    match color.matrix {
        Some(1) => YuvStandardMatrix::Bt709,
        Some(5 | 6) => YuvStandardMatrix::Bt601,
        Some(9) => YuvStandardMatrix::Bt2020,
        // HD video has HD's colors.
        _ if w.max(h) >= 1280 || w.min(h) >= 720 => YuvStandardMatrix::Bt709,
        _ => YuvStandardMatrix::Bt601,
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

fn to_bgra(
    picture: &Picture,
    color: Color,
    matrix: YuvStandardMatrix,
    out: &mut [u8],
) -> Result<()> {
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

    /// From dark at the left to bright at the right, with a blue lower half,
    /// and lines padded with what must not show.
    fn scene(w: u32, h: u32, chroma: Chroma) -> Picture {
        let sizes = plane_sizes(chroma, w, h);
        let strides = sizes.map(|(w, _)| w as usize + 5);
        let mut planes = [const { Vec::new() }; 3];
        for (i, (w, h)) in sizes.into_iter().enumerate() {
            for y in 0..h {
                let sample = |x: u32| match i {
                    0 => 40 + (x * 150 / w) as u8,
                    1 if y >= h / 2 => 170,
                    _ => 128,
                };
                planes[i].extend((0..w).map(sample).chain([255; 5]));
            }
        }
        Picture {
            width: w,
            height: h,
            planes,
            strides,
            chroma,
        }
    }

    #[test]
    fn a_shrunk_picture_looks_the_same() {
        let color = Color::default();
        for chroma in [Chroma::Quarter, Chroma::Half, Chroma::Full] {
            let picture = scene(1281, 721, chroma);
            let mut converter = Converter::default();
            let mut at = |fit| {
                let shown = converter.convert(&picture, color, Rotation::None, fit);
                shown.unwrap()
            };
            let (whole, small) = (at((1281, 721)), at((427, 427)));
            assert_eq!((whole.width, whole.height), (1281, 721));
            assert_eq!((small.width, small.height), (427, 240));
            let pixel = |frame: &VideoFrame, x: u32, y: u32| {
                let at = (y * frame.width + x) as usize * 4;
                [0, 1, 2, 3].map(|i| frame.bgra[at + i])
            };
            for (x, y) in [
                (0, 0),
                (426, 0),
                (213, 60),
                (0, 239),
                (426, 239),
                (100, 200),
            ] {
                let (a, b) = (pixel(&small, x, y), pixel(&whole, x * 3 + 1, y * 3 + 1));
                let close = a.iter().zip(&b).all(|(a, b)| a.abs_diff(*b) < 4);
                assert!(close, "{chroma:?} at {x}, {y}: {a:?}, not {b:?}");
            }
        }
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
