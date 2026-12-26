// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Tries `src/webm.rs`, which needs no browser, on what Chromium recorded
//! from its test microphone in a second and a half.

#[path = "../src/webm.rs"]
mod webm;

use std::io::Cursor;

#[test]
fn a_recording_becomes_ogg_opus() {
    let ogg = webm::to_ogg(include_bytes!("voice.webm")).unwrap();
    let mut packets = ogg::reading::PacketReader::new(Cursor::new(ogg));
    let head = packets.read_packet_expected().unwrap();
    assert!(head.first_in_stream() && head.data.starts_with(b"OpusHead"));
    let tags = packets.read_packet_expected().unwrap();
    assert!(tags.data.starts_with(b"OpusTags"));
    let mut last = None;
    while let Some(packet) = packets.read_packet().unwrap() {
        last = Some(packet);
    }
    let last = last.unwrap();
    assert!(last.last_in_stream());
    let seconds = last.absgp_page() as f64 / 48_000.;
    assert!((1.3..1.7).contains(&seconds), "{seconds} s");
}

#[test]
fn what_is_no_recording_is_refused() {
    let whole = include_bytes!("voice.webm");
    assert!(webm::to_ogg(b"no WebM").is_err());
    assert!(webm::to_ogg(&whole[..200]).is_err());
}
