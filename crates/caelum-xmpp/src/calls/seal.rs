// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Calls whose fingerprints OMEMO protects, so that the servers cannot put
//! others in their place and listen in. As Conversations and Dino do it:
//! whoever takes a call names their OMEMO device, and from then on each side
//! encrypts the fingerprints in its requests for the other's device, with
//! legacy OMEMO. No specification of it was published.

use anyhow::{Result, ensure};
use caelum_core::KeyTrust;
use caelum_omemo::{Omemo, Recipient, Version, xml as oxml};
use tokio_xmpp::jid::BareJid;
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;

use super::sdp::{NS_DTLS, NS_ICE, NS_JINGLE};
use crate::omemo::trust_to_core;

/// Written so in the clients that have it.
const NS_SEALED: &str = "http://gultsch.de/xmpp/drafts/omemo/dlts-srtp-verification";

/// How the fingerprints of a request came.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Seal {
    /// For the servers to read and to change, if there are any.
    Open,
    /// As this OMEMO device sent them.
    By { device: u32, trust: KeyTrust },
    /// Not all of them could be decrypted.
    Broken,
}

/// Names this side's OMEMO device to who calls.
pub(super) fn device_element(id: u32) -> Element {
    Element::builder("device", NS_SEALED)
        .attr(xml_ncname!("id").into(), id.to_string())
        .build()
}

/// The OMEMO device that whoever takes a call names.
pub(super) fn device_of(proceed: &Element) -> Option<u32> {
    let device = proceed.get_child("device", NS_SEALED)?;
    device.attr("id")?.parse().ok()
}

fn transports(request: &mut Element) -> impl Iterator<Item = &mut Element> {
    request
        .children_mut()
        .filter(|c| c.is("content", NS_JINGLE))
        .filter_map(|content| content.get_child_mut("transport", NS_ICE))
}

/// The same fingerprint, whose value is `value` instead.
fn with_value(like: &Element, ns: &str, value: impl Into<tokio_xmpp::minidom::Node>) -> Element {
    Element::builder("fingerprint", ns)
        .attr(xml_ncname!("hash").into(), like.attr("hash"))
        .attr(xml_ncname!("setup").into(), like.attr("setup"))
        .append(value.into())
        .build()
}

/// Encrypts the fingerprints of a request for a device there is a legacy
/// session with.
pub(super) fn seal(
    request: &mut Element,
    omemo: &mut Omemo,
    to: &BareJid,
    device: u32,
) -> Result<()> {
    let recipient = [Recipient {
        jid: to.to_string(),
        device,
        version: Version::Legacy,
    }];
    for transport in transports(request) {
        while let Some(clear) = transport.remove_child("fingerprint", NS_DTLS) {
            let value = clear.text();
            let sealed = omemo.encrypt(Version::Legacy, &recipient, Some(value.as_bytes()))?;
            let sealed = with_value(&clear, NS_SEALED, oxml::encrypted_element(&sealed));
            transport.append_child(sealed);
        }
    }
    Ok(())
}

/// Whether OMEMO protects any fingerprint of a request.
pub(super) fn is_sealed(request: &Element) -> bool {
    let mut transports = request
        .children()
        .filter_map(|content| content.get_child("transport", NS_ICE));
    transports.any(|transport| transport.has_child("fingerprint", NS_SEALED))
}

/// Decrypts the fingerprints of a request, which then reads as one without
/// OMEMO. Also returns whether this side's keys need publishing again.
pub(super) fn open(
    request: &mut Element,
    omemo: Option<&mut Omemo>,
    from: &BareJid,
) -> (Seal, bool) {
    let mut republish = false;
    if !is_sealed(request) {
        return (Seal::Open, republish);
    }
    let Some(omemo) = omemo else {
        return (Seal::Broken, republish);
    };
    match open_all(request, omemo, from, &mut republish) {
        Ok(seal) => (seal, republish),
        Err(e) => {
            log::warn!("xmpp call: the fingerprints from {from} cannot be trusted: {e:#}");
            (Seal::Broken, republish)
        }
    }
}

fn open_all(
    request: &mut Element,
    omemo: &mut Omemo,
    from: &BareJid,
    republish: &mut bool,
) -> Result<Seal> {
    let mut by = None;
    for transport in transports(request) {
        ensure!(
            !transport.has_child("fingerprint", NS_DTLS),
            "one is not encrypted"
        );
        let sealed = transport.remove_child("fingerprint", NS_SEALED);
        let sealed = sealed.ok_or_else(|| anyhow::anyhow!("one is missing"))?;
        let encrypted = sealed.get_child("encrypted", oxml::NS);
        let encrypted = encrypted.ok_or_else(|| anyhow::anyhow!("one is empty"))?;
        let opened = omemo.decrypt(from.as_str(), &oxml::parse_encrypted(encrypted)?)?;
        *republish |= opened.republish;
        let value = opened.plaintext.unwrap_or_default();
        ensure!(!value.is_empty(), "one says nothing");
        let seal = Seal::By {
            device: opened.device,
            trust: trust_to_core(opened.trust),
        };
        ensure!(
            by.replace(seal).is_none_or(|before| before == seal),
            "they are from different devices"
        );
        transport.append_child(with_value(&sealed, NS_DTLS, value));
    }
    Ok(by.unwrap_or(Seal::Open))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANN: &str = "ann@x.org";
    const BOB: &str = "bob@x.org";

    fn bare(jid: &str) -> BareJid {
        BareJid::new(jid).unwrap()
    }

    fn request() -> Element {
        let content = |name: &str| {
            format!(
                "<content creator='initiator' name='{name}'>\
                 <transport xmlns='{NS_ICE}' ufrag='u' pwd='p'>\
                 <fingerprint xmlns='{NS_DTLS}' hash='sha-256' setup='actpass'>AA:{name}\
                 </fingerprint></transport></content>"
            )
        };
        format!(
            "<jingle xmlns='{NS_JINGLE}' action='session-initiate' sid='a'>{}{}</jingle>",
            content("0"),
            content("1")
        )
        .parse()
        .unwrap()
    }

    /// Ann, who can encrypt for Bob's device.
    fn two() -> (Omemo, Omemo) {
        let (mut ann, mut bob) = (Omemo::in_memory(), Omemo::in_memory());
        let bundle = bob.bundle(Version::Legacy);
        ann.build_session(BOB, bob.device_id(), &bundle).unwrap();
        (ann, bob)
    }

    #[test]
    fn fingerprints_go_sealed_and_come_back_as_they_were() {
        let (mut ann, mut bob) = two();
        let mut sent = request();
        seal(&mut sent, &mut ann, &bare(BOB), bob.device_id()).unwrap();
        let text = String::from(&sent);
        assert!(!text.contains("AA:"), "{text}");
        assert!(is_sealed(&sent));
        let (seal_, republish) = open(&mut sent, Some(&mut bob), &bare(ANN));
        assert!(republish, "a pre key was used");
        let device = ann.device_id();
        let trust = KeyTrust::Blind;
        assert_eq!(seal_, Seal::By { device, trust });
        assert_eq!(sent, request());

        // Bob can answer without having asked for Ann's keys.
        let mut answer = request();
        seal(&mut answer, &mut bob, &bare(ANN), device).unwrap();
        let (seal_, _) = open(&mut answer, Some(&mut ann), &bare(BOB));
        assert!(matches!(seal_, Seal::By { .. }));
        assert_eq!(answer, request());
    }

    #[test]
    fn what_a_server_changed_is_noticed() {
        let (mut ann, mut bob) = two();
        let mut sealed = |change: &dyn Fn(&mut Element)| {
            let mut sent = request();
            seal(&mut sent, &mut ann, &bare(BOB), bob.device_id()).unwrap();
            change(&mut sent);
            open(&mut sent, Some(&mut bob), &bare(ANN)).0
        };
        assert!(matches!(sealed(&|_| {}), Seal::By { .. }));
        // One of the server's own, beside or instead of one of them.
        let own: Element =
            format!("<fingerprint xmlns='{NS_DTLS}' hash='sha-256'>EE</fingerprint>")
                .parse()
                .unwrap();
        let beside = |request: &mut Element| {
            let transport = transports(request).next().unwrap();
            transport.append_child(own.clone());
        };
        assert_eq!(sealed(&beside), Seal::Broken);
        let instead = |request: &mut Element| {
            let transport = transports(request).next().unwrap();
            transport.remove_child("fingerprint", NS_SEALED);
            transport.append_child(own.clone());
        };
        assert_eq!(sealed(&instead), Seal::Broken);

        // Or one from before.
        let mut sent = request();
        seal(&mut sent, &mut ann, &bare(BOB), bob.device_id()).unwrap();
        let mut again = sent.clone();
        assert_ne!(open(&mut sent, Some(&mut bob), &bare(ANN)).0, Seal::Broken);
        assert_eq!(open(&mut again, Some(&mut bob), &bare(ANN)).0, Seal::Broken);
        assert_eq!(open(&mut request(), None, &bare(ANN)).0, Seal::Open);
    }

    #[test]
    fn whoever_takes_a_call_names_their_device() {
        let proceed = |inside: Element| Element::builder("proceed", "x").append(inside).build();
        assert_eq!(device_of(&proceed(device_element(42))), Some(42));
        assert_eq!(device_of(&proceed(request())), None);
    }
}
