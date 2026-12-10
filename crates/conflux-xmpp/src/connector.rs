//! A STARTTLS connector that reports connection attempts.
//!
//! tokio-xmpp's client reconnects on its own and retries every failure,
//! including DNS errors and rejected passwords, without telling the
//! application. Wrapping the connector lets the session see each attempt:
//! a connect error is reported as is, and a new attempt that starts before
//! the stream went online means the previous one failed after connecting,
//! in SASL authentication or resource binding.

use sasl::common::ChannelBinding;
use tokio::sync::mpsc;
use tokio_xmpp::connect::{DnsConfig, ServerConnector, StartTlsServerConnector};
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
    inner: StartTlsServerConnector,
    attempts: mpsc::UnboundedSender<Attempt>,
}

impl ReportingConnector {
    pub fn new(dns: DnsConfig) -> (Self, mpsc::UnboundedReceiver<Attempt>) {
        let (attempts, rx) = mpsc::unbounded_channel();
        let connector = Self {
            inner: StartTlsServerConnector::from(dns),
            attempts,
        };
        (connector, rx)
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
        let result = self.inner.connect(jid, ns, timeouts).await;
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
