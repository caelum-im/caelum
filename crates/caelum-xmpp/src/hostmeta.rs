// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! A domain's XMPP services over WebSocket and BOSH, from its host-meta
//! file (XEP-0156): `/.well-known/host-meta.json`, or the XRD document at
//! `/.well-known/host-meta`. Only HTTPS is asked and only `wss://` and
//! `https://` services are taken, so the domain's certificate vouches for
//! them as it does for SRV records' targets.

use std::time::Duration;

use reqwest::Url;
use tokio_xmpp::minidom::Element;

const WEBSOCKET: &str = "urn:xmpp:alt-connections:websocket";
const BOSH: &str = "urn:xmpp:alt-connections:xbosh";
const XRD_NS: &str = "http://docs.oasis-open.org/ns/xri/xrd-1.0";
/// Host-meta files are small; a larger answer is something else.
const LIMIT: usize = 64 * 1024;

#[derive(Debug, Default, PartialEq)]
pub struct Services {
    pub websocket: Vec<Url>,
    pub bosh: Vec<Url>,
}

/// The services `domain` (ASCII) announces, if any.
pub async fn lookup(domain: &str) -> Services {
    lookup_at(&format!("https://{domain}")).await
}

/// The services announced at `origin`, such as `https://example.org`.
async fn lookup_at(origin: &str) -> Services {
    let http = crate::media::client();
    for (file, parse) in [
        (
            "host-meta.json",
            parse_json as fn(&str) -> Vec<(String, String)>,
        ),
        ("host-meta", parse_xrd),
    ] {
        let url = format!("{origin}/.well-known/{file}");
        match fetch(&http, &url).await {
            Ok(text) => {
                let services = services(parse(&text));
                if services != Services::default() {
                    return services;
                }
            }
            Err(e) => log::debug!("no {url}: {e:#}"),
        }
    }
    Services::default()
}

async fn fetch(http: &reqwest::Client, url: &str) -> anyhow::Result<String> {
    let response = http
        .get(url)
        .timeout(Duration::from_secs(10))
        .send()
        .await?
        .error_for_status()?;
    anyhow::ensure!(
        response.content_length().unwrap_or(0) <= LIMIT as u64,
        "too large"
    );
    let bytes = response.bytes().await?;
    anyhow::ensure!(bytes.len() <= LIMIT, "too large");
    Ok(String::from_utf8(bytes.to_vec())?)
}

fn services(links: Vec<(String, String)>) -> Services {
    let mut services = Services::default();
    for (rel, href) in links {
        let Ok(url) = Url::parse(&href) else { continue };
        match (rel.as_str(), url.scheme()) {
            (WEBSOCKET, "wss") => services.websocket.push(url),
            (BOSH, "https") => services.bosh.push(url),
            _ => {}
        }
    }
    services
}

fn parse_json(text: &str) -> Vec<(String, String)> {
    #[derive(serde::Deserialize)]
    struct HostMeta {
        #[serde(default)]
        links: Vec<Link>,
    }
    #[derive(serde::Deserialize)]
    struct Link {
        rel: Option<String>,
        href: Option<String>,
    }
    serde_json::from_str::<HostMeta>(text)
        .map(|meta| {
            meta.links
                .into_iter()
                .filter_map(|link| Some((link.rel?, link.href?)))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_xrd(text: &str) -> Vec<(String, String)> {
    let Ok(xrd) = text.parse::<Element>() else {
        return Vec::new();
    };
    if !xrd.is("XRD", XRD_NS) {
        return Vec::new();
    }
    xrd.children()
        .filter(|link| link.is("Link", XRD_NS))
        .filter_map(|link| Some((link.attr("rel")?.to_owned(), link.attr("href")?.to_owned())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads what the test server of the live tests announces. Like them,
    /// it needs that server; see `tests/xmpp_live.rs`.
    #[tokio::test]
    #[ignore = "needs the test XMPP server"]
    async fn live_lookup() {
        let services = lookup_at("https://localhost:5443").await;
        assert_eq!(services.websocket[0].as_str(), "wss://localhost:5443/ws");
        assert_eq!(services.bosh[0].as_str(), "https://localhost:5443/bosh");
        let http = crate::media::client();
        let xrd = fetch(&http, "https://localhost:5443/.well-known/host-meta")
            .await
            .unwrap();
        assert_eq!(super::services(parse_xrd(&xrd)), services);
    }

    #[test]
    fn reads_both_formats() {
        let json = r#"{"links": [
            {"rel": "urn:xmpp:alt-connections:websocket", "href": "wss://example.org/xmpp-websocket"},
            {"rel": "urn:xmpp:alt-connections:websocket", "href": "ws://example.org/insecure"},
            {"rel": "urn:xmpp:alt-connections:xbosh", "href": "https://example.org/http-bind"},
            {"rel": "lrdd", "template": "x"}
        ]}"#;
        let services = services(parse_json(json));
        assert_eq!(services.websocket.len(), 1);
        assert_eq!(services.bosh[0].as_str(), "https://example.org/http-bind");

        let xrd = "<?xml version='1.0' encoding='utf-8'?>\
            <XRD xmlns='http://docs.oasis-open.org/ns/xri/xrd-1.0'>\
            <Link rel='urn:xmpp:alt-connections:xbosh' href='https://example.org/bosh'/>\
            <Link rel='urn:xmpp:alt-connections:xbosh' href='http://example.org/bosh'/>\
            </XRD>";
        let services = super::services(parse_xrd(xrd));
        assert!(services.websocket.is_empty());
        assert_eq!(services.bosh.len(), 1);
        assert!(parse_xrd("<html/>").is_empty());
    }
}
