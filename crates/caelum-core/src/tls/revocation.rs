// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Whether a certificate was revoked, by the lists its issuer publishes
//! (RFC 5280), whose addresses are in the certificates themselves.
//!
//! No connection waits for a list: it is checked against those on this
//! device, and lists that are missing or a day old are loaded after it, for
//! the next one. A certificate whose lists cannot be had counts as good, or
//! an issuer's failing server would cut the user off.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash as _, Hasher as _};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context as _, Result, bail};
use rustls::RootCertStore;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, UnixTime};
use webpki::{
    BorrowedCertRevocationList, CertRevocationList, EndEntityCert, KeyUsage, RevocationCheckDepth,
    RevocationOptionsBuilder, UnknownStatusPolicy,
};
use x509_cert::der::Decode as _;
use x509_cert::ext::pkix::CrlDistributionPoints;
use x509_cert::ext::pkix::name::{DistributionPointName, GeneralName};

/// How old a list may be before a newer one is loaded. Issuers renew theirs
/// at least weekly, most of them daily.
const FRESH: Duration = Duration::from_secs(24 * 60 * 60);
/// How long until a list that could not be loaded is tried again.
const TRY_AGAIN: Duration = Duration::from_secs(60 * 60);
/// Lists not loaded again for this long belong to servers no longer used.
const FORGET: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// The largest list to load. The large issuers split theirs up, to some
/// hundred kilobytes.
const MAX_SIZE: usize = 10 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(60);

/// The certificates a server showed, and when.
pub struct Chain {
    end_entity: CertificateDer<'static>,
    intermediates: Vec<CertificateDer<'static>>,
    now: UnixTime,
}

impl Chain {
    pub fn new(
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Self {
        Self {
            end_entity: end_entity.clone().into_owned(),
            intermediates: intermediates
                .iter()
                .map(|der| der.clone().into_owned())
                .collect(),
            now,
        }
    }
}

/// The lists on this device.
#[derive(Debug)]
pub struct Revocations {
    roots: Arc<RootCertStore>,
    provider: Arc<CryptoProvider>,
    folder: PathBuf,
    /// When each list was last asked for.
    asked: Mutex<HashMap<String, Instant>>,
}

impl Revocations {
    pub fn new(roots: Arc<RootCertStore>, provider: Arc<CryptoProvider>, folder: PathBuf) -> Self {
        Self {
            roots,
            provider,
            folder,
            asked: Mutex::default(),
        }
    }

    /// Whether a list on this device has one of the certificates in `chain`,
    /// which must be valid otherwise. Loads the lists that are missing or
    /// old in the background, where there is a runtime to do so.
    pub fn is_revoked(self: &Arc<Self>, chain: Chain) -> bool {
        let addresses = match self.addresses(&chain) {
            Ok(addresses) => addresses,
            Err(e) => {
                log::warn!("cannot tell where revoked certificates are listed: {e}");
                return false;
            }
        };
        let mut revoked = false;
        let mut old = Vec::new();
        for address in addresses {
            let path = self.path(&address);
            let list = std::fs::read(&path).ok();
            let fresh = list.is_some()
                && std::fs::metadata(&path)
                    .and_then(|file| file.modified())
                    .is_ok_and(|at| at.elapsed().is_ok_and(|age| age < FRESH));
            if let Some(list) = list {
                match self.lists(&chain, &list) {
                    Ok(listed) => revoked |= listed,
                    Err(e) => log::warn!("cannot use the list from {address}: {e}"),
                }
            }
            if !fresh && self.may_ask(&address) {
                old.push(address);
            }
        }
        if !old.is_empty()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let this = self.clone();
            runtime.spawn(async move {
                for address in old {
                    if let Err(e) = this.load(&chain, &address).await {
                        log::warn!("cannot load the list from {address}: {e:#}");
                    }
                }
            });
        }
        revoked
    }

    /// Where the issuers of the certificates up to a trusted one list those
    /// they revoked. Other certificates the server sent do not count.
    fn addresses(&self, chain: &Chain) -> Result<Vec<String>, webpki::Error> {
        let end_entity = EndEntityCert::try_from(&chain.end_entity)?;
        let path = end_entity.verify_for_usage(
            self.provider.signature_verification_algorithms.all,
            &self.roots.roots,
            &chain.intermediates,
            chain.now,
            KeyUsage::server_auth(),
            None,
            None,
        )?;
        let mut addresses = Vec::new();
        let certificates = std::iter::once(chain.end_entity.clone())
            .chain(path.intermediate_certificates().map(|cert| cert.der()));
        for certificate in certificates {
            if let Some(address) = list_address(&certificate)
                && !addresses.contains(&address)
            {
                addresses.push(address);
            }
        }
        Ok(addresses)
    }

    /// Whether `list` has one of the certificates in `chain`. Fails if it is
    /// no list, or not signed by the issuer it is for.
    fn lists(&self, chain: &Chain, list: &[u8]) -> Result<bool, webpki::Error> {
        let list = CertRevocationList::from(BorrowedCertRevocationList::from_der(list)?);
        let lists = [&list];
        let options = RevocationOptionsBuilder::new(&lists)
            .expect("there is a list")
            .with_depth(RevocationCheckDepth::Chain)
            .with_status_policy(UnknownStatusPolicy::Allow)
            .build();
        let end_entity = EndEntityCert::try_from(&chain.end_entity)?;
        let result = end_entity.verify_for_usage(
            self.provider.signature_verification_algorithms.all,
            &self.roots.roots,
            &chain.intermediates,
            chain.now,
            KeyUsage::server_auth(),
            Some(options),
            None,
        );
        match result {
            Ok(_) => Ok(false),
            Err(webpki::Error::CertRevoked) => Ok(true),
            Err(e) => Err(e),
        }
    }

    /// Whether to load the list at `address` now, rather than wait for one
    /// being loaded or for a server that failed a moment ago.
    fn may_ask(&self, address: &str) -> bool {
        let mut asked = self.asked.lock().unwrap_or_else(|e| e.into_inner());
        if asked
            .get(address)
            .is_some_and(|at| at.elapsed() < TRY_AGAIN)
        {
            return false;
        }
        asked.insert(address.to_owned(), Instant::now());
        true
    }

    /// Loads the list at `address` and keeps it, if it is good for `chain`.
    async fn load(&self, chain: &Chain, address: &str) -> Result<()> {
        let list = download(address).await?;
        if self.lists(chain, &list)? {
            log::error!("{address} lists a certificate in use as revoked");
        }
        std::fs::create_dir_all(&self.folder)?;
        self.forget_old();
        let mut file = tempfile::NamedTempFile::new_in(&self.folder)?;
        file.write_all(&list)?;
        file.persist(self.path(address))?;
        log::info!("loaded {} bytes from {address}", list.len());
        Ok(())
    }

    fn forget_old(&self) {
        let Ok(files) = std::fs::read_dir(&self.folder) else {
            return;
        };
        for file in files.flatten() {
            let old = file
                .metadata()
                .and_then(|file| file.modified())
                .is_ok_and(|at| {
                    SystemTime::now()
                        .duration_since(at)
                        .is_ok_and(|age| age > FORGET)
                });
            if old {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }

    fn path(&self, address: &str) -> PathBuf {
        let mut hasher = DefaultHasher::new();
        address.hash(&mut hasher);
        self.folder.join(format!("{:016x}.crl", hasher.finish()))
    }
}

/// The first web address `certificate` gives for its issuer's list.
fn list_address(certificate: &CertificateDer<'_>) -> Option<String> {
    let certificate = x509_cert::Certificate::from_der(certificate).ok()?;
    let (_, points) = certificate
        .tbs_certificate()
        .get_extension::<CrlDistributionPoints>()
        .ok()??;
    points
        .0
        .into_iter()
        .filter_map(|point| match point.distribution_point? {
            DistributionPointName::FullName(names) => Some(names),
            DistributionPointName::NameRelativeToCRLIssuer(_) => None,
        })
        .flatten()
        .find_map(|name| match name {
            GeneralName::UniformResourceIdentifier(uri)
                if uri.as_str().starts_with("http://") || uri.as_str().starts_with("https://") =>
            {
                Some(uri.to_string())
            }
            _ => None,
        })
}

async fn download(address: &str) -> Result<Vec<u8>> {
    let mut client = reqwest::Client::builder()
        .user_agent(crate::app().name)
        .timeout(TIMEOUT);
    if let Some(config) = super::http_config() {
        client = client.tls_backend_preconfigured(config);
    }
    let mut response = client
        .build()?
        .get(address)
        .send()
        .await?
        .error_for_status()?;
    let mut list = Vec::new();
    while let Some(piece) = response.chunk().await.context("incomplete")? {
        if list.len() + piece.len() > MAX_SIZE {
            bail!("too large");
        }
        list.extend_from_slice(&piece);
    }
    Ok(list)
}

#[cfg(test)]
mod tests;
