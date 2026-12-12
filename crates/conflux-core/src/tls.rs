//! The certificate authorities to trust, where the platform gives a list of
//! them rather than a verifier to ask (Android). Elsewhere nothing is set,
//! and TLS goes through the platform's verifier.

use std::sync::OnceLock;

static TRUSTED: OnceLock<Vec<Vec<u8>>> = OnceLock::new();

/// Sets the DER certificates of the authorities every TLS connection of the
/// process trusts, before any connects. Only the first call counts.
pub fn set_trusted_certificates(certificates: Vec<Vec<u8>>) {
    let _ = TRUSTED.set(certificates);
}

/// The authorities set by [`set_trusted_certificates`], if any.
pub fn trusted_certificates() -> Option<&'static [Vec<u8>]> {
    TRUSTED.get().map(Vec::as_slice)
}
