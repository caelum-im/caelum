//! Push (XEP-0357) through a Conflux push app server, which turns the
//! server's pushes into UnifiedPush wake-ups for this device.
//!
//! The account registers its UnifiedPush endpoint and Web Push keys with
//! the app server and gets a node back, then enables push on its own
//! server with the app server's JID and that node. The app server is one
//! the account's server offers among its services, or else
//! [`DEFAULT_SERVICE`]. Push is enabled again on every new stream, as
//! servers tie pushes for a session that hibernates to the session that
//! enabled them. The account also registers anew once per run of the
//! app, so that a node the app server can no longer open (it lost its key)
//! does not stay in use.

use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::Result;
use conflux_core::PushEndpoint;
use serde::{Deserialize, Serialize};
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::iq::Iq;
use tokio_xmpp::parsers::push::{Disable, Enable};
use tokio_xmpp::parsers::stanza_error::StanzaError;

use crate::Session;

/// The namespace of registering with a Conflux push app server.
pub(crate) const NS_PUSH: &str = "https://conflux.rocks/protocol/push";
/// The app server used when the account's server offers none.
pub(crate) const DEFAULT_SERVICE: &str = "push.conflux.rocks";

#[derive(Default)]
pub(crate) struct PushSession {
    /// The endpoint the app last gave, or `Some(None)` once it said there
    /// is none. `None` until it said anything, as without UnifiedPush.
    wanted: Option<Option<PushEndpoint>>,
    /// The registration in effect, kept in the account's directory.
    saved: Option<SavedPush>,
    loaded: bool,
    /// An app server among the account's server's services.
    pub(crate) local_service: Option<BareJid>,
    pub(crate) iqs: HashMap<String, PushIq>,
    /// The server's services are known on this stream.
    ready: bool,
    /// Push is set up on this stream.
    enabled: bool,
    /// A registration is under way.
    registering: bool,
    /// The registration in effect was made in this run of the app.
    renewed: bool,
    /// This session runs because a push woke the app: direct messages that
    /// waited for it notify, however old.
    pub(crate) woken: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedPush {
    service: String,
    node: String,
    /// The endpoint the node stands for.
    endpoint: String,
}

pub(crate) enum PushIq {
    Register {
        service: BareJid,
        endpoint: String,
    },
    /// Enabling a registration; `fresh` when it was made in this run.
    Enable {
        saved: SavedPush,
        fresh: bool,
    },
    Disable,
}

impl Session {
    fn push_path(&self) -> Option<PathBuf> {
        self.ctx
            .storage
            .account_dir(&self.ctx.account)
            .ok()
            .map(|d| d.join("xmpp-push.json"))
    }

    fn load_push(&mut self) {
        if std::mem::replace(&mut self.push.loaded, true) {
            return;
        }
        self.push.saved = self
            .push_path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok());
    }

    fn save_push(&mut self, saved: Option<SavedPush>) {
        if let Some(path) = self.push_path() {
            let written = match &saved {
                Some(saved) => serde_json::to_vec(saved)
                    .map_err(anyhow::Error::from)
                    .and_then(|b| std::fs::write(&path, b).map_err(Into::into)),
                None => match std::fs::remove_file(&path) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                    _ => Ok(()),
                },
            };
            if let Err(e) = written {
                log::error!("saving the push registration: {e:#}");
            }
        }
        self.push.saved = saved;
    }

    /// Push is set up for the account, as far as this device knows.
    pub(crate) fn push_registered(&mut self) -> bool {
        self.load_push();
        self.push.saved.is_some()
    }

    /// The app gave an endpoint, or took it away.
    pub(crate) async fn set_push(&mut self, endpoint: Option<PushEndpoint>) {
        if self.push.wanted.as_ref() != Some(&endpoint) {
            self.push.wanted = Some(endpoint);
            // A new endpoint sets push up anew.
            self.push.enabled = false;
        }
        self.sync_push().await;
    }

    /// A new stream starts: its services are not known yet, and push is
    /// not set up on it.
    pub(crate) fn push_stream_started(&mut self) {
        self.push.ready = false;
        self.push.enabled = false;
        self.push.registering = false;
        self.push.iqs.clear();
    }

    /// The server's services are known.
    pub(crate) async fn push_services_found(&mut self) {
        if !self.push.ready {
            self.push.ready = true;
            self.sync_push().await;
        }
    }

    /// Brings push on the server in line with what the app wants.
    async fn sync_push(&mut self) {
        if !self.push.ready {
            return;
        }
        self.load_push();
        let result = match self.push.wanted.clone() {
            // Nothing said: keep what was set up before, as a run woken by
            // a push does.
            None => match self.push.saved.clone() {
                Some(saved) if !self.push.enabled => self.enable_push(saved, false).await,
                _ => Ok(()),
            },
            Some(None) => match self.push.saved.clone() {
                Some(saved) => {
                    self.save_push(None);
                    self.disable_push(&saved).await
                }
                None => Ok(()),
            },
            Some(Some(endpoint)) => {
                let service = self.push_service();
                match self.push.saved.clone() {
                    Some(saved)
                        if self.push.renewed
                            && saved.endpoint == endpoint.url
                            && saved.service == service.as_str() =>
                    {
                        if self.push.enabled {
                            Ok(())
                        } else {
                            self.enable_push(saved, false).await
                        }
                    }
                    _ if self.push.registering => Ok(()),
                    _ => self.register_push(service, endpoint).await,
                }
            }
        };
        if let Err(e) = result {
            log::warn!("setting up push: {e:#}");
        }
    }

    /// The app server to register with: the server's own, if it has one.
    fn push_service(&self) -> BareJid {
        self.push
            .local_service
            .clone()
            .unwrap_or_else(|| BareJid::new(DEFAULT_SERVICE).expect("a valid JID"))
    }

    async fn register_push(&mut self, service: BareJid, endpoint: PushEndpoint) -> Result<()> {
        let Some(keys) = endpoint.keys else {
            log::info!("no Web Push keys from the distributor; no push for XMPP");
            return Ok(());
        };
        let id = self.next_id("push-register");
        let iq = Iq::Set {
            from: None,
            to: Some(Jid::from(service.clone())),
            id: id.clone(),
            payload: Element::builder("register", NS_PUSH)
                .attr(xml_ncname!("endpoint").into(), endpoint.url.as_str())
                .attr(xml_ncname!("p256dh").into(), keys.p256dh)
                .attr(xml_ncname!("auth").into(), keys.auth)
                .build(),
        };
        self.push.registering = true;
        self.push.iqs.insert(
            id,
            PushIq::Register {
                service,
                endpoint: endpoint.url,
            },
        );
        self.send(iq.into()).await
    }

    async fn enable_push(&mut self, saved: SavedPush, fresh: bool) -> Result<()> {
        let id = self.next_id("push-enable");
        let enable = Enable {
            jid: BareJid::new(&saved.service)?,
            node: Some(saved.node.clone()),
            form: None,
        };
        self.push.enabled = true;
        self.push
            .iqs
            .insert(id.clone(), PushIq::Enable { saved, fresh });
        self.send(Iq::from_set(id, enable).into()).await
    }

    async fn disable_push(&mut self, saved: &SavedPush) -> Result<()> {
        let id = self.next_id("push-disable");
        let disable = Disable {
            jid: BareJid::new(&saved.service)?,
            node: Some(saved.node.clone()),
        };
        self.push.iqs.insert(id.clone(), PushIq::Disable);
        self.send(Iq::from_set(id, disable).into()).await
    }

    /// An answer to one of our push IQs.
    pub(crate) async fn on_push_iq(
        &mut self,
        kind: PushIq,
        answer: Result<Option<Element>, StanzaError>,
    ) -> Result<()> {
        match (kind, answer) {
            (PushIq::Register { service, endpoint }, Ok(payload)) => {
                self.push.registering = false;
                let node = payload
                    .filter(|p| p.is("registered", NS_PUSH))
                    .and_then(|p| p.attr("node").map(str::to_owned));
                let Some(node) = node else {
                    log::warn!("the push app server {service} answered without a node");
                    return Ok(());
                };
                // The app gave another endpoint, or none, meanwhile: set up
                // what it wants now.
                if !matches!(&self.push.wanted, Some(Some(e)) if e.url == endpoint) {
                    self.sync_push().await;
                    return Ok(());
                }
                let saved = SavedPush {
                    service: service.to_string(),
                    node,
                    endpoint,
                };
                self.enable_push(saved, true).await?;
            }
            (PushIq::Register { service, .. }, Err(error)) => {
                self.push.registering = false;
                log::warn!(
                    "the push app server {service} refused: {:?} {}",
                    error.defined_condition,
                    error
                        .texts
                        .values()
                        .next()
                        .map(String::as_str)
                        .unwrap_or("")
                );
            }
            (PushIq::Enable { saved, fresh }, Ok(_)) => {
                if matches!(self.push.wanted, Some(None)) {
                    // The app took push away meanwhile.
                    self.push.enabled = false;
                    return self.disable_push(&saved).await;
                }
                log::info!("push enabled through {}", saved.service);
                if let Some(old) = self.push.saved.clone()
                    && old != saved
                {
                    // The server would push the old node too.
                    self.disable_push(&old).await?;
                }
                if self.push.saved.as_ref() != Some(&saved) {
                    self.save_push(Some(saved));
                }
                self.push.renewed |= fresh;
            }
            (PushIq::Enable { saved, .. }, Err(error)) => {
                self.push.enabled = false;
                log::warn!(
                    "the server would not push through {}: {:?}",
                    saved.service,
                    error.defined_condition
                );
            }
            (PushIq::Disable, _) => {}
        }
        Ok(())
    }
}
