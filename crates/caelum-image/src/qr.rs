// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Reading QR codes from camera frames.

/// Reads a QR code from a frame's brightness: `height` rows of `width`
/// pixels, each row starting `stride` bytes after the one before. Returns
/// the bytes of the first code read, which may be binary, as Matrix
/// verification codes are.
pub fn read(luma: &[u8], width: usize, height: usize, stride: usize) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || stride < width || luma.len() < (height - 1) * stride + width {
        return None;
    }
    let mut image =
        rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| luma[y * stride + x]);
    image.detect_grids().into_iter().find_map(|grid| {
        let mut bytes = Vec::new();
        grid.decode_to(&mut bytes).ok().map(|_| bytes)
    })
}

#[cfg(test)]
mod tests {
    use super::read;

    /// A frame with the code drawn as a camera would see a screen: grey
    /// rather than black and white, with padding at the end of each row.
    fn frame(code: &[u8], stride_padding: usize) -> (Vec<u8>, usize, usize, usize) {
        let qr = qrcode::QrCode::new(code).unwrap();
        let modules = qr.width();
        let colors = qr.to_colors();
        const SCALE: usize = 6;
        const BORDER: usize = 40;
        let width = modules * SCALE + 2 * BORDER + 13;
        let height = modules * SCALE + 2 * BORDER;
        let stride = width + stride_padding;
        let mut luma = vec![0u8; stride * height];
        for y in 0..height {
            for x in 0..stride {
                let inside = (BORDER..BORDER + modules * SCALE).contains(&x)
                    && (BORDER..BORDER + modules * SCALE).contains(&y);
                let dark = inside
                    && colors[(y - BORDER) / SCALE * modules + (x - BORDER) / SCALE]
                        == qrcode::Color::Dark;
                luma[y * stride + x] = if x >= width {
                    // Padding is not part of the picture.
                    0
                } else if dark {
                    40
                } else {
                    200
                };
            }
        }
        (luma, width, height, stride)
    }

    #[test]
    fn reads_binary_codes_from_padded_rows() {
        // Matrix verification codes start with "MATRIX" and carry keys:
        // any byte, not text.
        let mut code = b"MATRIX\x02\x00\x00\x10".to_vec();
        code.extend((0..=255u8).rev().take(70));
        let (luma, width, height, stride) = frame(&code, 64);
        assert_eq!(read(&luma, width, height, stride), Some(code));
    }

    #[test]
    fn reads_a_sign_in_code_with_binary_key_and_urls() {
        let mut bytes = b"MATRIX\x02\x04".to_vec();
        bytes.extend((0..32).map(|i| (i * 17) as u8));
        for field in [
            "https://example.org/rendezvous/session",
            "https://matrix.example.org/",
        ] {
            bytes.extend((field.len() as u16).to_be_bytes());
            bytes.extend(field.as_bytes());
        }
        let (luma, width, height, stride) = frame(&bytes, 16);
        assert_eq!(read(&luma, width, height, stride), Some(bytes));
    }

    #[test]
    fn frames_without_a_code_read_nothing() {
        let luma = vec![128u8; 320 * 240];
        assert_eq!(read(&luma, 320, 240, 320), None);
        // A frame shorter than its size says is refused, not read past.
        assert_eq!(read(&luma, 320, 241, 320), None);
        assert_eq!(read(&luma, 320, 240, 100), None);
    }
}
