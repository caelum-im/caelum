//! Anemo's OMEMO against python-omemo's oldmemo and twomemo backends,
//! independent implementations of legacy OMEMO and OMEMO 2, through the
//! same XML they would send.
//!
//! Needs a Python with `oldmemo[xml]` and `twomemo[xml]` installed:
//!
//! ```sh
//! python3 -m venv /tmp/omemo-venv && /tmp/omemo-venv/bin/pip install 'oldmemo[xml]' 'twomemo[xml]'
//! ANEMO_OMEMO_PYTHON=/tmp/omemo-venv/bin/python \
//!     cargo test -p anemo-omemo --test interop -- --ignored
//! ```

use std::io::{BufRead as _, BufReader, Write as _};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use anemo_omemo::{Omemo, Version, xml};
use minidom::Element;
use serde_json::{Value, json};

const ANEMO: &str = "anemo@example.org";
const PYTHON: &str = "python@example.org";

struct Peer {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Peer {
    fn start(version: Version) -> Self {
        let python = std::env::var("ANEMO_OMEMO_PYTHON")
            .expect("set ANEMO_OMEMO_PYTHON to a Python with python-omemo installed");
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

/// Publishes a Anemo device's device list and bundle to the peer.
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
        "jid": ANEMO,
        "device_list": String::from(&xml::device_list_element(version, ids)),
        "bundles": bundles,
    }));
}

/// Encrypts with Anemo and returns the XML.
fn anemo_encrypt(omemo: &mut Omemo, body: &str) -> String {
    let recipients = omemo.recipients(&[PYTHON]);
    assert!(!recipients.is_empty(), "no session with the peer");
    let version = recipients[0].version;
    String::from(&xml::encrypted_element(
        &omemo
            .encrypt(version, &recipients, Some(body.as_bytes()))
            .unwrap(),
    ))
}

fn anemo_decrypt(omemo: &mut Omemo, xml: &str) -> Option<String> {
    let encrypted = xml::parse_encrypted(&parse(xml)).unwrap();
    omemo.decrypt(PYTHON, &encrypted).unwrap().plaintext
}

fn python_decrypt(peer: &mut Peer, xml: &str) -> Value {
    peer.call(json!({"op": "decrypt", "from": ANEMO, "xml": xml}))
}

fn python_encrypt(peer: &mut Peer, body: &str) -> String {
    text(&peer.call(json!({"op": "encrypt", "to": ANEMO, "body": body}))["xml"]).to_owned()
}

#[test]
#[ignore = "needs ANEMO_OMEMO_PYTHON; see the module docs"]
fn anemo_starts_a_session_with_python_omemo() {
    for version in Version::ALL {
        anemo_starts_a_session(version);
    }
}

fn anemo_starts_a_session(version: Version) {
    let mut peer = Peer::start(version);
    let init = peer.call(json!({"op": "init", "jid": PYTHON}));
    let python_device = init["device_id"].as_u64().unwrap() as u32;

    let mut anemo = Omemo::in_memory();
    publish(&mut peer, version, &mut [&mut anemo]);

    // Anemo reads python-omemo's device list and bundle, checks the
    // signed pre key's signature, and starts the session.
    let list = xml::parse_device_list(&parse(text(&init["device_list"]))).unwrap();
    assert_eq!(list, vec![python_device]);
    anemo.set_device_list(version, PYTHON, list).unwrap();
    let bundle = xml::parse_bundle(&parse(text(&init["bundle"]))).unwrap();
    assert_eq!(bundle.version, version);
    anemo.build_session(PYTHON, python_device, &bundle).unwrap();

    let first = anemo_encrypt(&mut anemo, "Hello from Anemo ✓");
    assert!(starts_session(&first));
    let reply = python_decrypt(&mut peer, &first);
    assert_eq!(text(&reply["body"]), "Hello from Anemo ✓");
    assert_eq!(reply["device"].as_u64(), Some(u64::from(anemo.device_id())));
    // Anything python-omemo sent on its own (an empty message completing
    // the session) must decrypt too.
    for sent in reply["sent"].as_array().unwrap() {
        assert_eq!(anemo_decrypt(&mut anemo, text(sent)), None);
    }

    // Back and forth, so both sides step the ratchet several times.
    for round in 0..4 {
        let answer = python_encrypt(&mut peer, &format!("python round {round}"));
        assert_eq!(
            anemo_decrypt(&mut anemo, &answer).as_deref(),
            Some(format!("python round {round}").as_str())
        );
        for i in 0..2 {
            let body = format!("anemo round {round}.{i}");
            let xml = anemo_encrypt(&mut anemo, &body);
            assert!(!starts_session(&xml), "the session is confirmed");
            assert_eq!(text(&python_decrypt(&mut peer, &xml)["body"]), body);
        }
    }

    // Out of order, both ways.
    let ours: Vec<String> = (0..3)
        .map(|i| anemo_encrypt(&mut anemo, &format!("ours {i}")))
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
            anemo_decrypt(&mut anemo, &theirs[i]).as_deref(),
            Some(format!("theirs {i}").as_str())
        );
    }
}

#[test]
#[ignore = "needs ANEMO_OMEMO_PYTHON; see the module docs"]
fn python_omemo_starts_a_session_with_anemo() {
    for version in Version::ALL {
        python_omemo_starts_a_session(version);
    }
}

fn python_omemo_starts_a_session(version: Version) {
    let mut peer = Peer::start(version);
    let init = peer.call(json!({"op": "init", "jid": PYTHON}));
    let python_device = init["device_id"].as_u64().unwrap() as u32;

    let mut anemo = Omemo::in_memory();
    let mut second = Omemo::in_memory();
    // python-omemo builds sessions from Anemo bundles, checking the
    // XEdDSA signatures Anemo made.
    publish(&mut peer, version, &mut [&mut anemo, &mut second]);
    anemo
        .set_device_list(version, PYTHON, vec![python_device])
        .unwrap();
    second
        .set_device_list(version, PYTHON, vec![python_device])
        .unwrap();

    let first = python_encrypt(&mut peer, "Hello from python-omemo");
    assert!(starts_session(&first));
    // Both Anemo devices can read it, each with its own pre key.
    assert_eq!(
        anemo_decrypt(&mut anemo, &first).as_deref(),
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
    assert!(anemo.bundle_needs_publishing(version));

    let answer = anemo_encrypt(&mut anemo, "Hello back");
    assert!(!starts_session(&answer), "answering an existing session");
    assert_eq!(
        text(&python_decrypt(&mut peer, &answer)["body"]),
        "Hello back"
    );
    let next = python_encrypt(&mut peer, "confirmed");
    assert_eq!(
        anemo_decrypt(&mut anemo, &next).as_deref(),
        Some("confirmed")
    );
}
