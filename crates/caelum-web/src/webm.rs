// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Turns the WebM recordings of browsers into Ogg Opus (RFC 7845), the
//! format of voice messages, which more clients play. The sound itself stays
//! as the browser encoded it.

use std::io::Cursor;

use matroska_demuxer::{Frame, MatroskaFile, TrackType};
use ogg::writing::{PacketWriteEndInfo, PacketWriter};

/// How many samples an Opus packet holds at 48 kHz, by its first two bytes
/// (RFC 6716 section 3).
fn samples(packet: &[u8]) -> Option<u64> {
    let first = *packet.first()?;
    let frame = match first >> 3 {
        config @ 0..=11 => [480, 960, 1920, 2880][usize::from(config % 4)],
        config @ 12..=15 => [480, 960][usize::from(config % 2)],
        config => [120, 240, 480, 960][usize::from(config % 4)],
    };
    let frames = match first & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => packet.get(1)? & 0x3f,
    };
    Some(frame * u64::from(frames))
}

/// The Opus sound of a WebM file as an Ogg file.
pub fn to_ogg(webm: &[u8]) -> Result<Vec<u8>, String> {
    let mut file =
        MatroskaFile::open(Cursor::new(webm)).map_err(|e| format!("no WebM file: {e}"))?;
    let track = file
        .tracks()
        .iter()
        .find(|t| t.track_type() == TrackType::Audio && t.codec_id() == "A_OPUS")
        .ok_or("no Opus in it")?;
    let number = track.track_number().get();
    // The identification header is the same in both.
    let head = track
        .codec_private()
        .filter(|head| head.len() >= 19 && head.starts_with(b"OpusHead"))
        .ok_or("no Opus header in it")?
        .to_vec();

    let mut out = PacketWriter::new(Vec::new());
    // Any number will do for a file with one stream.
    let serial = 0x436f_6e66;
    let mut write = |packet: Vec<u8>, end, position| {
        out.write_packet(packet, serial, end, position)
            .map_err(|e| e.to_string())
    };
    write(head, PacketWriteEndInfo::EndPage, 0)?;
    let vendor = b"Caelum";
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    tags.extend_from_slice(vendor);
    tags.extend_from_slice(&0u32.to_le_bytes());
    write(tags, PacketWriteEndInfo::EndPage, 0)?;

    let mut position = 0;
    // The last packet says that it is.
    let mut last: Option<Vec<u8>> = None;
    let mut frame = Frame::default();
    while file.next_frame(&mut frame).map_err(|e| e.to_string())? {
        let Some(more) = samples(&frame.data).filter(|_| frame.track == number) else {
            continue;
        };
        if let Some(packet) = last.replace(std::mem::take(&mut frame.data)) {
            write(packet, PacketWriteEndInfo::NormalPacket, position)?;
        }
        position += more;
    }
    let packet = last.ok_or("no sound in it")?;
    write(packet, PacketWriteEndInfo::EndStream, position)?;
    Ok(out.into_inner())
}
