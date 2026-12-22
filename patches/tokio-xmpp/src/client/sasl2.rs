// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at http://mozilla.org/MPL/2.0/.

//! Signing in with Extensible SASL Profile (XEP-0388), together with
//! resuming (XEP-0198) or binding (XEP-0386) the session, and with a token
//! instead of the password (XEP-0484). The whole file is an Anemo patch.

use alloc::sync::Arc;
use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};
use futures::{SinkExt, StreamExt};
use sasl::client::{Mechanism, MechanismError};
use sasl::common::scram::{ScramProvider, Sha256};
use sasl::common::{ChannelBinding, Credentials};
use std::io;
use std::sync::Mutex;
use tokio::io::{AsyncBufRead, AsyncWrite};
use xmpp_parsers::{
    bind2::{BindQuery, Bound},
    carbons,
    fast::{FastQuery, RequestToken, Token},
    jid::Jid,
    minidom::Element,
    ns,
    sasl::DefinedCondition,
    sasl2::{Authenticate, Authentication, Failure, Response, UserAgent},
    sm,
    stream_features::StreamFeatures,
};

use crate::{
    client::login::password_mechanisms,
    error::{AuthError, Error},
    stanzastream::Resumption,
    xmlstream::{xmpp::XmppStreamElement, ReadError, Sasl2Nonza, XmppStream},
};

/// A token to sign in with instead of the password (XEP-0484). It is as
/// secret as the password.
#[derive(Clone, PartialEq, Eq)]
pub struct FastToken {
    /// The mechanism it is for.
    pub mechanism: String,

    /// The token itself.
    pub token: String,
}

impl fmt::Debug for FastToken {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("FastToken")
            .field("mechanism", &self.mechanism)
            .finish_non_exhaustive()
    }
}

type OnToken = dyn Fn(Option<&FastToken>) + Send + Sync;

/// What signing in with SASL2 takes besides the password. Clones share the
/// token, so that each connection uses the one the last received.
#[derive(Clone)]
pub struct Sasl2 {
    user_agent: UserAgent,
    tag: String,
    bind: Arc<AtomicBool>,
    token: Arc<Mutex<Option<FastToken>>>,
    on_token: Arc<OnToken>,
    /// Whether the server lets clients say they are inactive. It does not
    /// say so again when it resumes a stream.
    csi: Arc<AtomicBool>,
}

impl fmt::Debug for Sasl2 {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Sasl2").finish_non_exhaustive()
    }
}

impl Sasl2 {
    /// Signs in as `user_agent`, whose id must stay the same: the server
    /// keeps tokens for it. `tag` starts the resource of a session bound
    /// with Bind 2, which is only used while `bind` is set: the server then
    /// drops the messages it kept for the client, which must get them from
    /// the archive. `on_token` hears of each new token, to use in later
    /// processes, and with `None` that the server refused the last.
    pub fn new(
        user_agent: UserAgent,
        tag: String,
        bind: Arc<AtomicBool>,
        token: Option<FastToken>,
        on_token: Arc<OnToken>,
    ) -> Self {
        Self {
            user_agent,
            tag,
            bind,
            token: Arc::new(Mutex::new(token)),
            on_token,
            csi: Arc::default(),
        }
    }

    pub(crate) fn set_csi(&self, csi: bool) {
        self.csi.store(csi, Ordering::Release);
    }

    fn token(&self) -> Option<FastToken> {
        self.token.lock().unwrap().clone()
    }

    fn set_token(&self, token: Option<FastToken>) {
        (self.on_token)(token.as_ref());
        *self.token.lock().unwrap() = token;
    }
}

/// What was settled along with signing in, and needs no further
/// negotiation.
#[derive(Debug)]
pub enum Negotiated {
    /// The earlier stream was resumed.
    Resumed(sm::Resumed),

    /// A new session was bound.
    Bound {
        /// The address it is bound to.
        jid: Jid,

        /// Stream management, if the server enabled it.
        sm: Option<sm::Enabled>,
    },
}

/// The SASL-HT mechanisms (draft-schmaus-kitten-sasl-ht) for a token.
struct Ht {
    name: &'static str,
    username: String,
    token: String,
    binding: Vec<u8>,
}

impl Ht {
    const EXPORTER: &'static str = "HT-SHA-256-EXPR";
    const NONE: &'static str = "HT-SHA-256-NONE";

    /// The best mechanism the server offers that this connection can use.
    fn best(offered: &[String], binding: &ChannelBinding) -> Option<&'static str> {
        [Self::EXPORTER, Self::NONE]
            .into_iter()
            .filter(|name| offered.iter().any(|o| o == name))
            .find(|name| Self::binding(name, binding).is_some())
    }

    /// The channel binding data `name` signs, if this connection has it.
    fn binding(name: &str, binding: &ChannelBinding) -> Option<Vec<u8>> {
        match (name, binding) {
            (Self::NONE, _) => Some(Vec::new()),
            (Self::EXPORTER, ChannelBinding::TlsExporter(data)) => Some(data.clone()),
            _ => None,
        }
    }

    fn new(username: &str, token: FastToken, binding: &ChannelBinding) -> Option<Self> {
        Some(Self {
            name: [Self::EXPORTER, Self::NONE]
                .into_iter()
                .find(|name| *name == token.mechanism)?,
            username: username.to_owned(),
            binding: Self::binding(&token.mechanism, binding)?,
            token: token.token,
        })
    }

    fn sign(&self, role: &str) -> Vec<u8> {
        let data = [role.as_bytes(), &self.binding].concat();
        Sha256::hmac(&data, self.token.as_bytes()).expect("HMAC takes keys of any length")
    }
}

impl Mechanism for Ht {
    fn name(&self) -> &str {
        self.name
    }

    fn from_credentials(_: Credentials) -> Result<Self, MechanismError> {
        // Needs a token, which is no credential of this crate's.
        Err(MechanismError::InvalidState)
    }

    fn initial(&mut self) -> Vec<u8> {
        [
            self.username.as_bytes(),
            b"\0",
            self.sign("Initiator").as_slice(),
        ]
        .concat()
    }

    fn response(&mut self, _: &[u8]) -> Result<Vec<u8>, MechanismError> {
        Err(MechanismError::InvalidState)
    }

    fn success(&mut self, data: &[u8]) -> Result<(), MechanismError> {
        let expected = self.sign("Responder");
        let differ = expected
            .iter()
            .zip(data)
            .fold(expected.len() ^ data.len(), |acc, (a, b)| {
                acc | usize::from(a ^ b)
            });
        match differ {
            0 => Ok(()),
            _ => Err(MechanismError::InvalidSignatureInSuccessResponse),
        }
    }
}

/// What to do along with signing in, by what the server offers.
struct Plan {
    bind: Option<BindQuery>,
    resume: Option<sm::Resume>,
    /// The mechanism to get a token for.
    fast: Option<&'static str>,
    /// Mechanisms tokens can be used with.
    fast_offered: Vec<String>,
}

impl Plan {
    fn new(
        offer: &Authentication,
        binding: &ChannelBinding,
        sasl2: &Sasl2,
        resumption: Option<&Resumption>,
    ) -> Self {
        let inline = offer.inline.as_ref();
        let bind2 = inline.and_then(|i| i.bind2.as_ref());
        let offers = |feature: &str| {
            bind2.is_some_and(|b| b.inline_features.iter().any(|f| f.as_str() == feature))
        };
        let can_resume = inline.is_some_and(|i| i.sm.is_some());
        let mut enable = Vec::new();
        if offers(ns::CARBONS) {
            enable.push(carbons::Enable.into());
        }
        if offers(ns::SM) {
            enable.push(sm::Enable::new().with_resume().into());
        }
        let fast_offered: Vec<String> = inline
            .into_iter()
            .flat_map(|i| &i.payloads)
            .find(|p| p.is("fast", ns::FAST))
            .and_then(|p| FastQuery::try_from(p.clone()).ok())
            .map(|f| f.mechanisms.into_iter().map(|m| m.0).collect())
            .unwrap_or_default();
        Self {
            // Binding first would lose the session to resume. Without
            // stream management there is no resuming the new one.
            bind: (bind2.is_some()
                && offers(ns::SM)
                && sasl2.bind.load(Ordering::Acquire)
                && (resumption.is_none() || can_resume))
                .then(|| BindQuery {
                    tag: Some(sasl2.tag.clone()),
                    payloads: enable,
                }),
            resume: resumption.filter(|_| can_resume).map(|r| sm::Resume {
                h: r.inbound,
                previd: sm::StreamId(r.id.clone()),
            }),
            fast: Ht::best(&fast_offered, binding),
            fast_offered,
        }
    }

    fn payloads(&self, by_token: bool) -> Vec<Element> {
        let mut payloads: Vec<Element> = Vec::new();
        payloads.extend(self.resume.clone().map(Into::into));
        payloads.extend(self.bind.clone().map(Into::into));
        if by_token {
            // xmpp-parsers requires a count, which is only for 0-RTT.
            payloads.push(Element::bare("fast", ns::FAST));
        } else if let Some(mechanism) = self.fast {
            payloads.push(
                RequestToken {
                    mechanism: mechanism.to_owned(),
                }
                .into(),
            );
        }
        payloads
    }
}

fn unexpected(what: impl fmt::Display) -> Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("unexpected stream element during SASL2 negotiation: {what}"),
    )
    .into()
}

async fn next<S: AsyncBufRead + AsyncWrite + Unpin>(
    stream: &mut XmppStream<S>,
) -> Result<XmppStreamElement, Error> {
    loop {
        match stream
            .next()
            .await
            .map(|v| v.map(|v| v.into_read_error()).flatten())
        {
            Some(Ok(XmppStreamElement::StreamError(e))) => return Err(Error::StreamError(e)),
            Some(Ok(element)) => return Ok(element),
            Some(Err(ReadError::SoftTimeout)) => {}
            Some(Err(ReadError::HardError(e))) => return Err(e.into()),
            Some(Err(ReadError::ParseError(e))) => {
                return Err(io::Error::new(io::ErrorKind::InvalidData, e).into())
            }
            Some(Err(ReadError::StreamFooterReceived)) | None => return Err(Error::Disconnected),
        }
    }
}

fn condition(failure: &Failure) -> DefinedCondition {
    failure
        .payloads
        .iter()
        .find_map(|p| DefinedCondition::try_from(p.clone()).ok())
        .unwrap_or(DefinedCondition::NotAuthorized)
}

/// Signs in on a stream whose features offer SASL2, with the token if there
/// is one, or else the password. Returns the features of the signed-in
/// stream.
pub(crate) async fn authenticate<S: AsyncBufRead + AsyncWrite + Unpin>(
    stream: &mut XmppStream<S>,
    features: &StreamFeatures,
    offer: &Authentication,
    username: &str,
    creds: Credentials,
    sasl2: &Sasl2,
    resumption: Option<&Resumption>,
) -> Result<(StreamFeatures, Option<Negotiated>), Error> {
    let binding = creds.channel_binding.clone();
    let plan = Plan::new(offer, &binding, sasl2, resumption);

    let by_token = sasl2
        .token()
        .filter(|t| plan.fast_offered.contains(&t.mechanism))
        .and_then(|t| Ht::new(username, t, &binding))
        .map(|ht| Box::new(ht) as Box<dyn Mechanism + Send + Sync>);
    let by_password = password_mechanisms(creds, features.sasl_cb.as_ref(), &|name| {
        offer.mechanisms.iter().any(|m| m == name)
    })
    .into_iter()
    .next();

    let mut last = AuthError::NoMechanism;
    for (mut mechanism, token) in by_token
        .map(|m| (m, true))
        .into_iter()
        .chain(by_password.map(|m| (m, false)))
    {
        let authenticate = Authenticate {
            mechanism: mechanism.name().to_owned(),
            initial_response: Some(mechanism.initial()),
            user_agent: sasl2.user_agent.clone(),
            payloads: plan.payloads(token),
        };
        stream
            .send(&XmppStreamElement::Sasl2(Sasl2Nonza::Authenticate(
                authenticate,
            )))
            .await?;
        let success = loop {
            match next(stream).await? {
                XmppStreamElement::Sasl2(Sasl2Nonza::Challenge(challenge)) => {
                    let sasl_data = mechanism
                        .response(&challenge.sasl_data)
                        .map_err(AuthError::Sasl)?;
                    stream
                        .send(&XmppStreamElement::Sasl2(Sasl2Nonza::Response(Response {
                            sasl_data,
                        })))
                        .await?;
                }
                XmppStreamElement::Sasl2(Sasl2Nonza::Success(success)) => break Some(success),
                XmppStreamElement::Sasl2(Sasl2Nonza::Failure(failure)) => {
                    last = AuthError::Fail(condition(&failure));
                    break None;
                }
                XmppStreamElement::Sasl2(Sasl2Nonza::Continue(more)) => {
                    return Err(unexpected(format_args!(
                        "the server asks for a further step to sign in ({})",
                        more.tasks.join(", ")
                    )))
                }
                other => return Err(unexpected(format_args!("{other:?}"))),
            }
        };
        let Some(success) = success else {
            if token {
                log::debug!("the server refused the token; signing in with the password");
                sasl2.set_token(None);
            }
            continue;
        };
        // The server proves that it knows the secret as well.
        if let Err(e) = mechanism.success(success.additional_data.as_deref().unwrap_or_default()) {
            if token {
                sasl2.set_token(None);
            }
            return Err(AuthError::Sasl(e).into());
        }

        let mut resumed = None;
        let mut bound = None;
        for payload in success.payloads {
            if payload.is("resumed", ns::SM) {
                resumed = sm::Resumed::try_from(payload).ok();
            } else if payload.is("bound", ns::BIND2) {
                bound = Bound::try_from(payload).ok();
            } else if payload.is("token", ns::FAST) {
                // The server gives one for the mechanism asked for, or
                // replaces the one just used.
                let mechanism = match token {
                    true => mechanism.name(),
                    false => plan.fast.unwrap_or_default(),
                };
                if let Ok(new) = Token::try_from(payload) {
                    sasl2.set_token(Some(FastToken {
                        mechanism: mechanism.to_owned(),
                        token: new.token,
                    }));
                }
            }
        }
        if let Some(resumed) = resumed {
            // No features follow (XEP-0388): what matters of them is known.
            let mut features = StreamFeatures::default();
            if sasl2.csi.load(Ordering::Acquire) {
                features.others.push(Element::bare("csi", ns::CSI));
            }
            return Ok((features, Some(Negotiated::Resumed(resumed))));
        }
        let features = match next(stream).await? {
            XmppStreamElement::Features(features) => {
                sasl2.set_csi(features.others.iter().any(|e| e.is("csi", ns::CSI)));
                features
            }
            other => return Err(unexpected(format_args!("{other:?}"))),
        };
        let negotiated = bound.map(|bound| Negotiated::Bound {
            jid: success.authorization_identifier,
            sm: bound
                .payloads
                .into_iter()
                .find_map(|p| sm::Enabled::try_from(p).ok()),
        });
        return Ok((features, negotiated));
    }
    Err(last.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xmlstream::{accept_stream, initiate_stream, StreamHeader, Timeouts};
    use xmpp_parsers::sasl2::Success;

    const FEATURES: &str = "<stream:features xmlns:stream='http://etherx.jabber.org/streams'>\
        <authentication xmlns='urn:xmpp:sasl:2'><mechanism>PLAIN</mechanism><inline>\
        <sm xmlns='urn:xmpp:sm:3'/>\
        <bind xmlns='urn:xmpp:bind:0'><inline><feature var='urn:xmpp:carbons:2'/>\
        <feature var='urn:xmpp:csi:0'/><feature var='urn:xmpp:sm:3'/></inline></bind>\
        <fast xmlns='urn:xmpp:fast:0'><mechanism>HT-SHA-256-NONE</mechanism></fast>\
        </inline></authentication></stream:features>";

    fn parse<T: TryFrom<Element>>(xml: &str) -> T {
        let element: Element = xml.parse().unwrap();
        T::try_from(element).unwrap_or_else(|_| panic!("{xml}"))
    }

    fn signing_in(token: Option<&str>, told: Arc<Mutex<Vec<Option<FastToken>>>>) -> Sasl2 {
        Sasl2::new(
            parse(
                "<user-agent xmlns='urn:xmpp:sasl:2' \
                 id='d4565fa7-4d72-4749-b3d3-740edbf87770'/>",
            ),
            "Test".to_owned(),
            Arc::new(AtomicBool::new(true)),
            token.map(|t| FastToken {
                mechanism: Ht::NONE.to_owned(),
                token: t.to_owned(),
            }),
            Arc::new(move |token| told.lock().unwrap().push(token.cloned())),
        )
    }

    fn token(token: &str) -> Option<FastToken> {
        Some(FastToken {
            mechanism: Ht::NONE.to_owned(),
            token: token.to_owned(),
        })
    }

    /// Signs in against a server that answers each `<authenticate/>` as
    /// `answer` says, and sends features after a success without `<resumed/>`.
    async fn sign_in(
        sasl2: &Sasl2,
        resumption: Option<Resumption>,
        mut answer: impl FnMut(Authenticate) -> Sasl2Nonza + Send + 'static,
    ) -> Result<(StreamFeatures, Option<Negotiated>), Error> {
        let (client, server) = tokio::io::duplex(16384);
        let (client, server) = (
            tokio::io::BufReader::new(client),
            tokio::io::BufReader::new(server),
        );
        let serving = tokio::spawn(async move {
            let stream = accept_stream(server, ns::JABBER_CLIENT, Timeouts::tight())
                .await
                .unwrap();
            let stream = stream.send_header(StreamHeader::default()).await.unwrap();
            let mut stream: XmppStream<_> = stream
                .send_features(&parse::<StreamFeatures>(FEATURES))
                .await
                .unwrap();
            while let Ok(element) = next(&mut stream).await {
                let XmppStreamElement::Sasl2(Sasl2Nonza::Authenticate(request)) = element else {
                    panic!("{element:?}");
                };
                let reply = answer(request);
                let features = matches!(
                    &reply,
                    Sasl2Nonza::Success(s) if !s.payloads.iter().any(|p| p.name() == "resumed")
                );
                stream.send(&XmppStreamElement::Sasl2(reply)).await.unwrap();
                if features {
                    let features = XmppStreamElement::Features(StreamFeatures::default());
                    stream.send(&features).await.unwrap();
                }
            }
        });
        let stream = initiate_stream(
            client,
            ns::JABBER_CLIENT,
            StreamHeader::default(),
            Timeouts::tight(),
        )
        .await
        .unwrap();
        let (features, mut stream) = stream.recv_features().await.unwrap();
        let offer = features.sasl2.clone().unwrap();
        let creds = Credentials::default()
            .with_username("juliet")
            .with_password("secret")
            .with_channel_binding(ChannelBinding::None);
        let result = authenticate(
            &mut stream,
            &features,
            &offer,
            "juliet",
            creds,
            sasl2,
            resumption.as_ref(),
        )
        .await;
        drop(stream);
        serving.await.unwrap();
        result
    }

    fn success(additional: Option<Vec<u8>>, payloads: &[&str]) -> Sasl2Nonza {
        Sasl2Nonza::Success(Success {
            additional_data: additional,
            authorization_identifier: Jid::new("juliet@example.org/Test/1").unwrap(),
            payloads: payloads.iter().map(|p| p.parse().unwrap()).collect(),
        })
    }

    fn has(request: &Authenticate, name: &str) -> bool {
        request.payloads.iter().any(|p| p.name() == name)
    }

    #[tokio::test]
    async fn a_password_binds_and_gets_a_token() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let sasl2 = signing_in(None, told.clone());
        let (_, negotiated) = sign_in(&sasl2, None, |request| {
            assert_eq!(request.mechanism, "PLAIN");
            assert_eq!(
                request.initial_response.as_deref(),
                Some(&b"\0juliet\0secret"[..])
            );
            assert!(has(&request, "bind") && has(&request, "request-token"));
            assert!(!has(&request, "resume") && !has(&request, "fast"));
            success(
                None,
                &[
                    "<bound xmlns='urn:xmpp:bind:0'>\
                     <enabled xmlns='urn:xmpp:sm:3' id='s1' resume='true'/></bound>",
                    "<token xmlns='urn:xmpp:fast:0' token='t1' expiry='2030-01-01T00:00:00Z'/>",
                ],
            )
        })
        .await
        .unwrap();
        let Some(Negotiated::Bound { jid, sm: Some(sm) }) = negotiated else {
            panic!("{negotiated:?}");
        };
        assert_eq!(jid.as_str(), "juliet@example.org/Test/1");
        assert_eq!(sm.id, Some(sm::StreamId("s1".into())));
        assert_eq!(*told.lock().unwrap(), [token("t1")]);
        assert_eq!(sasl2.token(), token("t1"));
    }

    #[tokio::test]
    async fn a_token_resumes_the_stream_at_once() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let sasl2 = signing_in(Some("t1"), told.clone());
        sasl2.set_csi(true);
        let resumption = Resumption {
            id: "s1".into(),
            inbound: 7,
            csi: true,
        };
        let (features, negotiated) = sign_in(&sasl2, Some(resumption), |request| {
            assert_eq!(request.mechanism, Ht::NONE);
            assert!(has(&request, "fast") && has(&request, "bind"));
            let resume = request.payloads.iter().find(|p| p.name() == "resume");
            assert_eq!(resume.unwrap().attr("h"), Some("7"));
            success(
                Some(Sha256::hmac(b"Responder", b"t1").unwrap()),
                &["<resumed xmlns='urn:xmpp:sm:3' h='3' previd='s1'/>"],
            )
        })
        .await
        .unwrap();
        assert!(matches!(
            negotiated,
            Some(Negotiated::Resumed(sm::Resumed { h: 3, .. }))
        ));
        assert!(features.others.iter().any(|e| e.is("csi", ns::CSI)));
        // The token stays in use.
        assert!(told.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_refused_token_gives_way_to_the_password() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let sasl2 = signing_in(Some("old"), told.clone());
        let (_, negotiated) = sign_in(&sasl2, None, |request| match request.mechanism.as_str() {
            Ht::NONE => Sasl2Nonza::Failure(parse(
                "<failure xmlns='urn:xmpp:sasl:2'>\
                 <not-authorized xmlns='urn:ietf:params:xml:ns:xmpp-sasl'/></failure>",
            )),
            _ => success(None, &[]),
        })
        .await
        .unwrap();
        // Bound the usual way then.
        assert!(negotiated.is_none());
        assert_eq!(*told.lock().unwrap(), [None]);
    }

    #[tokio::test]
    async fn a_server_that_does_not_know_the_token_is_not_trusted() {
        let sasl2 = signing_in(Some("t1"), Arc::default());
        let result = sign_in(&sasl2, None, |_| success(Some(b"no".to_vec()), &[])).await;
        assert!(matches!(result, Err(Error::Auth(AuthError::Sasl(_)))));
        assert_eq!(sasl2.token(), None);
    }

    #[tokio::test]
    async fn a_wrong_password_is_reported() {
        let sasl2 = signing_in(None, Arc::default());
        let result = sign_in(&sasl2, None, |_| {
            Sasl2Nonza::Failure(parse(
                "<failure xmlns='urn:xmpp:sasl:2'>\
                 <account-disabled xmlns='urn:ietf:params:xml:ns:xmpp-sasl'/></failure>",
            ))
        })
        .await;
        assert!(matches!(
            result,
            Err(Error::Auth(AuthError::Fail(
                DefinedCondition::AccountDisabled
            )))
        ));
    }

    #[test]
    fn tokens_bind_to_the_connection_where_they_can() {
        let offered = [Ht::NONE.to_owned(), Ht::EXPORTER.to_owned()];
        let exporter = ChannelBinding::TlsExporter(b"key".to_vec());
        assert_eq!(Ht::best(&offered, &exporter), Some(Ht::EXPORTER));
        assert_eq!(Ht::best(&offered, &ChannelBinding::None), Some(Ht::NONE));
        // A token for one kind of connection is of no use on another.
        let token = FastToken {
            mechanism: Ht::EXPORTER.to_owned(),
            token: "t".to_owned(),
        };
        assert!(Ht::new("juliet", token.clone(), &ChannelBinding::None).is_none());
        let mut ht = Ht::new("juliet", token, &exporter).unwrap();
        let expected = Sha256::hmac(b"Initiatorkey", b"t").unwrap();
        assert_eq!(ht.initial(), [b"juliet\0", expected.as_slice()].concat());
    }
}
