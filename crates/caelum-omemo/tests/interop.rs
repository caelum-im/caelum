// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Vireo's OMEMO against python-omemo's oldmemo and twomemo backends,
//! independent implementations of legacy OMEMO and OMEMO 2, through the
//! same XML they would send.
//!
//! Needs a Python with `oldmemo[xml]` and `twomemo[xml]` installed:
//!
//! ```sh
//! python3 -m venv /tmp/omemo-venv && /tmp/omemo-venv/bin/pip install 'oldmemo[xml]' 'twomemo[xml]'
//! CAELUM_OMEMO_PYTHON=/tmp/omemo-venv/bin/python \
//!     cargo test -p caelum-omemo --test interop -- --ignored
//! ```

use std::io::{BufRead as _, BufReader, Write as _};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use caelum_omemo::{Omemo, Version, xml};
use minidom::Element;
use serde_json::{Value, json};

const VIREO: &str = "vireo@example.org";
const PYTHON: &str = "python@example.org";

struct Peer {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Peer {
    fn start(version: Version) -> Self {
        let python = std::env::var("CAELUM_OMEMO_PYTHON")
            .expect("set CAELUM_OMEMO_PYTHON to a Python with python-omemo installed");
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/omemo_peer.py");
        let backend = match version {
            Version::Legacy => "oldmemo",
            Version::Two => "twomemo",
        };
        let mut child = Command::new(python)
            .args(["-I", script, backend])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the Python peer");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
        }
    }

    fn call(&mut self, request: Value) -> Value {
        writeln!(self.stdin, "{request}").unwrap();
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).expect("a JSON reply");
        if let Some(error) = reply.get("error") {
            panic!("python-omemo failed on {}: {error}", request["op"]);
        }
        reply
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn parse(xml: &str) -> Element {
    xml.parse().expect("well-formed XML")
}

fn text(value: &Value) -> &str {
    value.as_str().expect("a string")
}

/// Whether an encrypted message starts a session (a pre-key message or
/// key exchange).
fn starts_session(xml: &str) -> bool {
    xml::parse_encrypted(&parse(xml)).unwrap().keys[0].prekey
}

/// Publishes a Vireo device's device list and bundle to the peer.
fn publish(peer: &mut Peer, version: Version, devices: &mut [&mut Omemo]) {
    let ids: Vec<u32> = devices.iter().map(|d| d.device_id()).collect();
    let bundles: serde_json::Map<String, Value> = devices
        .iter_mut()
        .map(|d| {
            (
                d.device_id().to_string(),
                String::from(&xml::bundle_element(&d.bundle(version))).into(),
            )
        })
        .collect();
    peer.call(json!({
        "op": "publish",
        "jid": VIREO,
        "device_list": String::from(&xml::device_list_element(version, ids)),
        "bundles": bundles,
    }));
}

/// Encrypts with Vireo and returns the XML.
fn vireo_encrypt(omemo: &mut Omemo, body: &str) -> String {
    let recipients = omemo.recipients(&[PYTHON]);
    assert!(!recipients.is_empty(), "no session with the peer");
    let version = recipients[0].version;
    String::from(&xml::encrypted_element(
        &omemo
            .encrypt(version, &recipients, Some(body.as_bytes()))
            .unwrap(),
    ))
}

fn vireo_decrypt(omemo: &mut Omemo, xml: &str) -> Option<String> {
    let encrypted = xml::parse_encrypted(&parse(xml)).unwrap();
    omemo.decrypt(PYTHON, &encrypted).unwrap().plaintext
}

fn python_decrypt(peer: &mut Peer, xml: &str) -> Value {
    peer.call(json!({"op": "decrypt", "from": VIREO, "xml": xml}))
}

fn python_encrypt(peer: &mut Peer, body: &str) -> String {
    text(&peer.call(json!({"op": "encrypt", "to": VIREO, "body": body}))["xml"]).to_owned()
}

#[test]
#[ignore = "needs CAELUM_OMEMO_PYTHON; see the module docs"]
fn vireo_starts_a_session_with_python_omemo() {
    for version in Version::ALL {
        vireo_starts_a_session(version);
    }
}

fn vireo_starts_a_session(version: Version) {
    let mut peer = Peer::start(version);
    let init = peer.call(json!({"op": "init", "jid": PYTHON}));
    let python_device = init["device_id"].as_u64().unwrap() as u32;

    let mut vireo = Omemo::in_memory();
    publish(&mut peer, version, &mut [&mut vireo]);

    // Vireo reads python-omemo's device list and bundle, checks the
    // signed pre key's signature, and starts the session.
    let list = xml::parse_device_list(&parse(text(&init["device_list"]))).unwrap();
    assert_eq!(list, vec![python_device]);
    vireo.set_device_list(version, PYTHON, list).unwrap();
    let bundle = xml::parse_bundle(&parse(text(&init["bundle"]))).unwrap();
    assert_eq!(bundle.version, version);
    vireo.build_session(PYTHON, python_device, &bundle).unwrap();

    let first = vireo_encrypt(&mut vireo, "Hello from Vireo ✓");
    assert!(starts_session(&first));
    let reply = python_decrypt(&mut peer, &first);
    assert_eq!(text(&reply["body"]), "Hello from Vireo ✓");
    assert_eq!(reply["device"].as_u64(), Some(u64::from(vireo.device_id())));
    // Anything python-omemo sent on its own (an empty message completing
    // the session) must decrypt too.
    for sent in reply["sent"].as_array().unwrap() {
        assert_eq!(vireo_decrypt(&mut vireo, text(sent)), None);
    }

    // Back and forth, so both sides step the ratchet several times.
    for round in 0..4 {
        let answer = python_encrypt(&mut peer, &format!("python round {round}"));
        assert_eq!(
            vireo_decrypt(&mut vireo, &answer).as_deref(),
            Some(format!("python round {round}").as_str())
        );
        for i in 0..2 {
            let body = format!("vireo round {round}.{i}");
            let xml = vireo_encrypt(&mut vireo, &body);
            assert!(!starts_session(&xml), "the session is confirmed");
            assert_eq!(text(&python_decrypt(&mut peer, &xml)["body"]), body);
        }
    }

    // Out of order, both ways.
    let ours: Vec<String> = (0..3)
        .map(|i| vireo_encrypt(&mut vireo, &format!("ours {i}")))
        .collect();
    for i in [2, 0, 1] {
        assert_eq!(
            text(&python_decrypt(&mut peer, &ours[i])["body"]),
            format!("ours {i}")
        );
    }
    let theirs: Vec<String> = (0..3)
        .map(|i| python_encrypt(&mut peer, &format!("theirs {i}")))
        .collect();
    for i in [1, 2, 0] {
        assert_eq!(
            vireo_decrypt(&mut vireo, &theirs[i]).as_deref(),
            Some(format!("theirs {i}").as_str())
        );
    }
}

#[test]
#[ignore = "needs CAELUM_OMEMO_PYTHON; see the module docs"]
fn python_omemo_starts_a_session_with_vireo() {
    for version in Version::ALL {
        python_omemo_starts_a_session(version);
    }
}

fn python_omemo_starts_a_session(version: Version) {
    let mut peer = Peer::start(version);
    let init = peer.call(json!({"op": "init", "jid": PYTHON}));
    let python_device = init["device_id"].as_u64().unwrap() as u32;

    let mut vireo = Omemo::in_memory();
    let mut second = Omemo::in_memory();
    // python-omemo builds sessions from Vireo bundles, checking the
    // XEdDSA signatures Vireo made.
    publish(&mut peer, version, &mut [&mut vireo, &mut second]);
    vireo
        .set_device_list(version, PYTHON, vec![python_device])
        .unwrap();
    second
        .set_device_list(version, PYTHON, vec![python_device])
        .unwrap();

    let first = python_encrypt(&mut peer, "Hello from python-omemo");
    assert!(starts_session(&first));
    // Both Vireo devices can read it, each with its own pre key.
    assert_eq!(
        vireo_decrypt(&mut vireo, &first).as_deref(),
        Some("Hello from python-omemo")
    );
    let encrypted = xml::parse_encrypted(&parse(&first)).unwrap();
    assert_eq!(
        second
            .decrypt(PYTHON, &encrypted)
            .unwrap()
            .plaintext
            .as_deref(),
        Some("Hello from python-omemo")
    );
    // The pre key is used up, so the bundle changes.
    assert!(vireo.bundle_needs_publishing(version));

    let answer = vireo_encrypt(&mut vireo, "Hello back");
    assert!(!starts_session(&answer), "answering an existing session");
    assert_eq!(
        text(&python_decrypt(&mut peer, &answer)["body"]),
        "Hello back"
    );
    let next = python_encrypt(&mut peer, "confirmed");
    assert_eq!(
        vireo_decrypt(&mut vireo, &next).as_deref(),
        Some("confirmed")
    );
}
