//! HTTP for shared files: downloading the links of Out of Band Data
//! (XEP-0066) messages and uploading to HTTP File Upload (XEP-0363) slots.
//! Files shared in encrypted chats are encrypted before upload and shared
//! as `aesgcm://` links whose fragment holds the key (XEP-0454), and with
//! what is known about them (see `sharing`).

use anemo_omemo::payload::{FileKey, open_file};
use anyhow::{Result, anyhow, bail};

use crate::sharing::{self, Remote};

/// The HTTP client for one account.
#[cfg(not(target_family = "wasm"))]
pub fn client() -> reqwest::Client {
    let builder = reqwest::Client::builder()
        .user_agent("Anemo")
        .connect_timeout(std::time::Duration::from_secs(20));
    // Trusts what the XMPP connection trusts: the authorities the platform
    // gives (Android), or else the platform's verifier.
    let builder = match anemo_core::tls::trusted_certificates() {
        Some(trusted) => builder.tls_certs_only(
            trusted
                .iter()
                .filter_map(|der| reqwest::Certificate::from_der(der).ok()),
        ),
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

/// Downloads a shared file, decrypts an encrypted one, and checks that it
/// is the one shared, where that can be told. With a `limit`, larger files
/// fail early.
pub async fn download(
    client: &reqwest::Client,
    remote: &Remote,
    limit: Option<u64>,
) -> Result<Vec<u8>> {
    if remote.size.zip(limit).is_some_and(|(size, max)| size > max) {
        bail!("the file is too large to preview");
    }
    let data = if let Some(rest) = remote.url.strip_prefix("aesgcm://") {
        let (location, fragment) = rest
            .split_once('#')
            .ok_or_else(|| anyhow!("the encrypted file's link has no key"))?;
        let key = FileKey::from_fragment(fragment)
            .map_err(|_| anyhow!("the encrypted file's link has no key"))?;
        let data = fetch(client, &format!("https://{location}"), limit).await?;
        decrypt(&data, &key, None)?
    } else {
        let data = fetch(client, &remote.url, limit).await?;
        match &remote.key {
            Some(key) => decrypt(&data, key, remote.size)?,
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

async fn fetch(client: &reqwest::Client, url: &str, limit: Option<u64>) -> Result<Vec<u8>> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        bail!("not a web address: {url}");
    }
    let response = client.get(url).send().await?.error_for_status()?;
    let too_big = |size: u64| limit.is_some_and(|limit| size > limit);
    if response.content_length().is_some_and(too_big) {
        bail!("the file is too large to preview");
    }
    let mut bytes = Vec::new();
    let mut body = Chunks::new(response);
    while let Some(chunk) = body.next().await? {
        bytes.extend_from_slice(&chunk);
        if too_big(bytes.len() as u64) {
            bail!("the file is too large to preview");
        }
    }
    Ok(bytes)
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

    #[test]
    fn a_file_is_checked_and_loses_its_padding() {
        let algo = tokio_xmpp::parsers::hashes::Algo::Sha_256;
        let remote = Remote {
            hash: sharing::hash(b"contents", &algo),
            ..Remote::link("https://up.example.org/a")
        };
        assert!(check(b"contents", &remote).is_ok());
        assert!(check(b"other contents", &remote).is_err());
        let (data, key) = anemo_omemo::payload::seal_file(b"contents\0\0\0");
        assert_eq!(decrypt(&data, &key, Some(8)).unwrap(), b"contents");
        assert_eq!(decrypt(&data, &key, Some(100)).unwrap().len(), 11);
    }
}
