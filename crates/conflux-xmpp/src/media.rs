//! HTTP for shared files: downloading the links of Out of Band Data
//! (XEP-0066) messages and uploading to HTTP File Upload (XEP-0363) slots.
//! Files shared in encrypted chats are encrypted before upload and shared
//! as `aesgcm://` links whose fragment holds the key (XEP-0454).

use anyhow::{Result, anyhow, bail};

/// The HTTP client for one account.
#[cfg(not(target_family = "wasm"))]
pub fn client() -> reqwest::Client {
    let builder = reqwest::Client::builder()
        .user_agent("Conflux")
        .connect_timeout(std::time::Duration::from_secs(20));
    // Trusts what the XMPP connection trusts: the authorities the platform
    // gives (Android), or else the platform's verifier.
    let builder = match conflux_core::tls::trusted_certificates() {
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

/// Downloads a shared file, decrypting an `aesgcm://` one. With a
/// `limit`, larger files fail early.
pub async fn download(client: &reqwest::Client, url: &str, limit: Option<u64>) -> Result<Vec<u8>> {
    if let Some(rest) = url.strip_prefix("aesgcm://") {
        let (location, fragment) = rest
            .split_once('#')
            .ok_or_else(|| anyhow!("the encrypted file's link has no key"))?;
        let data = fetch(client, &format!("https://{location}"), limit).await?;
        return conflux_omemo::payload::open_file(&data, fragment)
            .map_err(|_| anyhow!("the file could not be decrypted"));
    }
    fetch(client, url, limit).await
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
}
