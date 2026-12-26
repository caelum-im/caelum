// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What TLS trusts where the platform gives a list of certificate
//! authorities rather than a verifier to ask (Android): those, less the
//! certificates their issuers have revoked (see [`revocation`]). Elsewhere
//! nothing is set, and TLS goes through the platform's verifier.

mod revocation;

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{Resumption, WebPkiServerVerifier};
use rustls::crypto::aws_lc_rs;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error, RootCertStore, SignatureScheme,
};

use revocation::{Chain, Revocations};

static CONFIG: OnceLock<ClientConfig> = OnceLock::new();

/// Sets the DER certificates of the authorities every TLS connection of the
/// process trusts, before any connects, and the folder that keeps their
/// lists of revoked certificates. Only the first call counts.
pub fn trust(certificates: Vec<Vec<u8>>, lists: PathBuf) {
    CONFIG.get_or_init(|| config(certificates, lists));
}

/// The configuration for connections that name their protocol themselves
/// (XMPP), if [`trust`] was called.
pub fn client_config() -> Option<ClientConfig> {
    CONFIG.get().cloned()
}

/// The configuration for HTTP clients, if [`trust`] was called.
pub fn http_config() -> Option<ClientConfig> {
    let mut config = client_config()?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Some(config)
}

fn config(certificates: Vec<Vec<u8>>, lists: PathBuf) -> ClientConfig {
    let mut roots = RootCertStore::empty();
    let (_, unusable) =
        roots.add_parsable_certificates(certificates.into_iter().map(CertificateDer::from));
    if unusable > 0 {
        log::info!("{unusable} trusted certificates are unusable");
    }
    let roots = Arc::new(roots);
    let provider = Arc::new(aws_lc_rs::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("the provider supports TLS 1.2 and 1.3");
    let chains = match WebPkiServerVerifier::builder_with_provider(roots.clone(), provider.clone())
        .build()
    {
        Ok(chains) => chains,
        Err(e) => {
            // Then nothing verifies, and connections fail.
            log::error!("no certificate authority to trust: {e}");
            return builder.with_root_certificates(roots).with_no_client_auth();
        }
    };
    let mut config = builder
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Verifier {
            chains,
            revocations: Arc::new(Revocations::new(roots, provider, lists)),
        }))
        .with_no_client_auth();
    // A resumed session would not look at the certificate again, which may
    // have been revoked since.
    config.resumption = Resumption::disabled();
    config
}

/// Checks a server's certificate as rustls does, then whether it was revoked.
#[derive(Debug)]
struct Verifier {
    chains: Arc<WebPkiServerVerifier>,
    revocations: Arc<Revocations>,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let verified = self.chains.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )?;
        if self
            .revocations
            .is_revoked(Chain::new(end_entity, intermediates, now))
        {
            log::error!("the certificate of {} was revoked", server_name.to_str());
            return Err(CertificateError::Revoked.into());
        }
        Ok(verified)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.chains.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.chains.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.chains.supported_verify_schemes()
    }
}
