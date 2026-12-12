//! An XMPP connector that reports connection attempts.
//!
//! tokio-xmpp's client reconnects on its own and retries every failure,
//! including DNS errors and rejected passwords, without telling the
//! application. Wrapping the connector lets the session see each attempt:
//! a connect error is reported as is, and a new attempt that starts before
//! the stream went online means the previous one failed after connecting,
//! in SASL authentication or resource binding.

use hickory_resolver::{TokioResolver, proto::rr::RData};
use sasl::common::ChannelBinding;
use tokio::sync::mpsc;
use tokio_xmpp::connect::{
    DirectTlsServerConnector, DnsConfig, ServerConnector, StartTlsServerConnector,
};
use tokio_xmpp::jid::Jid;
use tokio_xmpp::xmlstream::{PendingFeaturesRecv, Timeouts};

/// What a connection attempt reported to the session.
#[derive(Debug)]
pub enum Attempt {
    /// An attempt is starting.
    Started,
    /// DNS, TCP, TLS or the stream header failed.
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct ReportingConnector {
    override_server: Option<Endpoint>,
    attempts: mpsc::UnboundedSender<Attempt>,
}

impl ReportingConnector {
    pub fn new(server: &str) -> anyhow::Result<(Self, mpsc::UnboundedReceiver<Attempt>)> {
        let (attempts, rx) = mpsc::unbounded_channel();
        let connector = Self {
            override_server: (!server.is_empty())
                .then(|| Endpoint::parse(server))
                .transpose()?,
            attempts,
        };
        Ok((connector, rx))
    }
}

impl ServerConnector for ReportingConnector {
    type Stream = <StartTlsServerConnector as ServerConnector>::Stream;

    async fn connect(
        &self,
        jid: &Jid,
        ns: &'static str,
        timeouts: Timeouts,
    ) -> Result<(PendingFeaturesRecv<Self::Stream>, ChannelBinding), tokio_xmpp::Error> {
        if self.attempts.is_closed() {
            // The session is gone, but tokio-xmpp's reconnect loop only
            // stops after a successful connect. Park it instead of letting
            // it retry forever.
            return std::future::pending().await;
        }
        let _ = self.attempts.send(Attempt::Started);
        let result = async {
            let targets = match &self.override_server {
                Some(server) => vec![server.clone()],
                None => discover(jid.domain().as_str()).await?,
            };
            let mut last = tokio_xmpp::Error::Disconnected;
            for target in targets {
                // The JID domain remains the TLS identity even for SRV targets
                // and host overrides. Only the socket address changes.
                let dns = DnsConfig::no_srv(&target.host, target.port);
                let attempt = async {
                    if target.direct {
                        DirectTlsServerConnector(dns)
                            .connect(jid, ns, timeouts)
                            .await
                    } else {
                        StartTlsServerConnector(dns)
                            .connect(jid, ns, timeouts)
                            .await
                    }
                };
                last = match tokio::time::timeout(std::time::Duration::from_secs(15), attempt).await
                {
                    Ok(Ok(stream)) => return Ok(stream),
                    Ok(Err(error)) => error,
                    Err(_) => std::io::Error::from(std::io::ErrorKind::TimedOut).into(),
                };
            }
            Err(last)
        }
        .await;
        if let Err(e) = &result {
            let _ = self.attempts.send(Attempt::Failed(describe(e, jid)));
        }
        result
    }
}

fn describe(error: &tokio_xmpp::Error, jid: &Jid) -> String {
    use tokio_xmpp::Error;
    match error {
        // The resolver's errors are only Debug-formatted, and verbosely.
        Error::DnsNet(_) | Error::DnsProto(_) | Error::Idna => {
            format!("cannot find an XMPP server for {}", jid.domain())
        }
        Error::Io(e) => format!("cannot reach the server: {e}"),
        other => other.to_string(),
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Endpoint {
    host: String,
    port: u16,
    direct: bool,
}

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

struct Service {
    priority: u16,
    weight: u16,
    target: Endpoint,
}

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
