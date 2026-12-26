// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The XML of OMEMO, legacy (XEP-0384 version 0.3,
//! `eu.siacs.conversations.axolotl`) and OMEMO 2 (`urn:xmpp:omemo:2`):
//! device lists, bundles and encrypted messages.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use minidom::Element;
use minidom::rxml::NcName;

use crate::keys::PublicKey;
use crate::{Error, Version};

pub const NS: &str = "eu.siacs.conversations.axolotl";
/// The PEP node of a user's device list.
pub const DEVICE_LIST_NODE: &str = "eu.siacs.conversations.axolotl.devicelist";
/// The fallback body for clients without OMEMO.
pub const FALLBACK_BODY: &str = "I sent you an OMEMO encrypted message but your client doesn’t seem to support that. Find more information on https://conversations.im/omemo";

/// The namespace of OMEMO 2.
pub const NS_2: &str = "urn:xmpp:omemo:2";

/// The PEP node of an OMEMO 2 device list, with the one item `current`.
pub const DEVICE_LIST_NODE_2: &str = "urn:xmpp:omemo:2:devices";

/// The PEP node of all OMEMO 2 bundles of a user, one item per device
/// with the device id as item id.
pub const BUNDLES_NODE_2: &str = "urn:xmpp:omemo:2:bundles";

/// The PEP node of one device's legacy bundle.
pub fn bundle_node(device: u32) -> String {
    format!("eu.siacs.conversations.axolotl.bundles:{device}")
}

impl Version {
    /// The namespace of this version's elements.
    pub fn namespace(self) -> &'static str {
        match self {
            Version::Legacy => NS,
            Version::Two => NS_2,
        }
    }

    /// The PEP node of a user's device list.
    pub fn device_list_node(self) -> &'static str {
        match self {
            Version::Legacy => DEVICE_LIST_NODE,
            Version::Two => DEVICE_LIST_NODE_2,
        }
    }
}

/// The public keys a device publishes so others can start sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bundle {
    pub version: Version,
    pub signed_pre_key_id: u32,
    pub signed_pre_key: PublicKey,
    /// Signature of the signed pre key by the identity key: XEdDSA over the
    /// serialized key (legacy), Ed25519 over the bare key (OMEMO 2).
    pub signature: Vec<u8>,
    /// The identity key, in its Curve25519 form.
    pub identity: PublicKey,
    /// The identity key in its Ed25519 form, as OMEMO 2 bundles carry it.
    pub identity_ed25519: Option<[u8; 32]>,
    pub pre_keys: Vec<(u32, PublicKey)>,
}

/// One copy of the message key, for one device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyElement {
    /// The device's owner: OMEMO 2 groups keys by it; empty in legacy
    /// messages, which do not say.
    pub jid: String,
    pub rid: u32,
    /// A pre-key message, which starts a session.
    pub prekey: bool,
    pub data: Vec<u8>,
}

/// An `<encrypted/>` element. Without payload it only carries keys
/// (a key transport message, which builds or advances sessions).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encrypted {
    pub version: Version,
    pub sid: u32,
    pub keys: Vec<KeyElement>,
    /// Legacy only.
    pub iv: Vec<u8>,
    pub payload: Option<Vec<u8>>,
}

/// An attribute name; all of them here are fixed and valid.
fn name(name: &str) -> NcName {
    NcName::try_from(name).expect("a valid attribute name")
}

fn b64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// Reads base64 text, ignoring the whitespace some clients wrap it in.
fn unb64(text: &str) -> Result<Vec<u8>, Error> {
    let compact: String = text.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    STANDARD
        .decode(compact)
        .map_err(|_| Error::InvalidMessage("invalid base64"))
}

fn number(element: &Element, attr: &str) -> Result<u32, Error> {
    element
        .attr(attr)
        .and_then(|v| v.trim().parse().ok())
        .ok_or(Error::InvalidMessage("missing or invalid id"))
}

fn child<'a>(element: &'a Element, name: &str) -> Result<&'a Element, Error> {
    child_in(element, name, NS)
}

fn child_in<'a>(element: &'a Element, name: &str, ns: &str) -> Result<&'a Element, Error> {
    element
        .get_child(name, ns)
        .ok_or(Error::InvalidMessage("missing element"))
}

/// A device list: `<list/>` (legacy) or `<devices/>` (OMEMO 2).
pub fn device_list_element(version: Version, devices: impl IntoIterator<Item = u32>) -> Element {
    let (list, ns) = match version {
        Version::Legacy => ("list", NS),
        Version::Two => ("devices", NS_2),
    };
    Element::builder(list, ns)
        .append_all(devices.into_iter().map(|id| {
            Element::builder("device", ns)
                .attr(name("id"), id.to_string())
                .build()
        }))
        .build()
}

/// The device ids in a device list of either version; ids that are not
/// numbers are skipped. OMEMO 2 labels are ignored.
pub fn parse_device_list(list: &Element) -> Result<Vec<u32>, Error> {
    let ns = if list.is("list", NS) {
        NS
    } else if list.is("devices", NS_2) {
        NS_2
    } else {
        return Err(Error::InvalidMessage("not a device list"));
    };
    Ok(list
        .children()
        .filter(|c| c.is("device", ns))
        .filter_map(|c| number(c, "id").ok())
        .filter(|&id| id != 0)
        .collect())
}

pub fn bundle_element(bundle: &Bundle) -> Element {
    if bundle.version == Version::Two {
        return bundle_element_2(bundle);
    }
    Element::builder("bundle", NS)
        .append(
            Element::builder("signedPreKeyPublic", NS)
                .attr(name("signedPreKeyId"), bundle.signed_pre_key_id.to_string())
                .append(b64(&bundle.signed_pre_key.serialize()))
                .build(),
        )
        .append(
            Element::builder("signedPreKeySignature", NS)
                .append(b64(&bundle.signature))
                .build(),
        )
        .append(
            Element::builder("identityKey", NS)
                .append(b64(&bundle.identity.serialize()))
                .build(),
        )
        .append(
            Element::builder("prekeys", NS)
                .append_all(bundle.pre_keys.iter().map(|(id, key)| {
                    Element::builder("preKeyPublic", NS)
                        .attr(name("preKeyId"), id.to_string())
                        .append(b64(&key.serialize()))
                        .build()
                }))
                .build(),
        )
        .build()
}

fn bundle_element_2(bundle: &Bundle) -> Element {
    let identity = bundle
        .identity_ed25519
        .unwrap_or_else(|| bundle.identity.to_ed25519());
    Element::builder("bundle", NS_2)
        .append(
            Element::builder("spk", NS_2)
                .attr(name("id"), bundle.signed_pre_key_id.to_string())
                .append(b64(&bundle.signed_pre_key.0))
                .build(),
        )
        .append(
            Element::builder("spks", NS_2)
                .append(b64(&bundle.signature))
                .build(),
        )
        .append(Element::builder("ik", NS_2).append(b64(&identity)).build())
        .append(
            Element::builder("prekeys", NS_2)
                .append_all(bundle.pre_keys.iter().map(|(id, key)| {
                    Element::builder("pk", NS_2)
                        .attr(name("id"), id.to_string())
                        .append(b64(&key.0))
                        .build()
                }))
                .build(),
        )
        .build()
}

/// An OMEMO 2 key: 32 bytes, without libsignal's type byte.
fn raw_key(element: &Element) -> Result<PublicKey, Error> {
    let bytes = unb64(&element.text())?;
    Ok(PublicKey(bytes.try_into().map_err(|_| Error::InvalidKey)?))
}

fn parse_bundle_2(bundle: &Element) -> Result<Bundle, Error> {
    let signed = child_in(bundle, "spk", NS_2)?;
    let identity_bytes: [u8; 32] = unb64(&child_in(bundle, "ik", NS_2)?.text())?
        .try_into()
        .map_err(|_| Error::InvalidKey)?;
    let pre_keys = child_in(bundle, "prekeys", NS_2)?
        .children()
        .filter(|c| c.is("pk", NS_2))
        .filter_map(|c| Some((number(c, "id").ok()?, raw_key(c).ok()?)))
        .collect();
    Ok(Bundle {
        version: Version::Two,
        signed_pre_key_id: number(signed, "id")?,
        signed_pre_key: raw_key(signed)?,
        signature: unb64(&child_in(bundle, "spks", NS_2)?.text())?,
        identity: PublicKey::from_ed25519(&identity_bytes)?,
        identity_ed25519: Some(identity_bytes),
        pre_keys,
    })
}

/// A bundle of either version.
pub fn parse_bundle(bundle: &Element) -> Result<Bundle, Error> {
    if bundle.is("bundle", NS_2) {
        return parse_bundle_2(bundle);
    }
    if !bundle.is("bundle", NS) {
        return Err(Error::InvalidMessage("not a bundle"));
    }
    let signed = child(bundle, "signedPreKeyPublic")?;
    let pre_keys = child(bundle, "prekeys")?
        .children()
        .filter(|c| c.is("preKeyPublic", NS))
        .filter_map(|c| {
            let id = number(c, "preKeyId").ok()?;
            let key = PublicKey::parse(&unb64(&c.text()).ok()?).ok()?;
            Some((id, key))
        })
        .collect();
    Ok(Bundle {
        version: Version::Legacy,
        identity_ed25519: None,
        signed_pre_key_id: number(signed, "signedPreKeyId")?,
        signed_pre_key: PublicKey::parse(&unb64(&signed.text())?)?,
        signature: unb64(&child(bundle, "signedPreKeySignature")?.text())?,
        identity: PublicKey::parse(&unb64(&child(bundle, "identityKey")?.text())?)?,
        pre_keys,
    })
}

pub fn encrypted_element(encrypted: &Encrypted) -> Element {
    if encrypted.version == Version::Two {
        return encrypted_element_2(encrypted);
    }
    let header = Element::builder("header", NS)
        .attr(name("sid"), encrypted.sid.to_string())
        .append_all(encrypted.keys.iter().map(|key| {
            let mut element = Element::builder("key", NS).attr(name("rid"), key.rid.to_string());
            if key.prekey {
                element = element.attr(name("prekey"), "true");
            }
            element.append(b64(&key.data)).build()
        }))
        .append(
            Element::builder("iv", NS)
                .append(b64(&encrypted.iv))
                .build(),
        )
        .build();
    let mut element = Element::builder("encrypted", NS).append(header);
    if let Some(payload) = &encrypted.payload {
        element = element.append(Element::builder("payload", NS).append(b64(payload)).build());
    }
    element.build()
}

fn encrypted_element_2(encrypted: &Encrypted) -> Element {
    // Keys grouped by owner, in the order they first appear.
    let mut owners: Vec<&str> = Vec::new();
    for key in &encrypted.keys {
        if !owners.contains(&key.jid.as_str()) {
            owners.push(&key.jid);
        }
    }
    let header = Element::builder("header", NS_2)
        .attr(name("sid"), encrypted.sid.to_string())
        .append_all(owners.into_iter().map(|owner| {
            Element::builder("keys", NS_2)
                .attr(name("jid"), owner)
                .append_all(encrypted.keys.iter().filter(|k| k.jid == owner).map(|key| {
                    let mut element =
                        Element::builder("key", NS_2).attr(name("rid"), key.rid.to_string());
                    if key.prekey {
                        element = element.attr(name("kex"), "true");
                    }
                    element.append(b64(&key.data)).build()
                }))
                .build()
        }))
        .build();
    let mut element = Element::builder("encrypted", NS_2).append(header);
    if let Some(payload) = &encrypted.payload {
        element = element.append(
            Element::builder("payload", NS_2)
                .append(b64(payload))
                .build(),
        );
    }
    element.build()
}

fn parse_encrypted_2(encrypted: &Element) -> Result<Encrypted, Error> {
    let header = child_in(encrypted, "header", NS_2)?;
    let keys = header
        .children()
        .filter(|c| c.is("keys", NS_2))
        .flat_map(|owner| {
            let jid = owner.attr("jid").unwrap_or_default().to_owned();
            owner
                .children()
                .filter(|c| c.is("key", NS_2))
                .filter_map(move |c| {
                    Some(KeyElement {
                        jid: jid.clone(),
                        rid: number(c, "rid").ok()?,
                        prekey: matches!(c.attr("kex"), Some("true" | "1")),
                        data: unb64(&c.text()).ok()?,
                    })
                })
        })
        .collect();
    let payload = match encrypted.get_child("payload", NS_2) {
        Some(p) => Some(unb64(&p.text())?),
        None => None,
    };
    Ok(Encrypted {
        version: Version::Two,
        sid: number(header, "sid")?,
        keys,
        iv: Vec::new(),
        payload,
    })
}

/// An `<encrypted/>` element of either version.
pub fn parse_encrypted(encrypted: &Element) -> Result<Encrypted, Error> {
    if encrypted.is("encrypted", NS_2) {
        return parse_encrypted_2(encrypted);
    }
    if !encrypted.is("encrypted", NS) {
        return Err(Error::InvalidMessage("not an encrypted element"));
    }
    let header = child(encrypted, "header")?;
    let keys = header
        .children()
        .filter(|c| c.is("key", NS))
        .filter_map(|c| {
            Some(KeyElement {
                jid: String::new(),
                rid: number(c, "rid").ok()?,
                prekey: matches!(c.attr("prekey"), Some("true" | "1")),
                data: unb64(&c.text()).ok()?,
            })
        })
        .collect();
    let payload = match encrypted.get_child("payload", NS) {
        Some(p) => Some(unb64(&p.text())?),
        None => None,
    };
    Ok(Encrypted {
        version: Version::Legacy,
        sid: number(header, "sid")?,
        keys,
        iv: unb64(&child(header, "iv")?.text())?,
        payload,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::KeyPair;

    #[test]
    fn elements_round_trip() {
        let bundle = Bundle {
            version: Version::Legacy,
            identity_ed25519: None,
            signed_pre_key_id: 3,
            signed_pre_key: KeyPair::generate().public,
            signature: vec![1; 64],
            identity: KeyPair::generate().public,
            pre_keys: vec![
                (1, KeyPair::generate().public),
                (2, KeyPair::generate().public),
            ],
        };
        assert_eq!(parse_bundle(&bundle_element(&bundle)).unwrap(), bundle);

        let encrypted = Encrypted {
            version: Version::Legacy,
            sid: 27183,
            keys: vec![
                KeyElement {
                    jid: String::new(),
                    rid: 31415,
                    prekey: true,
                    data: vec![1, 2, 3],
                },
                KeyElement {
                    jid: String::new(),
                    rid: 12321,
                    prekey: false,
                    data: vec![4],
                },
            ],
            iv: vec![0; 12],
            payload: Some(vec![9; 10]),
        };
        assert_eq!(
            parse_encrypted(&encrypted_element(&encrypted)).unwrap(),
            encrypted
        );

        for version in Version::ALL {
            assert_eq!(
                parse_device_list(&device_list_element(version, [5, 7])).unwrap(),
                vec![5, 7]
            );
        }
    }

    #[test]
    fn omemo_2_elements_round_trip() {
        let identity = KeyPair::generate().public;
        let bundle = Bundle {
            version: Version::Two,
            signed_pre_key_id: 3,
            signed_pre_key: KeyPair::generate().public,
            signature: vec![1; 64],
            identity,
            identity_ed25519: Some(identity.to_ed25519()),
            pre_keys: vec![(1, KeyPair::generate().public)],
        };
        let element = bundle_element(&bundle);
        assert!(element.is("bundle", NS_2));
        assert_eq!(parse_bundle(&element).unwrap(), bundle);
        let key = |jid: &str, rid, prekey| KeyElement {
            jid: jid.into(),
            rid,
            prekey,
            data: vec![rid as u8],
        };
        let encrypted = Encrypted {
            version: Version::Two,
            sid: 27183,
            keys: vec![
                key("juliet@capulet.lit", 31415, false),
                key("romeo@montague.lit", 1, true),
                key("juliet@capulet.lit", 12321, true),
            ],
            iv: Vec::new(),
            payload: None,
        };
        let element = encrypted_element(&encrypted);
        assert_eq!(
            element
                .get_child("header", NS_2)
                .unwrap()
                .children()
                .count(),
            2
        );
        let parsed = parse_encrypted(&element).unwrap();
        assert_eq!(parsed.keys.len(), 3);
        assert!(parsed.keys.contains(&encrypted.keys[2]));
        assert_eq!(parsed.payload, None);
    }

    #[test]
    fn parses_the_omemo_2_examples_from_the_specification() {
        let xml = "<encrypted xmlns='urn:xmpp:omemo:2'>
            <header sid='27183'>
              <keys jid='juliet@capulet.lit'>
                <key rid='31415'>QkFTRTY0</key>
                <key kex='true' rid='12321'>QkFTRTY0</key>
              </keys>
              <keys jid='romeo@montague.lit'>
                <key rid='4223'>QkFTRTY0</key>
              </keys>
            </header>
            <payload>QkFTRTY0</payload>
          </encrypted>";
        let parsed = parse_encrypted(&xml.parse().unwrap()).unwrap();
        assert_eq!(parsed.version, Version::Two);
        assert_eq!(parsed.keys.len(), 3);
        assert_eq!(parsed.keys[1].jid, "juliet@capulet.lit");
        assert!(parsed.keys[1].prekey);
        assert_eq!(parsed.keys[2].jid, "romeo@montague.lit");
        let list: Element = "<devices xmlns='urn:xmpp:omemo:2'>
              <device id='12345'/>
              <device id='4223' label='Gajim on Ubuntu Linux' labelsig='b64'/>
            </devices>"
            .parse()
            .unwrap();
        assert_eq!(parse_device_list(&list).unwrap(), vec![12345, 4223]);
    }

    #[test]
    fn parses_the_example_from_the_specification() {
        let xml = "<encrypted xmlns='eu.siacs.conversations.axolotl'>
            <header sid='27183'>
              <key rid='31415'>QkFTRTY0</key>
              <key prekey='true' rid='12321'>QkFTRTY0</key>
              <iv>QkFTRTY0</iv>
            </header>
            <payload>QkFTRTY0</payload>
          </encrypted>";
        let element: Element = xml.parse().unwrap();
        let parsed = parse_encrypted(&element).unwrap();
        assert_eq!(parsed.sid, 27183);
        assert_eq!(parsed.keys.len(), 2);
        assert!(parsed.keys[1].prekey);
        assert_eq!(parsed.keys[1].rid, 12321);

        let list: Element = "<list xmlns='eu.siacs.conversations.axolotl'>
              <device id='12345'/><device id='4223'/><device id='nope'/></list>"
            .parse()
            .unwrap();
        assert_eq!(parse_device_list(&list).unwrap(), vec![12345, 4223]);
    }
}
