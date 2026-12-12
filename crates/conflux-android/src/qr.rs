//! Reads QR codes from camera frames for `rocks.conflux.app.QrScanActivity`,
//! which scans Matrix verification and sign-in codes.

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

#[cfg(target_os = "android")]
pub use android::scanner;

#[cfg(target_os = "android")]
mod android {
    use std::sync::{Arc, Mutex};

    use ::jni::objects::{JByteArray, JClass};
    use conflux_ui::QrScanner;
    use gpui_mobile::android::jni;

    /// Where codes go: the window's scanner.
    static SCANNED: Mutex<Option<async_channel::Sender<Option<Vec<u8>>>>> = Mutex::new(None);

    /// The scanner for the window, replacing an earlier window's.
    pub fn scanner() -> QrScanner {
        let (sender, scanned) = async_channel::unbounded();
        *SCANNED.lock().unwrap_or_else(|e| e.into_inner()) = Some(sender);
        QrScanner {
            open: Arc::new(open),
            scanned,
        }
    }

    fn open() -> Result<(), String> {
        let failed = crate::audio::with_class("rocks.conflux.app.QrScanActivity", |env, class| {
            let object = env
                .call_static_method(
                    class,
                    ::jni::jni_str!("open"),
                    ::jni::jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            Ok((!object.is_null()).then(|| jni::get_string(env, &object)))
        })
        .map_err(|e| {
            log::warn!("opening the QR scanner: {e}");
            "The camera does not open".to_owned()
        })?;
        failed.map_or(Ok(()), Err)
    }

    /// Called by `rocks.conflux.app.QrScanActivity` on its camera thread
    /// with a frame's brightness. Answers the code's bytes, or null.
    #[unsafe(no_mangle)]
    extern "system" fn Java_rocks_conflux_app_QrScanActivity_decode<'local>(
        mut env: ::jni::EnvUnowned<'local>,
        _class: JClass<'local>,
        luma: JByteArray<'local>,
        width: ::jni::sys::jint,
        height: ::jni::sys::jint,
        stride: ::jni::sys::jint,
    ) -> JByteArray<'local> {
        env.with_env(|env| -> ::jni::errors::Result<_> {
            let luma = env.convert_byte_array(&luma)?;
            let size = |n: ::jni::sys::jint| usize::try_from(n).unwrap_or(0);
            match super::read(&luma, size(width), size(height), size(stride)) {
                Some(code) => env.byte_array_from_slice(&code),
                None => Ok(JByteArray::null()),
            }
        })
        .resolve::<::jni::errors::LogErrorAndDefault>()
    }

    /// Called by `rocks.conflux.app.QrScanActivity` once per opening with
    /// the code it read, or null when the user left without one.
    #[unsafe(no_mangle)]
    extern "system" fn Java_rocks_conflux_app_QrScanActivity_scanned<'local>(
        mut env: ::jni::EnvUnowned<'local>,
        _class: JClass<'local>,
        code: JByteArray<'local>,
    ) {
        let code = env
            .with_env(|env| -> ::jni::errors::Result<_> {
                if code.is_null() {
                    return Ok(None);
                }
                env.convert_byte_array(&code).map(Some)
            })
            .resolve::<::jni::errors::LogErrorAndDefault>();
        if let Some(sender) = SCANNED.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            sender.try_send(code).ok();
        }
    }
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
