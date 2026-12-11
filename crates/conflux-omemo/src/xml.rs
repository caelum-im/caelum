//! The XML of legacy OMEMO (XEP-0384 version 0.3,
//! `eu.siacs.conversations.axolotl`): device lists, bundles and encrypted
//! messages.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use minidom::Element;
use minidom::rxml::NcName;

use crate::Error;
use crate::keys::PublicKey;

pub const NS: &str = "eu.siacs.conversations.axolotl";
/// The PEP node of a user's device list.
pub const DEVICE_LIST_NODE: &str = "eu.siacs.conversations.axolotl.devicelist";
/// The fallback body for clients without OMEMO.
pub const FALLBACK_BODY: &str = "I sent you an OMEMO encrypted message but your client doesn’t seem to support that. Find more information on https://conversations.im/omemo";

/// The PEP node of one device's bundle.
pub fn bundle_node(device: u32) -> String {
    format!("eu.siacs.conversations.axolotl.bundles:{device}")
}

/// The public keys a device publishes so others can start sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bundle {
    pub signed_pre_key_id: u32,
    pub signed_pre_key: PublicKey,
    /// XEdDSA signature of the serialized signed pre key, by the identity key.
    pub signature: Vec<u8>,
    pub identity: PublicKey,
    pub pre_keys: Vec<(u32, PublicKey)>,
}

/// One copy of the message key, for one device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyElement {
    pub rid: u32,
    /// A pre-key message, which starts a session.
    pub prekey: bool,
    pub data: Vec<u8>,
}

/// An `<encrypted/>` element. Without payload it only carries keys
/// (a key transport message, which builds or advances sessions).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encrypted {
    pub sid: u32,
    pub keys: Vec<KeyElement>,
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
    element
        .get_child(name, NS)
        .ok_or(Error::InvalidMessage("missing element"))
}

pub fn device_list_element(devices: impl IntoIterator<Item = u32>) -> Element {
    Element::builder("list", NS)
        .append_all(devices.into_iter().map(|id| {
            Element::builder("device", NS)
                .attr(name("id"), id.to_string())
                .build()
        }))
        .build()
}

/// The device ids in a `<list/>`; ids that are not numbers are skipped.
pub fn parse_device_list(list: &Element) -> Result<Vec<u32>, Error> {
    if !list.is("list", NS) {
        return Err(Error::InvalidMessage("not a device list"));
    }
    Ok(list
        .children()
        .filter(|c| c.is("device", NS))
        .filter_map(|c| number(c, "id").ok())
        .filter(|&id| id != 0)
        .collect())
}

pub fn bundle_element(bundle: &Bundle) -> Element {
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

pub fn parse_bundle(bundle: &Element) -> Result<Bundle, Error> {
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
        signed_pre_key_id: number(signed, "signedPreKeyId")?,
        signed_pre_key: PublicKey::parse(&unb64(&signed.text())?)?,
        signature: unb64(&child(bundle, "signedPreKeySignature")?.text())?,
        identity: PublicKey::parse(&unb64(&child(bundle, "identityKey")?.text())?)?,
        pre_keys,
    })
}

pub fn encrypted_element(encrypted: &Encrypted) -> Element {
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

pub fn parse_encrypted(encrypted: &Element) -> Result<Encrypted, Error> {
    if !encrypted.is("encrypted", NS) {
        return Err(Error::InvalidMessage("not an encrypted element"));
    }
    let header = child(encrypted, "header")?;
    let keys = header
        .children()
        .filter(|c| c.is("key", NS))
        .filter_map(|c| {
            Some(KeyElement {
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
            sid: 27183,
            keys: vec![
                KeyElement {
                    rid: 31415,
                    prekey: true,
                    data: vec![1, 2, 3],
                },
                KeyElement {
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

        assert_eq!(
            parse_device_list(&device_list_element([5, 7])).unwrap(),
            vec![5, 7]
        );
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
