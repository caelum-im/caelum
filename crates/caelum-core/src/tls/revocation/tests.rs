// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

use std::sync::atomic::{AtomicUsize, Ordering};

use rcgen::{
    BasicConstraints, CertificateParams, CertificateRevocationListParams, CrlDistributionPoint,
    ExtendedKeyUsagePurpose, IsCa, Issuer, KeyIdMethod, KeyPair, KeyUsagePurpose,
    RevokedCertParams, SerialNumber, date_time_ymd,
};
use rustls::CertificateError;
use rustls::client::danger::ServerCertVerifier as _;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

use super::super::Verifier;
use super::*;

/// An authority whose list of revoked certificates a small server gives out.
struct Authority {
    issuer: Issuer<'static, KeyPair>,
    der: CertificateDer<'static>,
    address: String,
    list: Arc<Mutex<Vec<u8>>>,
    asked: Arc<AtomicUsize>,
}

impl Authority {
    async fn new() -> Self {
        let mut params = CertificateParams::new(Vec::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let key = KeyPair::generate().unwrap();
        let der = params.self_signed(&key).unwrap().der().clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/list.crl", listener.local_addr().unwrap());
        let list = Arc::new(Mutex::new(Vec::new()));
        let asked = Arc::new(AtomicUsize::new(0));
        let (gives, count) = (list.clone(), asked.clone());
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = stream.read(&mut [0; 4096]).await;
                count.fetch_add(1, Ordering::SeqCst);
                let body = gives.lock().unwrap().clone();
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&body).await;
            }
        });
        Self {
            issuer: Issuer::new(params, key),
            der,
            address,
            list,
            asked,
        }
    }

    fn certificate(&self, serial: u64) -> CertificateDer<'static> {
        let mut params = CertificateParams::new(vec!["chat.example".to_owned()]).unwrap();
        params.serial_number = Some(SerialNumber::from(serial));
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.crl_distribution_points = vec![CrlDistributionPoint {
            uris: vec![self.address.clone()],
        }];
        let key = KeyPair::generate().unwrap();
        params.signed_by(&key, &self.issuer).unwrap().der().clone()
    }

    /// The list with `serials` on it.
    fn revoking(&self, serials: &[u64]) -> Vec<u8> {
        let list = CertificateRevocationListParams {
            this_update: date_time_ymd(2026, 1, 1),
            next_update: date_time_ymd(2036, 1, 1),
            crl_number: SerialNumber::from(1u64),
            issuing_distribution_point: None,
            revoked_certs: serials
                .iter()
                .map(|serial| RevokedCertParams {
                    serial_number: SerialNumber::from(*serial),
                    revocation_time: date_time_ymd(2026, 1, 1),
                    reason_code: None,
                    invalidity_date: None,
                })
                .collect(),
            key_identifier_method: KeyIdMethod::Sha256,
        };
        list.signed_by(&self.issuer).unwrap().der().to_vec()
    }

    fn publish(&self, list: Vec<u8>) {
        *self.list.lock().unwrap() = list;
    }

    /// What a process that trusts the authority checks certificates with.
    fn verifier(&self, folder: &std::path::Path) -> Verifier {
        let mut roots = RootCertStore::empty();
        roots.add(self.der.clone()).unwrap();
        let roots = Arc::new(roots);
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        Verifier {
            chains: rustls::client::WebPkiServerVerifier::builder_with_provider(
                roots.clone(),
                provider.clone(),
            )
            .build()
            .unwrap(),
            revocations: Arc::new(Revocations::new(roots, provider, folder.to_owned())),
        }
    }
}

fn verify(verifier: &Verifier, certificate: &CertificateDer<'_>) -> Result<(), rustls::Error> {
    let name = ServerName::try_from("chat.example").unwrap();
    verifier
        .verify_server_cert(certificate, &[], &name, &[], UnixTime::now())
        .map(|_| ())
}

fn kept(folder: &std::path::Path) -> Vec<PathBuf> {
    std::fs::read_dir(folder)
        .map(|files| files.flatten().map(|file| file.path()).collect())
        .unwrap_or_default()
}

async fn until(what: impl Fn() -> bool) {
    for _ in 0..200 {
        if what() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("it did not happen");
}

const REVOKED: rustls::Error = rustls::Error::InvalidCertificate(CertificateError::Revoked);

#[tokio::test]
async fn revoked_certificates_are_refused_once_the_list_is_here() {
    let folder = tempfile::tempdir().unwrap();
    let authority = Authority::new().await;
    authority.publish(authority.revoking(&[7]));
    let (good, revoked) = (authority.certificate(6), authority.certificate(7));

    let verifier = authority.verifier(folder.path());
    verify(&verifier, &revoked).unwrap();
    until(|| !kept(folder.path()).is_empty()).await;
    assert_eq!(verify(&verifier, &revoked), Err(REVOKED));
    verify(&verifier, &good).unwrap();

    // The list is still there after a restart, and fresh.
    let verifier = authority.verifier(folder.path());
    assert_eq!(verify(&verifier, &revoked), Err(REVOKED));
    verify(&verifier, &good).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(authority.asked.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn old_lists_are_loaded_again() {
    let folder = tempfile::tempdir().unwrap();
    let authority = Authority::new().await;
    authority.publish(authority.revoking(&[]));
    let certificate = authority.certificate(7);
    verify(&authority.verifier(folder.path()), &certificate).unwrap();
    until(|| !kept(folder.path()).is_empty()).await;

    authority.publish(authority.revoking(&[7]));
    let list = kept(folder.path()).remove(0);
    std::fs::File::options()
        .write(true)
        .open(&list)
        .unwrap()
        .set_modified(SystemTime::now() - FRESH - Duration::from_secs(60))
        .unwrap();
    let verifier = authority.verifier(folder.path());
    verify(&verifier, &certificate).unwrap();
    until(|| verify(&verifier, &certificate) == Err(REVOKED)).await;
}

#[tokio::test]
async fn lists_of_others_and_failures_change_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let authority = Authority::new().await;
    let certificate = authority.certificate(7);

    // Signed with another key, as if changed on the way.
    let other = Authority::new().await;
    authority.publish(other.revoking(&[7]));
    let verifier = authority.verifier(folder.path());
    verify(&verifier, &certificate).unwrap();
    until(|| authority.asked.load(Ordering::SeqCst) == 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(kept(folder.path()).is_empty());

    // Nor is a server that gave nothing useful asked every time.
    verify(&verifier, &certificate).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(authority.asked.load(Ordering::SeqCst), 1);
}

#[test]
fn certificates_say_where_their_list_is() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let authority = runtime.block_on(Authority::new());
    assert_eq!(
        list_address(&authority.certificate(1)),
        Some(authority.address.clone())
    );
    assert_eq!(list_address(&authority.der), None);
}
