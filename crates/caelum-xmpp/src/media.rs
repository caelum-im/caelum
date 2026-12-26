// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! HTTP for shared files: downloading the links of Out of Band Data
//! (XEP-0066) messages and uploading to HTTP File Upload (XEP-0363) slots.
//! Files shared in encrypted chats are encrypted before upload and shared
//! as `aesgcm://` links whose fragment holds the key (XEP-0454), and with
//! what is known about them (see `sharing`).

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use caelum_core::{Arriving, Download, MediaEvent};
use caelum_omemo::payload::{FileKey, open_file};

use crate::sharing::{self, Remote};

/// The HTTP client for one account.
#[cfg(not(target_family = "wasm"))]
pub fn client() -> reqwest::Client {
    let builder = reqwest::Client::builder()
        .user_agent("Vireo")
        .connect_timeout(std::time::Duration::from_secs(20));
    // Trusts what the XMPP connection trusts: the authorities the platform
    // gives (Android), or else the platform's verifier.
    let builder = match caelum_core::tls::http_config() {
        Some(config) => builder.tls_backend_preconfigured(config),
        None => builder,
    };
    builder.build().unwrap_or_default()
}

/// The HTTP client for one account: the browser's fetch, which picks the
/// user agent and checks certificates itself.
#[cfg(target_family = "wasm")]
pub fn client() -> reqwest::Client {
    reqwest::Client::new()
}

/// A response's body, a piece at a time, so that reading a large one can
/// stop early.
pub struct Chunks {
    #[cfg(not(target_family = "wasm"))]
    response: reqwest::Response,
    #[cfg(target_family = "wasm")]
    stream: std::pin::Pin<Box<dyn futures_util::Stream<Item = reqwest::Result<bytes::Bytes>>>>,
}

impl Chunks {
    pub fn new(response: reqwest::Response) -> Self {
        Self {
            #[cfg(not(target_family = "wasm"))]
            response,
            #[cfg(target_family = "wasm")]
            stream: Box::pin(response.bytes_stream()),
        }
    }

    /// The next piece, or `None` at the end.
    pub async fn next(&mut self) -> reqwest::Result<Option<bytes::Bytes>> {
        #[cfg(not(target_family = "wasm"))]
        {
            self.response.chunk().await
        }
        #[cfg(target_family = "wasm")]
        {
            use futures_util::StreamExt as _;
            self.stream.next().await.transpose()
        }
    }
}

/// Who follows a download.
pub struct Watch {
    pub download: Download,
    /// The path the file is asked for at, if its start is wanted early.
    pub early: Option<PathBuf>,
}

/// Downloads a shared file, decrypts an encrypted one, and checks that it
/// is the one shared, where that can be told. With a `limit`, larger files
/// fail early.
pub async fn download(
    client: &reqwest::Client,
    remote: &Remote,
    limit: Option<u64>,
) -> Result<Vec<u8>> {
    let data = load(client, remote, limit, None).await?;
    Ok(Arc::unwrap_or_clone(data))
}

/// [`download`] for someone who follows how far it comes, and may use its
/// start already if it is not encrypted.
pub async fn download_watched(
    client: &reqwest::Client,
    remote: &Remote,
    watch: Watch,
) -> Result<Arc<Vec<u8>>> {
    load(client, remote, None, Some(watch)).await
}

async fn load(
    client: &reqwest::Client,
    remote: &Remote,
    limit: Option<u64>,
    mut watch: Option<Watch>,
) -> Result<Arc<Vec<u8>>> {
    if remote.size.zip(limit).is_some_and(|(size, max)| size > max) {
        bail!("the file is too large to preview");
    }
    let link = remote.url.strip_prefix("aesgcm://");
    if let Some(watch) = &mut watch
        && (link.is_some() || remote.key.is_some())
    {
        watch.early = None;
    }
    let data = if let Some(rest) = link {
        let (location, fragment) = rest
            .split_once('#')
            .ok_or_else(|| anyhow!("the encrypted file's link has no key"))?;
        let key = FileKey::from_fragment(fragment)
            .map_err(|_| anyhow!("the encrypted file's link has no key"))?;
        let data = fetch(client, &format!("https://{location}"), limit, watch).await?;
        Arc::new(decrypt(&data, &key, None)?)
    } else {
        let data = fetch(client, &remote.url, limit, watch).await?;
        match &remote.key {
            Some(key) => Arc::new(decrypt(&data, key, remote.size)?),
            None => data,
        }
    };
    check(&data, remote)?;
    Ok(data)
}

/// Decrypts a file and cuts what its sender added to hide its size.
fn decrypt(data: &[u8], key: &FileKey, size: Option<u64>) -> Result<Vec<u8>> {
    let mut file = open_file(data, key).map_err(|_| anyhow!("the file could not be decrypted"))?;
    if let Some(size) = size.and_then(|size| usize::try_from(size).ok()) {
        file.truncate(size);
    }
    Ok(file)
}

fn check(data: &[u8], remote: &Remote) -> Result<()> {
    if let Some(expected) = &remote.hash
        && sharing::hash(data, &expected.algo).is_some_and(|hash| hash != *expected)
    {
        bail!("the file is not the one that was shared");
    }
    Ok(())
}

/// The `aesgcm://` link for an encrypted upload at `get_url`.
pub fn encrypted_link(get_url: &str, fragment: &str) -> Result<String> {
    let location = get_url
        .strip_prefix("https://")
        .ok_or_else(|| anyhow!("the server offered a download address without HTTPS"))?;
    let location = location.split('#').next().unwrap_or(location);
    Ok(format!("aesgcm://{location}#{fragment}"))
}

async fn fetch(
    client: &reqwest::Client,
    url: &str,
    limit: Option<u64>,
    mut watch: Option<Watch>,
) -> Result<Arc<Vec<u8>>> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        bail!("not a web address: {url}");
    }
    let response = client.get(url).send().await?.error_for_status()?;
    let too_big = |size: u64| limit.is_some_and(|limit| size > limit);
    if response.content_length().is_some_and(too_big) {
        bail!("the file is too large to preview");
    }
    let total = response.content_length();
    let (file, mut arrived) = Arriving::new(total);
    if let Some(watch) = &mut watch
        && let Some(path) = watch.early.take()
    {
        let event = MediaEvent::Arriving { path, file };
        watch.download.events.send(event);
    }
    let mut received = 0;
    let mut body = Chunks::new(response);
    while let Some(chunk) = body.next().await? {
        received += chunk.len() as u64;
        if too_big(received) {
            bail!("the file is too large to preview");
        }
        arrived.push(&chunk);
        if let Some(watch) = &mut watch {
            watch.download.report(received, total);
        }
    }
    Ok(arrived.finish())
}

/// Uploads a file to the PUT URL of an upload slot, with the headers the
/// slot names. Only the headers XEP-0363 allows are sent.
pub async fn upload(
    client: &reqwest::Client,
    put_url: &str,
    headers: &[(&'static str, String)],
    body: Vec<u8>,
    mime: &str,
) -> Result<()> {
    if !put_url.starts_with("https://") {
        bail!("the server offered an upload address without HTTPS");
    }
    let mut request = client
        .put(put_url)
        .header(reqwest::header::CONTENT_TYPE, mime)
        .header(reqwest::header::CONTENT_LENGTH, body.len());
    for (name, value) in headers {
        // Header values must not carry line breaks (XEP-0363 §5).
        if value.contains(['\r', '\n']) {
            return Err(anyhow!("the server sent an invalid upload header"));
        }
        request = request.header(*name, value);
    }
    request.body(body).send().await?.error_for_status()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_links_keep_the_path_and_add_the_key() {
        assert_eq!(
            encrypted_link("https://up.example.org/a/b%20c.png", "00ff").unwrap(),
            "aesgcm://up.example.org/a/b%20c.png#00ff"
        );
        assert!(encrypted_link("http://up.example.org/a", "00").is_err());
    }

    /// Serves `body` once, and gives its address.
    fn serve(body: &'static [u8]) -> String {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        });
        format!("http://{address}/clip.mp4")
    }

    #[tokio::test]
    async fn only_a_file_in_the_clear_can_be_used_early() {
        let (key, sealed) = {
            let (data, key) = caelum_omemo::payload::seal_file(b"contents");
            (key, &*data.leak())
        };
        let clear = Remote::link(serve(b"contents"));
        let encrypted = Remote {
            key: Some(key),
            ..Remote::link(serve(sealed))
        };
        for (remote, early) in [(clear, true), (encrypted, false)] {
            let (sender, received) = async_channel::unbounded();
            let account = caelum_core::AccountId::generate(caelum_core::Protocol::Xmpp);
            let events = caelum_core::EventSink::new(account, sender);
            let watch = Watch {
                download: Download::new(
                    events,
                    caelum_core::ConversationId("bo@example.org".into()),
                    "m1".into(),
                ),
                early: Some("clip.part".into()),
            };
            let data = download_watched(&client(), &remote, watch).await.unwrap();
            assert_eq!(*data, b"contents");
            let arriving = std::iter::from_fn(|| received.try_recv().ok()).any(|(_, e)| {
                matches!(e, caelum_core::BackendEvent::Media(MediaEvent::Arriving { file, .. })
                    if file.size() == Some(8))
            });
            assert_eq!(arriving, early);
        }
    }

    #[test]
    fn a_file_is_checked_and_loses_its_padding() {
        let algo = tokio_xmpp::parsers::hashes::Algo::Sha_256;
        let remote = Remote {
            hash: sharing::hash(b"contents", &algo),
            ..Remote::link("https://up.example.org/a")
        };
        assert!(check(b"contents", &remote).is_ok());
        assert!(check(b"other contents", &remote).is_err());
        let (data, key) = caelum_omemo::payload::seal_file(b"contents\0\0\0");
        assert_eq!(decrypt(&data, &key, Some(8)).unwrap(), b"contents");
        assert_eq!(decrypt(&data, &key, Some(100)).unwrap().len(), 11);
    }
}
