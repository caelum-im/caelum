// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! An XMPP connector that reports connection attempts.
//!
//! tokio-xmpp's client reconnects on its own and retries every failure,
//! including DNS errors and rejected passwords, without telling the
//! application. Wrapping the connector lets the session see each attempt:
//! a connect error is reported as is, and a new attempt that starts before
//! the stream went online means the previous one failed after connecting,
//! in SASL authentication or resource binding.
//!
//! Besides TCP (STARTTLS or direct TLS), it connects over WebSocket or
//! BOSH: to the URL given as the server, or, when every TCP target fails,
//! to the services the domain's host-meta file announces (XEP-0156).
//!
//! The browser has no TCP: there it connects only over WebSocket or BOSH,
//! to the URL given or to those host-meta announces.

use std::sync::{Arc, Mutex};

#[cfg(not(target_family = "wasm"))]
use hickory_resolver::{TokioResolver, proto::rr::RData};
use reqwest::Url;
use sasl::common::ChannelBinding;
use tokio::sync::mpsc;
use tokio_xmpp::FastToken;
use tokio_xmpp::connect::{AsyncReadAndWrite, ServerConnector};
#[cfg(not(target_family = "wasm"))]
use tokio_xmpp::connect::{DirectTlsServerConnector, DnsConfig, StartTlsServerConnector};
use tokio_xmpp::jid::Jid;
use tokio_xmpp::xmlstream::{PendingFeaturesRecv, Timeouts};

use crate::{bosh, hostmeta, websocket};

/// What a connection attempt reported to the session.
#[derive(Debug)]
pub enum Attempt {
    /// An attempt is starting.
    Started,
    /// DNS, TCP, TLS, HTTP or the stream header failed.
    Failed(String),
    /// The server gave a token to sign in with from now on (XEP-0484), or
    /// refused the last one.
    Token(Option<FastToken>),
}

/// Every transport's stream, as tokio-xmpp reads and writes it.
pub type Transport = Box<dyn AsyncReadAndWrite + Send + 'static>;

#[derive(Clone, Debug)]
pub struct ReportingConnector {
    override_server: Option<Target>,
    attempts: mpsc::UnboundedSender<Attempt>,
    /// A WebSocket or BOSH service host-meta gave that connected, tried
    /// first from then on, before TCP that failed for it to be needed.
    fallback: Arc<Mutex<Option<Target>>>,
}

impl ReportingConnector {
    pub fn new(server: &str) -> anyhow::Result<(Self, mpsc::UnboundedReceiver<Attempt>)> {
        let (attempts, rx) = mpsc::unbounded_channel();
        let connector = Self {
            override_server: (!server.is_empty())
                .then(|| Target::parse(server))
                .transpose()?,
            attempts,
            fallback: Arc::default(),
        };
        Ok((connector, rx))
    }

    /// Where attempts are reported.
    pub fn attempts(&self) -> mpsc::UnboundedSender<Attempt> {
        self.attempts.clone()
    }
}

/// How long one target may take to connect.
const ATTEMPT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

impl ServerConnector for ReportingConnector {
    type Stream = Transport;

    async fn connect(
        &self,
        jid: &Jid,
        ns: &'static str,
        timeouts: Timeouts,
    ) -> Result<(PendingFeaturesRecv<Self::Stream>, ChannelBinding), tokio_xmpp::Error> {
        #[cfg(not(target_family = "wasm"))]
        {
            self.attempt(jid, ns, timeouts).await
        }
        // The browser's futures cannot leave its thread, while tokio-xmpp
        // wants this one `Send`: the attempt runs as a task of its own.
        #[cfg(target_family = "wasm")]
        {
            let (connector, jid) = (self.clone(), jid.clone());
            caelum_core::rt::spawn(async move { connector.attempt(&jid, ns, timeouts).await })
                .await
                .unwrap_or(Err(tokio_xmpp::Error::Disconnected))
        }
    }
}

impl ReportingConnector {
    async fn attempt(
        &self,
        jid: &Jid,
        ns: &'static str,
        timeouts: Timeouts,
    ) -> Result<(PendingFeaturesRecv<Transport>, ChannelBinding), tokio_xmpp::Error> {
        if self.attempts.is_closed() {
            // The session is gone, but tokio-xmpp's reconnect loop only
            // stops after a successful connect. Park it instead of letting
            // it retry forever.
            return std::future::pending().await;
        }
        let _ = self.attempts.send(Attempt::Started);
        let result = async {
            let remembered = self.fallback.lock().unwrap().clone();
            let mut targets = match &self.override_server {
                Some(server) => vec![server.clone()],
                None => {
                    #[allow(unused_mut)]
                    let mut targets: Vec<_> = remembered.into_iter().collect();
                    #[cfg(not(target_family = "wasm"))]
                    for endpoint in discover(jid.domain().as_str()).await? {
                        targets.push(Target::Tcp(endpoint));
                    }
                    targets
                }
            };
            let mut tried = Vec::new();
            let mut last = tokio_xmpp::Error::Disconnected;
            let mut looked_up = self.override_server.is_some();
            loop {
                let Some(target) = targets.first().cloned() else {
                    if looked_up {
                        return Err(last);
                    }
                    // Every TCP target failed: perhaps only HTTPS gets
                    // through here. Look for WebSocket, then BOSH.
                    looked_up = true;
                    let domain = idna::domain_to_ascii(jid.domain().as_str()).map_err(|_| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "the address's domain is not a valid name",
                        )
                    })?;
                    let services = hostmeta::lookup(&domain).await;
                    targets.extend(services.websocket.into_iter().map(Target::WebSocket));
                    targets.extend(services.bosh.into_iter().map(Target::Bosh));
                    targets.retain(|t| !tried.contains(t));
                    continue;
                };
                targets.remove(0);
                if tried.contains(&target) {
                    continue;
                }
                tried.push(target.clone());
                log::debug!("connecting to {target}");
                last = match caelum_core::rt::time::timeout(
                    ATTEMPT_TIMEOUT,
                    target.connect(jid, ns, timeouts),
                )
                .await
                {
                    Ok(Ok(stream)) => {
                        if self.override_server.is_none() && !target.is_tcp() {
                            *self.fallback.lock().unwrap() = Some(target);
                        }
                        return Ok(stream);
                    }
                    Ok(Err(error)) => {
                        log::debug!("{target}: {error}");
                        error
                    }
                    Err(_) => std::io::Error::from(std::io::ErrorKind::TimedOut).into(),
                };
            }
        }
        .await;
        if let Err(e) = &result {
            let _ = self.attempts.send(Attempt::Failed(describe(e, jid)));
        }
        result
    }
}

/// Where and how to connect.
#[derive(Clone, Debug, PartialEq)]
enum Target {
    /// STARTTLS or direct TLS (RFC 6120, XEP-0368).
    #[cfg(not(target_family = "wasm"))]
    Tcp(Endpoint),
    /// XMPP over WebSocket (RFC 7395).
    WebSocket(Url),
    /// XMPP over BOSH (XEP-0206).
    Bosh(Url),
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(not(target_family = "wasm"))]
            Self::Tcp(e) if e.direct => write!(f, "xmpps://{}:{}", e.host, e.port),
            #[cfg(not(target_family = "wasm"))]
            Self::Tcp(e) => write!(f, "{}:{}", e.host, e.port),
            Self::WebSocket(url) | Self::Bosh(url) => write!(f, "{url}"),
        }
    }
}

impl Target {
    /// What the Server field gives: `host[:port]`, `xmpps://host[:port]`,
    /// or the URL of a WebSocket (`wss://`) or BOSH (`https://`) service.
    fn parse(server: &str) -> anyhow::Result<Self> {
        let server = server.trim();
        let url = || Url::parse(server).map_err(|e| anyhow::anyhow!("Invalid server URL: {e}"));
        if server.starts_with("wss://") {
            Ok(Self::WebSocket(url()?))
        } else if server.starts_with("https://") {
            Ok(Self::Bosh(url()?))
        } else if server.starts_with("ws://") || server.starts_with("http://") {
            anyhow::bail!("Unencrypted connections are not supported; use wss:// or https://")
        } else {
            #[cfg(not(target_family = "wasm"))]
            return Endpoint::parse(server).map(Self::Tcp);
            #[cfg(target_family = "wasm")]
            anyhow::bail!(
                "In the browser, enter the server's WebSocket (wss://) or BOSH (https://) \
                 address, or leave Server blank"
            )
        }
    }

    fn is_tcp(&self) -> bool {
        #[cfg(not(target_family = "wasm"))]
        return matches!(self, Self::Tcp(_));
        #[cfg(target_family = "wasm")]
        false
    }

    async fn connect(
        &self,
        jid: &Jid,
        ns: &'static str,
        timeouts: Timeouts,
    ) -> Result<(PendingFeaturesRecv<Transport>, ChannelBinding), tokio_xmpp::Error> {
        Ok(match self {
            #[cfg(not(target_family = "wasm"))]
            Self::Tcp(target) => {
                // The JID domain remains the TLS identity even for SRV
                // targets and host overrides. Only the socket address
                // changes.
                let dns = DnsConfig::no_srv(&target.host, target.port);
                if target.direct {
                    let (stream, binding) = DirectTlsServerConnector(dns)
                        .connect(jid, ns, timeouts)
                        .await?;
                    (stream.box_stream(), binding)
                } else {
                    let (stream, binding) = StartTlsServerConnector(dns)
                        .connect(jid, ns, timeouts)
                        .await?;
                    (stream.box_stream(), binding)
                }
            }
            // TLS for these often ends at a proxy in front of the XMPP
            // server, which could not check a channel binding.
            Self::WebSocket(url) => (
                websocket::connect(url, jid, ns, timeouts)
                    .await?
                    .box_stream(),
                ChannelBinding::None,
            ),
            Self::Bosh(url) => (
                bosh::connect(url, jid, ns, timeouts).await?.box_stream(),
                ChannelBinding::None,
            ),
        })
    }
}

#[cfg_attr(target_family = "wasm", allow(unused_variables))]
fn describe(error: &tokio_xmpp::Error, jid: &Jid) -> String {
    use tokio_xmpp::Error;
    match error {
        // The resolver's errors are only Debug-formatted, and verbosely.
        #[cfg(not(target_family = "wasm"))]
        Error::DnsNet(_) | Error::DnsProto(_) | Error::Idna => {
            format!("cannot find an XMPP server for {}", jid.domain())
        }
        Error::Io(e) => format!("cannot reach the server: {e}"),
        other => other.to_string(),
    }
}

#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Debug, PartialEq)]
struct Endpoint {
    host: String,
    port: u16,
    direct: bool,
}

#[cfg(not(target_family = "wasm"))]
impl Endpoint {
    fn parse(server: &str) -> anyhow::Result<Self> {
        let direct = server.starts_with("xmpps://");
        let address = server.strip_prefix("xmpps://").unwrap_or(server);
        let default = if direct { 5223 } else { 5222 };
        let (host, port) = if let Ok(socket) = address.parse::<std::net::SocketAddr>() {
            (socket.ip().to_string(), socket.port())
        } else if let Ok(ip) = address.parse::<std::net::IpAddr>() {
            (ip.to_string(), default)
        } else if let Some((host, port)) = address.rsplit_once(':') {
            (
                host.to_owned(),
                port.parse()
                    .map_err(|_| anyhow::anyhow!("Invalid XMPP port"))?,
            )
        } else {
            (address.to_owned(), default)
        };
        anyhow::ensure!(
            !host.is_empty() && !host.contains('/') && port != 0,
            "Invalid XMPP server"
        );
        Ok(Self { host, port, direct })
    }
}

#[cfg(not(target_family = "wasm"))]
struct Service {
    priority: u16,
    weight: u16,
    target: Endpoint,
}

#[cfg(not(target_family = "wasm"))]
/// XEP-0368 combines the two sets of records before applying RFC 2782.
/// A service explicitly disabled with a dot must not trigger a port guess.
async fn discover(domain: &str) -> Result<Vec<Endpoint>, tokio_xmpp::Error> {
    let host = idna::domain_to_ascii(domain)?;
    let mut services = Vec::new();
    let mut advertised = false;
    if host.parse::<std::net::IpAddr>().is_err() {
        let resolver = TokioResolver::builder_tokio()?.build()?;
        let (start, direct) = tokio::join!(
            resolver.srv_lookup(format!("_xmpp-client._tcp.{host}.")),
            resolver.srv_lookup(format!("_xmpps-client._tcp.{host}."))
        );
        for (direct, lookup) in [(false, start), (true, direct)] {
            let Ok(lookup) = lookup else { continue };
            for answer in lookup.answers() {
                let RData::SRV(ref srv) = answer.data else {
                    continue;
                };
                advertised = true;
                if srv.target.is_root() || srv.port == 0 {
                    continue;
                }
                services.push(Service {
                    priority: srv.priority,
                    weight: srv.weight,
                    target: Endpoint {
                        host: srv.target.to_ascii(),
                        port: srv.port,
                        direct,
                    },
                });
            }
        }
    }
    if !advertised {
        return Ok(vec![Endpoint {
            host,
            port: 5222,
            direct: false,
        }]);
    }
    Ok(order(services, || getrandom::u64().unwrap_or_default()))
}

#[cfg(not(target_family = "wasm"))]
fn order(mut services: Vec<Service>, mut draw: impl FnMut() -> u64) -> Vec<Endpoint> {
    services.sort_by_key(|s| (s.priority, s.weight));
    let mut targets = Vec::with_capacity(services.len());
    while let Some(first) = services.first() {
        let n = services.partition_point(|s| s.priority == first.priority);
        let group = &services[..n];
        let total: u64 = group.iter().map(|s| u64::from(s.weight)).sum();
        let index = if total == 0 {
            draw() as usize % n
        } else {
            let mut ticket = draw() % (total + 1);
            group
                .iter()
                .position(|s| {
                    ticket = ticket.saturating_sub(u64::from(s.weight));
                    ticket == 0
                })
                .unwrap()
        };
        targets.push(services.remove(index).target);
    }
    targets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_urls() {
        assert!(matches!(
            Target::parse("wss://example.org/ws").unwrap(),
            Target::WebSocket(_)
        ));
        assert!(matches!(
            Target::parse("https://example.org/http-bind").unwrap(),
            Target::Bosh(_)
        ));
        assert!(Target::parse("ws://example.org/ws").is_err());
        assert!(Target::parse("http://example.org/http-bind").is_err());
        assert!(Target::parse("wss://").is_err());
        assert!(matches!(
            Target::parse("example.org").unwrap(),
            Target::Tcp(_)
        ));
    }

    #[test]
    fn explicit_transport() {
        assert_eq!(Endpoint::parse("xmpps://host").unwrap().port, 5223);
        assert!(Endpoint::parse("xmpps://host:443").unwrap().direct);
        assert!(!Endpoint::parse("host:5223").unwrap().direct);
        assert_eq!(Endpoint::parse("host").unwrap().port, 5222);
        assert!(Endpoint::parse("xmpps://:443").is_err());
    }

    #[test]
    fn both_services_share_priority_and_weight() {
        let service = |priority, weight, direct| Service {
            priority,
            weight,
            target: Endpoint {
                host: "host".into(),
                port: priority,
                direct,
            },
        };
        let records = || {
            vec![
                service(20, 50, true),
                service(10, 2, false),
                service(10, 5, true),
            ]
        };
        let ordered = order(records(), || 3);
        assert!(ordered[0].direct);
        assert!(!ordered[1].direct);
        assert_eq!(ordered[2].port, 20);
        assert!(!order(records(), || 1)[0].direct);
    }
}
