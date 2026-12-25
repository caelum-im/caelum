use alloc::borrow::Cow;
use core::str::FromStr;
use futures::{SinkExt, StreamExt};
use sasl::client::mechanisms::{Plain, Scram};
use sasl::client::Mechanism;
use sasl::common::scram::{Sha1, Sha256};
use sasl::common::{ChannelBinding, Credentials};
use std::collections::BTreeSet;
use std::io;
use tokio::io::{AsyncBufRead, AsyncWrite};
use xmpp_parsers::{
    jid::Jid,
    ns,
    sasl::{Auth, Mechanism as XMPPMechanism, Nonza, Response},
    sasl_cb::{self, SaslChannelBinding},
    stream_features::StreamFeatures,
};

use crate::{
    client::sasl2::{self, Negotiated, Sasl2},
    connect::ServerConnector,
    error::{AuthError, Error, ProtocolError},
    stanzastream::Resumption,
    xmlstream::{
        xmpp::XmppStreamElement, InitiatingStream, ReadError, StreamHeader, Timeouts, XmppStream,
    },
};

/// Run the authentication handshake on a given stream.
///
/// Uses the given `sasl_mechanisms` and `creds` to perform the full
/// authentication handshake. As authentication ends with a stream reset,
/// this returns the `stream` as [`InitiatingStream`] on success.
pub async fn auth<S: AsyncBufRead + AsyncWrite + Unpin>(
    stream: XmppStream<S>,
    sasl_mechanisms: BTreeSet<String>,
    creds: Credentials,
) -> Result<InitiatingStream<S>, Error> {
    auth_binding(stream, sasl_mechanisms, None, creds).await
}

/// The mechanisms `offered` that `creds` can be used with, best first
/// (Caelum patch). SCRAM is also used without channel binding, where the
/// server does not offer it with the connection's type. ANONYMOUS never is:
/// it would sign in as someone else than the user asked for.
pub(crate) fn password_mechanisms(
    creds: Credentials,
    server_binding: Option<&SaslChannelBinding>,
    offered: &dyn Fn(&str) -> bool,
) -> Vec<Box<dyn Mechanism + Send + Sync>> {
    let with = |binding| creds.clone().with_channel_binding(binding);
    let binding = &creds.channel_binding;
    let kind = match binding {
        ChannelBinding::TlsExporter(_) => Some(sasl_cb::Type::TlsExporter),
        ChannelBinding::TlsUnique(_) => Some(sasl_cb::Type::TlsUnique),
        ChannelBinding::None | ChannelBinding::Unsupported => None,
    };
    let bound = kind
        .as_ref()
        .is_some_and(|kind| server_binding.is_none_or(|s| s.types.contains(kind)))
        .then(|| with(binding.clone()));
    // Without it, tell the server that it was not seen offering any, so
    // that it notices if someone took its offer away (RFC 5802).
    let offers_any = offered("SCRAM-SHA-256-PLUS") || offered("SCRAM-SHA-1-PLUS");
    let unbound = with(match kind {
        Some(_) if !offers_any => ChannelBinding::Unsupported,
        _ => ChannelBinding::None,
    });

    let mut mechanisms: Vec<Box<dyn Mechanism + Send + Sync>> = Vec::new();
    for creds in bound.into_iter().chain([unbound]) {
        if let Ok(scram) = Scram::<Sha256>::from_credentials(creds.clone()) {
            mechanisms.push(Box::new(scram));
        }
        if let Ok(scram) = Scram::<Sha1>::from_credentials(creds) {
            mechanisms.push(Box::new(scram));
        }
    }
    if let Ok(plain) = Plain::from_credentials(creds.clone()) {
        mechanisms.push(Box::new(plain));
    }
    mechanisms.retain(|m| offered(m.name()));
    mechanisms
}

/// Like [`auth`], with the channel bindings the server names (Caelum patch).
async fn auth_binding<S: AsyncBufRead + AsyncWrite + Unpin>(
    mut stream: XmppStream<S>,
    sasl_mechanisms: BTreeSet<String>,
    server_binding: Option<&SaslChannelBinding>,
    creds: Credentials,
) -> Result<InitiatingStream<S>, Error> {
    let mechanisms = password_mechanisms(creds, server_binding, &|name| {
        sasl_mechanisms.contains(name)
    });

    for mut mechanism in mechanisms {
        {
            let initial = mechanism.initial();
            let mechanism_name =
                XMPPMechanism::from_str(mechanism.name()).map_err(ProtocolError::Parsers)?;

            stream
                .send(&XmppStreamElement::Sasl(Nonza::Auth(Auth {
                    mechanism: mechanism_name,
                    data: initial,
                })))
                .await?;

            loop {
                match stream
                    .next()
                    .await
                    .map(|v| v.map(|v| v.into_read_error()).flatten())
                {
                    Some(Ok(XmppStreamElement::Sasl(sasl))) => match sasl {
                        Nonza::Challenge(challenge) => {
                            let response = mechanism
                                .response(&challenge.data)
                                .map_err(AuthError::Sasl)?;

                            // Send response and loop
                            stream
                                .send(&XmppStreamElement::Sasl(Nonza::Response(Response {
                                    data: response,
                                })))
                                .await?;
                        }
                        Nonza::Success(_) => return Ok(stream.initiate_reset()),
                        Nonza::Failure(failure) => {
                            return Err(Error::Auth(AuthError::Fail(failure.defined_condition)));
                        }
                        _ => {
                            // Ignore?!
                        }
                    },
                    Some(Ok(el)) => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "unexpected stream element during SASL negotiation: {:?}",
                                el
                            ),
                        )
                        .into())
                    }
                    Some(Err(ReadError::HardError(e))) => return Err(e.into()),
                    Some(Err(ReadError::ParseError(e))) => {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, e).into())
                    }
                    Some(Err(ReadError::SoftTimeout)) => {
                        // We cannot do anything about soft timeouts here...
                    }
                    Some(Err(ReadError::StreamFooterReceived)) | None => {
                        return Err(Error::Disconnected)
                    }
                }
            }
        }
    }

    Err(AuthError::NoMechanism.into())
}

/// A stream ready for use, its features, and what of the session was
/// negotiated already.
type SignedIn<S> = (StreamFeatures, XmppStream<S>, Option<Negotiated>);

/// Authenticate to an XMPP server, but do not bind a resource, unless
/// `sasl2` is given and the server lets that happen along with it, or
/// resumes `resumption` (Caelum patch).
pub(crate) async fn client_auth<C: ServerConnector>(
    server: C,
    jid: Jid,
    password: String,
    sasl2: Option<&Sasl2>,
    resumption: Option<&Resumption>,
    timeouts: Timeouts,
) -> Result<SignedIn<C::Stream>, Error> {
    let username = jid.node().unwrap().as_str();

    let (xmpp_stream, channel_binding) = server.connect(&jid, ns::JABBER_CLIENT, timeouts).await?;
    let (features, mut xmpp_stream) = xmpp_stream.recv_features().await?;

    let creds = Credentials::default()
        .with_username(username)
        .with_password(password)
        .with_channel_binding(channel_binding);
    if let Some((sasl2, offer)) = sasl2.zip(features.sasl2.as_ref()) {
        let (features, negotiated) = sasl2::authenticate(
            &mut xmpp_stream,
            &features,
            offer,
            username,
            creds,
            sasl2,
            resumption,
        )
        .await?;
        return Ok((features, xmpp_stream, negotiated));
    }
    // Authenticated (unspecified) stream
    let stream = auth_binding(
        xmpp_stream,
        features.sasl_mechanisms,
        features.sasl_cb.as_ref(),
        creds,
    )
    .await?;
    let stream = stream
        .send_header(StreamHeader {
            to: Some(Cow::Borrowed(jid.domain().as_str())),
            from: None,
            id: None,
        })
        .await?;
    let (features, stream) = stream.recv_features().await?;
    Ok((features, stream, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xmlstream::{accept_stream, initiate_stream};

    fn creds() -> Credentials {
        Credentials::default()
            .with_username("juliet")
            .with_password("secret")
            .with_channel_binding(ChannelBinding::None)
    }

    fn names(offered: &[&str]) -> Vec<String> {
        password_mechanisms(creds(), None, &|name| offered.contains(&name))
            .iter()
            .map(|m| m.name().to_owned())
            .collect()
    }

    #[test]
    fn a_password_is_never_left_unused() {
        assert_eq!(
            names(&["ANONYMOUS", "PLAIN", "SCRAM-SHA-1", "SCRAM-SHA-256"]),
            ["SCRAM-SHA-256", "SCRAM-SHA-1", "PLAIN"]
        );
        assert!(names(&["ANONYMOUS"]).is_empty());
    }

    /// Signing in as someone else than the user asked for would look like
    /// their account, but empty.
    #[tokio::test]
    async fn a_server_with_only_anonymous_sign_in_is_an_error() {
        let (client, server) = tokio::io::duplex(16384);
        let serving = tokio::spawn(async move {
            let server = tokio::io::BufReader::new(server);
            let stream = accept_stream(server, ns::JABBER_CLIENT, Timeouts::tight())
                .await
                .unwrap();
            let stream = stream.send_header(StreamHeader::default()).await.unwrap();
            let features = StreamFeatures {
                sasl_mechanisms: BTreeSet::from(["ANONYMOUS".to_owned()]),
                ..StreamFeatures::default()
            };
            let mut stream: XmppStream<_> = stream.send_features(&features).await.unwrap();
            // Whatever the client asks for, it gets.
            let mut asked = false;
            while let Some(Ok(XmppStreamElement::Sasl(Nonza::Auth(_)))) = stream
                .next()
                .await
                .map(|v| v.map(|v| v.into_read_error()).flatten())
            {
                asked = true;
                let success = Nonza::Success(xmpp_parsers::sasl::Success { data: Vec::new() });
                stream
                    .send(&XmppStreamElement::Sasl(success))
                    .await
                    .unwrap();
            }
            asked
        });
        let stream = initiate_stream(
            tokio::io::BufReader::new(client),
            ns::JABBER_CLIENT,
            StreamHeader::default(),
            Timeouts::tight(),
        )
        .await
        .unwrap();
        let (features, stream) = stream.recv_features().await.unwrap();
        let result = auth(stream, features.sasl_mechanisms, creds()).await;
        assert!(matches!(result, Err(Error::Auth(AuthError::NoMechanism))));
        drop(result);
        assert!(!serving.await.unwrap());
    }
}
