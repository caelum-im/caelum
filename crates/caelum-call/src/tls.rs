// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! TLS for the servers of calls, which trusts whom the rest of the app does.

use std::sync::{Arc, OnceLock};

use anyhow::{Context as _, Result};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::ClientConfig;
use tokio_rustls::rustls::pki_types::ServerName;

fn config() -> Result<Arc<ClientConfig>> {
    static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    if let Some(config) = CONFIG.get() {
        return Ok(config.clone());
    }
    let config = match caelum_core::tls::client_config() {
        Some(config) => config,
        #[cfg(not(target_os = "android"))]
        None => {
            use rustls_platform_verifier::BuilderVerifierExt as _;
            let provider = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider();
            ClientConfig::builder_with_provider(Arc::new(provider))
                .with_safe_default_protocol_versions()?
                .with_platform_verifier()?
                .with_no_client_auth()
        }
        #[cfg(target_os = "android")]
        None => anyhow::bail!("the certificates to trust are not known yet"),
    };
    Ok(CONFIG.get_or_init(|| Arc::new(config)).clone())
}

/// Puts TLS around a connection to the host of this name.
pub async fn connect(host: &str, stream: TcpStream) -> Result<TlsStream<TcpStream>> {
    let name = ServerName::try_from(host.to_owned()).context("the server's name is not one")?;
    Ok(TlsConnector::from(config()?).connect(name, stream).await?)
}
