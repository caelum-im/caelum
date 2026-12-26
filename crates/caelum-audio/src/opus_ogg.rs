// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Ogg Opus (RFC 7845), the format of voice messages: Matrix clients send
//! it (MSC3245), and so do Conversations and its forks on newer Android.

use std::io::{Read, Seek, Write};

use anyhow::{Context as _, Result, anyhow, bail};
use ogg::writing::PacketWriteEndInfo;
use opus::{Application, Bitrate, Channels};

/// Opus works at 48 kHz, whatever rate the audio had.
pub const RATE: u32 = 48_000;
/// 20 ms frames, as voice calls and voice messages use.
const FRAME: usize = RATE as usize / 50;
/// Enough for speech in mono.
const BITRATE: i32 = 32_000;
/// The longest Opus frame there is: 120 ms.
pub const MAX_FRAME: usize = RATE as usize * 120 / 1000;

/// Writes mono audio at 48 kHz as an Ogg Opus stream.
pub struct OpusWriter<W: Write> {
    ogg: ogg::writing::PacketWriter<'static, W>,
    encoder: opus::Encoder,
    serial: u32,
    pre_skip: u64,
    /// Samples waiting for a whole frame.
    pending: Vec<f32>,
    /// Samples encoded so far, the encoder's lookahead included.
    encoded: u64,
    /// Samples given, without padding.
    given: u64,
    packet: Vec<u8>,
}

impl<W: Write> OpusWriter<W> {
    pub fn new(out: W) -> Result<Self> {
        let mut encoder = opus::Encoder::new(RATE, Channels::Mono, Application::Voip)
            .map_err(|e| anyhow!("cannot start the Opus encoder: {e}"))?;
        encoder
            .set_bitrate(Bitrate::Bits(BITRATE))
            .map_err(|e| anyhow!("cannot set the Opus bitrate: {e}"))?;
        let pre_skip = encoder
            .get_lookahead()
            .map_err(|e| anyhow!("cannot ask the Opus encoder for its delay: {e}"))?;
        let pre_skip = u16::try_from(pre_skip).context("the Opus delay is too long")?;
        let mut ogg = ogg::writing::PacketWriter::new(out);
        // Any number will do for a file with one stream.
        let serial = 0x436f_6e66;
        // RFC 7845 section 5.1: the identification header.
        let mut head = b"OpusHead".to_vec();
        head.push(1);
        head.push(1);
        head.extend_from_slice(&pre_skip.to_le_bytes());
        head.extend_from_slice(&RATE.to_le_bytes());
        head.extend_from_slice(&0i16.to_le_bytes());
        head.push(0);
        ogg.write_packet(head, serial, PacketWriteEndInfo::EndPage, 0)?;
        // Section 5.2: the comment header.
        let vendor = b"Caelum";
        let mut tags = b"OpusTags".to_vec();
        tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        tags.extend_from_slice(vendor);
        tags.extend_from_slice(&0u32.to_le_bytes());
        ogg.write_packet(tags, serial, PacketWriteEndInfo::EndPage, 0)?;
        Ok(Self {
            ogg,
            encoder,
            serial,
            pre_skip: u64::from(pre_skip),
            pending: Vec::with_capacity(FRAME),
            encoded: 0,
            given: 0,
            packet: vec![0; 4000],
        })
    }

    /// Adds samples, each between -1 and 1.
    pub fn write(&mut self, samples: &[f32]) -> Result<()> {
        self.given += samples.len() as u64;
        for &sample in samples {
            self.pending.push(sample);
            if self.pending.len() == FRAME {
                self.encode_pending(PacketWriteEndInfo::NormalPacket)?;
            }
        }
        Ok(())
    }

    /// How much audio was written, in samples.
    pub fn samples(&self) -> u64 {
        self.given
    }

    /// Ends the stream, padding its last frame with silence, and hands back
    /// what it was written to.
    pub fn finish(mut self) -> Result<W> {
        self.pending.resize(FRAME, 0.0);
        self.encode_pending(PacketWriteEndInfo::EndStream)?;
        Ok(self.ogg.into_inner())
    }

    fn encode_pending(&mut self, end: PacketWriteEndInfo) -> Result<()> {
        let len = self
            .encoder
            .encode_float(&self.pending, &mut self.packet)
            .map_err(|e| anyhow!("cannot encode Opus: {e}"))?;
        self.pending.clear();
        self.encoded += FRAME as u64;
        // The last page's position says where the audio ends, so that
        // players drop the padding (RFC 7845 section 4.4).
        let position = match end {
            PacketWriteEndInfo::EndStream => self.pre_skip + self.given,
            _ => self.encoded,
        };
        self.ogg
            .write_packet(self.packet[..len].to_vec(), self.serial, end, position)?;
        Ok(())
    }
}

/// Decoded audio: interleaved samples at [`RATE`].
pub struct Decoded {
    pub channels: u16,
    pub samples: Vec<f32>,
}

/// Decodes an Ogg Opus stream, or says it is none (`Ok(None)`).
pub fn decode(input: impl Read + Seek) -> Result<Option<Decoded>> {
    let mut reader = ogg::reading::PacketReader::new(input);
    let Ok(Some(head)) = reader.read_packet() else {
        return Ok(None);
    };
    let head = head.data;
    if head.len() < 19 || &head[..8] != b"OpusHead" {
        return Ok(None);
    }
    let channels = head[9];
    let pre_skip = u16::from_le_bytes([head[10], head[11]]) as usize;
    let mapping = head[18];
    let opus_channels = match (channels, mapping) {
        (1, 0) => Channels::Mono,
        (2, 0) => Channels::Stereo,
        _ => bail!("Opus with {channels} channels (mapping {mapping}) is not supported"),
    };
    let channels = usize::from(channels);
    // The comment header.
    reader
        .read_packet_expected()
        .context("the Opus stream ends after its header")?;
    let mut decoder = opus::Decoder::new(RATE, opus_channels)
        .map_err(|e| anyhow!("cannot start the Opus decoder: {e}"))?;
    let mut samples = Vec::new();
    let mut frame = vec![0f32; MAX_FRAME * channels];
    let mut end = None;
    while let Some(packet) = reader.read_packet().context("cannot read the Ogg stream")? {
        let decoded = decoder
            .decode_float(&packet.data, &mut frame, false)
            .map_err(|e| anyhow!("cannot decode Opus: {e}"))?;
        samples.extend_from_slice(&frame[..decoded * channels]);
        if packet.last_in_stream() {
            end = Some(packet.absgp_page());
            break;
        }
    }
    // The final position says where the audio ends.
    if let Some(end) = end.and_then(|e| usize::try_from(e).ok()) {
        samples.truncate(end * channels);
    }
    let skip = (pre_skip * channels).min(samples.len());
    samples.drain(..skip);
    Ok(Some(Decoded {
        channels: channels as u16,
        samples,
    }))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn tone(seconds: f32) -> Vec<f32> {
        let count = (RATE as f32 * seconds) as usize;
        (0..count)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.5)
            .collect()
    }

    #[test]
    fn written_audio_decodes_to_the_same_length() {
        let audio = tone(1.23);
        let mut writer = OpusWriter::new(Cursor::new(Vec::new())).unwrap();
        // In uneven pieces, as a microphone gives them.
        for piece in audio.chunks(777) {
            writer.write(piece).unwrap();
        }
        assert_eq!(writer.samples(), audio.len() as u64);
        let file = writer.finish().unwrap().into_inner();
        assert_eq!(&file[..4], b"OggS");

        let decoded = decode(Cursor::new(file)).unwrap().expect("an Opus stream");
        assert_eq!(decoded.channels, 1);
        assert_eq!(decoded.samples.len(), audio.len());
        // Lossy, but the tone is still there: compare loudness.
        let rms = |s: &[f32]| (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt();
        let middle = audio.len() / 4..audio.len() * 3 / 4;
        let (want, got) = (rms(&audio[middle.clone()]), rms(&decoded.samples[middle]));
        assert!(
            (want - got).abs() < 0.05,
            "loudness {got} instead of {want}"
        );
    }

    #[test]
    fn other_files_are_no_opus() {
        assert!(
            decode(Cursor::new(b"RIFF....WAVEfmt ".to_vec()))
                .unwrap()
                .is_none()
        );
        assert!(decode(Cursor::new(Vec::new())).unwrap().is_none());
    }
}
