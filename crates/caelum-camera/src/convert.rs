// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! From what cameras send to BGRA. The sizes come from drivers, so every
//! buffer is checked against them.
// Each system sends only some of them.
#![allow(dead_code)]

use anyhow::{Context as _, Result, ensure};
use yuv::{YuvBiPlanarImage, YuvConversionMode, YuvPackedImage, YuvRange, YuvStandardMatrix};

use crate::Picture;

/// No camera's picture is larger; a driver that says so is wrong.
const LARGEST: u32 = 16_384;

/// Room for a picture's pixels.
fn room(width: u32, height: u32) -> Result<Vec<u8>> {
    ensure!(
        (1..=LARGEST).contains(&width) && (1..=LARGEST).contains(&height),
        "a picture of {width}×{height}"
    );
    Ok(vec![0; width as usize * height as usize * 4])
}

/// A JPEG picture, which may leave out the usual Huffman tables.
pub fn jpeg(data: &[u8]) -> Result<Picture> {
    let picture = image::load_from_memory_with_format(data, image::ImageFormat::Jpeg)?;
    let (width, height) = (picture.width(), picture.height());
    let mut bgra = picture.into_rgba8().into_raw();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok(Picture {
        width,
        height,
        bgra,
    })
}

/// Pairs of pixels as their brightness and the color they share.
pub fn yuyv(data: &[u8], width: u32, height: u32, stride: u32) -> Result<Picture> {
    let mut bgra = room(width, height)?;
    let image = YuvPackedImage {
        yuy: data,
        yuy_stride: stride.max(width.next_multiple_of(2) * 2),
        width,
        height,
    };
    yuv::yuyv422_to_bgra(
        &image,
        &mut bgra,
        width * 4,
        YuvRange::Limited,
        YuvStandardMatrix::Bt601,
    )?;
    Ok(Picture {
        width,
        height,
        bgra,
    })
}

/// The brightness of every pixel, then the color of every four.
pub fn nv12(
    brightness: &[u8],
    color: &[u8],
    width: u32,
    height: u32,
    stride: u32,
) -> Result<Picture> {
    let mut bgra = room(width, height)?;
    let stride = stride.max(width);
    let image = YuvBiPlanarImage {
        y_plane: brightness,
        y_stride: stride,
        uv_plane: color,
        uv_stride: stride,
        width,
        height,
    };
    yuv::yuv_nv12_to_bgra(
        &image,
        &mut bgra,
        width * 4,
        YuvRange::Limited,
        YuvStandardMatrix::Bt601,
        YuvConversionMode::Balanced,
    )?;
    Ok(Picture {
        width,
        height,
        bgra,
    })
}

/// BGRA already, with padded rows and any alpha.
pub fn bgra(data: &[u8], width: u32, height: u32, stride: u32) -> Result<Picture> {
    let size = [width, height];
    part_of_bgra(data, size, [0, 0, width, height], stride, false)
}

/// Only a part of such a picture: its corner and its size. Red and blue
/// may be `swapped`.
pub fn part_of_bgra(
    data: &[u8],
    [whole_width, whole_height]: [u32; 2],
    [x, y, width, height]: [u32; 4],
    stride: u32,
    swapped: bool,
) -> Result<Picture> {
    let fits = |from: u32, size: u32, whole| from.checked_add(size).is_some_and(|to| to <= whole);
    ensure!(
        fits(x, width, whole_width) && fits(y, height, whole_height),
        "a part outside of the picture"
    );
    let mut bgra = room(width, height)?;
    let row = width as usize * 4;
    let stride = (stride as usize).max(whole_width as usize * 4);
    for (line, to) in bgra.chunks_exact_mut(row).enumerate() {
        let from = (y as usize + line) * stride + x as usize * 4;
        to.copy_from_slice(data.get(from..from + row).context("a short picture")?);
    }
    for pixel in bgra.as_chunks_mut::<4>().0 {
        if swapped {
            pixel.swap(0, 2);
        }
        pixel[3] = 255;
    }
    Ok(Picture {
        width,
        height,
        bgra,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// About the color of the one pixel at `ix`, in BGR.
    fn near(picture: &Picture, ix: usize, bgr: [u8; 3]) {
        let pixel = &picture.bgra[ix * 4..ix * 4 + 4];
        let close = pixel.iter().zip(bgr).all(|(a, b)| a.abs_diff(b) < 6);
        assert!(close, "{pixel:?} is not {bgr:?}");
        assert_eq!(pixel[3], 255);
    }

    #[test]
    fn reads_what_cameras_send() {
        // White, then black; one padding byte pair in each row.
        let row = [235, 128, 16, 128, 9, 9];
        let picture = yuyv(&row.repeat(2), 2, 2, 6).unwrap();
        near(&picture, 0, [255; 3]);
        near(&picture, 3, [0; 3]);

        // Red all over.
        let picture = nv12(&[81; 8], &[90, 240, 90, 240], 2, 2, 4).unwrap();
        near(&picture, 3, [0, 0, 255]);

        let row = [1, 2, 3, 0, 4, 5, 6, 0, 9, 9, 9, 9];
        let picture = bgra(&row.repeat(2), 2, 2, 12).unwrap();
        near(&picture, 3, [4, 5, 6]);

        let mut file = std::io::Cursor::new(Vec::new());
        let blue = image::RgbImage::from_pixel(16, 16, image::Rgb([0, 0, 255]));
        blue.write_to(&mut file, image::ImageFormat::Jpeg).unwrap();
        let picture = jpeg(file.get_ref()).unwrap();
        assert_eq!((picture.width, picture.height), (16, 16));
        near(&picture, 100, [255, 0, 0]);
    }

    #[test]
    fn refuses_short_pictures() {
        assert!(yuyv(&[0; 7], 2, 2, 4).is_err());
        assert!(nv12(&[0; 4], &[0; 1], 2, 2, 2).is_err());
        assert!(nv12(&[0; 3], &[0; 2], 2, 2, 2).is_err());
        assert!(bgra(&[0; 15], 2, 2, 8).is_err());
        assert!(jpeg(&[0xff, 0xd8, 0xff]).is_err());
        assert!(bgra(&[], 0, 0, 0).is_err());
        assert!(yuyv(&[], u32::MAX, u32::MAX, u32::MAX).is_err());
    }
}
