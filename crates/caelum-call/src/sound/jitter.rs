// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Evens out when the packets of a voice arrive: they are kept for a moment,
//! as short as the network allows, so that late ones are still in time.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use anyhow::{Result, anyhow};

use super::RATE;

const MS: usize = RATE as usize / 1000;
const FRAME: usize = 20 * MS;
/// Opus has no longer packet.
const LONGEST: usize = 120 * MS;
const LEAST_DELAY: usize = 40 * MS;
const MOST_DELAY: usize = 240 * MS;
/// Longer than this without packets is a pause in sending, not a loss.
const PAUSE: u64 = 400 * MS as u64;
/// Losses are filled in for this long, then there is silence.
const MOST_FILLED: usize = 80 * MS;
/// How often the delay is looked at.
const REVIEW: usize = 2_000 * MS;
/// Packets that come this much earlier than needed, all of them, come too
/// early.
const EARLY: usize = 2 * FRAME;

pub struct Jitter {
    decoder: opus::Decoder,
    packets: BTreeMap<u64, Arc<[u8]>>,
    /// The time of the packet to decode next, while playing.
    next: Option<u64>,
    decoded: VecDeque<f32>,
    scratch: Vec<f32>,
    /// How much to keep, in samples.
    delay: usize,
    /// Samples to put in between, so that a delay that grew takes effect
    /// while it plays.
    owed: usize,
    /// Samples filled in since the last packet.
    filled: usize,
    /// Since the last review: samples played, how early the latest packet
    /// came, and whether something was missing.
    played: usize,
    least: usize,
    gaps: bool,
}

impl Jitter {
    pub fn new() -> Result<Self> {
        Ok(Self {
            decoder: opus::Decoder::new(RATE, opus::Channels::Mono)
                .map_err(|e| anyhow!("cannot start the Opus decoder: {e}"))?,
            packets: BTreeMap::new(),
            next: None,
            decoded: VecDeque::new(),
            scratch: vec![0.; LONGEST],
            delay: LEAST_DELAY,
            owed: 0,
            filled: 0,
            played: 0,
            least: usize::MAX,
            gaps: false,
        })
    }

    /// Adds the packet sent at `time`, in samples.
    pub fn push(&mut self, time: u64, data: Arc<[u8]>) {
        if let Some(next) = self.next {
            let Some(early) = time.checked_sub(next) else {
                // Its place was filled in already.
                self.gaps = true;
                self.lengthen(10 * MS);
                return;
            };
            self.least = self.least.min(early as usize + self.decoded.len());
        }
        self.packets.insert(time, data);
        // The sender's clock jumped, or nothing took any for long.
        while self.packets.len() > 100 {
            self.packets.pop_first();
            self.next = None;
        }
    }

    fn lengthen(&mut self, by: usize) {
        let delay = (self.delay + by).min(MOST_DELAY);
        self.owed += delay - self.delay;
        self.delay = delay;
    }

    /// How much is kept, in samples, as far as the times say.
    fn kept(&self) -> usize {
        match (
            self.packets.first_key_value(),
            self.packets.last_key_value(),
        ) {
            (Some((first, _)), Some((last, _))) => (last - first) as usize + FRAME,
            _ => 0,
        }
    }

    /// Adds the next samples to `out`. Says whether there were any.
    pub fn mix(&mut self, out: &mut [f32]) -> bool {
        while self.decoded.len() < out.len() {
            if !self.decode() {
                break;
            }
        }
        self.review(out.len());
        let count = self.decoded.len().min(out.len());
        for (out, sample) in out.iter_mut().zip(self.decoded.drain(..count)) {
            *out += sample;
        }
        count > 0
    }

    /// Decodes or fills in one packet's worth. `false` while there is
    /// nothing to play.
    fn decode(&mut self) -> bool {
        let next = match self.next {
            Some(next) => next,
            None => {
                let Some((&first, _)) = self.packets.first_key_value() else {
                    return false;
                };
                if self.kept() < self.delay {
                    return false;
                }
                self.next = Some(first);
                self.owed = 0;
                first
            }
        };
        if self.owed >= FRAME && !self.packets.is_empty() {
            self.owed -= FRAME;
            self.fill(next, FRAME);
            self.next = Some(next);
            return true;
        }
        let Some((&first, data)) = self.packets.first_key_value() else {
            // It ran dry. Whatever comes next is waited for a little longer.
            if self.filled >= MOST_FILLED {
                self.next = None;
                self.filled = 0;
                return false;
            }
            return self.fill(next, FRAME);
        };
        if first > next {
            let gap = first - next;
            if gap > PAUSE || self.filled >= MOST_FILLED {
                self.next = Some(first);
                self.filled = 0;
                return true;
            }
            if gap == FRAME as u64 {
                // A packet also holds a little of the one before it.
                let data = data.clone();
                let fixed = self
                    .decoder
                    .decode_float(&data, &mut self.scratch[..FRAME], true);
                if let Ok(count) = fixed {
                    self.took(next, count);
                    return true;
                }
            }
            return self.fill(next, FRAME.min(gap as usize));
        }
        let (time, data) = self.packets.pop_first().expect("there is a first");
        self.filled = 0;
        match self.decoder.decode_float(&data, &mut self.scratch, false) {
            Ok(count) => {
                self.took(time, count);
                true
            }
            Err(e) => {
                log::debug!("call: a damaged packet of sound: {e}");
                self.fill(time, FRAME)
            }
        }
    }

    fn took(&mut self, time: u64, count: usize) {
        self.next = Some(time + count as u64);
        self.decoded.extend(&self.scratch[..count]);
    }

    /// Lets the decoder guess what was lost.
    fn fill(&mut self, time: u64, count: usize) -> bool {
        // It guesses in steps of 2.5 ms.
        let count = (count / 120).max(1) * 120;
        if self.filled == 0 {
            self.gaps = true;
        }
        self.filled += count;
        let guessed = self
            .decoder
            .decode_float(&[], &mut self.scratch[..count], false);
        if guessed.is_err() {
            self.scratch[..count].fill(0.);
        }
        self.took(time, count);
        true
    }

    /// Now and then makes the delay fit what the network does.
    fn review(&mut self, played: usize) {
        if self.next.is_none() {
            return;
        }
        self.played += played;
        if self.played < REVIEW {
            return;
        }
        self.played = 0;
        let least = std::mem::replace(&mut self.least, usize::MAX);
        if std::mem::take(&mut self.gaps) {
            self.lengthen(10 * MS);
        } else if least != usize::MAX
            && least > EARLY
            // A packet is left out, which is hardly heard.
            && let Some((time, data)) = self.packets.pop_first()
            && let Ok(count) = self.decoder.decode_float(&data, &mut self.scratch, false)
        {
            self.next = Some(time + count as u64);
            self.delay = self.delay.saturating_sub(count).max(LEAST_DELAY);
            // After a stall of the network there is much more.
            if least > EARLY + 5 * FRAME {
                self.played = REVIEW - 200 * MS;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: usize = 10 * MS;

    fn voice(packets: usize) -> Vec<Arc<[u8]>> {
        let mut encoder =
            opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Voip).unwrap();
        encoder.set_inband_fec(true).unwrap();
        encoder.set_packet_loss_perc(10).unwrap();
        (0..packets)
            .map(|p| {
                let samples: Vec<f32> = (0..FRAME)
                    .map(|i| {
                        let t = (p * FRAME + i) as f32 / RATE as f32;
                        (t * 300. * std::f32::consts::TAU).sin() * 0.4
                    })
                    .collect();
                encoder.encode_vec_float(&samples, 1500).unwrap().into()
            })
            .collect()
    }

    fn loudness(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    }

    /// Plays 10 ms at a time, with the packets arriving at the given times
    /// in milliseconds.
    fn play(jitter: &mut Jitter, arrivals: &[(usize, usize)], ms: usize) -> Vec<f32> {
        let packets = voice(arrivals.iter().map(|(p, _)| p + 1).max().unwrap());
        let mut out = Vec::new();
        for now in (0..ms).step_by(10) {
            for (packet, _) in arrivals
                .iter()
                .filter(|(_, at)| (now..now + 10).contains(at))
            {
                jitter.push((*packet * FRAME) as u64, packets[*packet].clone());
            }
            let mut piece = vec![0.; STEP];
            jitter.mix(&mut piece);
            out.extend(piece);
        }
        out
    }

    #[test]
    fn packets_out_of_order_play_in_order() {
        let mut jitter = Jitter::new().unwrap();
        let mut arrivals: Vec<_> = (0..50).map(|p| (p, p * 20)).collect();
        for pair in arrivals[4..].as_chunks_mut::<4>().0 {
            (pair[1].1, pair[2].1) = (pair[2].1, pair[1].1);
        }
        let out = play(&mut jitter, &arrivals, 1000);
        // No gap once it plays.
        for piece in out[100 * MS..].chunks(STEP) {
            assert!(loudness(piece) > 0.2);
        }
    }

    #[test]
    fn a_lost_packet_is_filled_in() {
        let mut jitter = Jitter::new().unwrap();
        let arrivals: Vec<_> = (0..50)
            .filter(|p| p % 10 != 9)
            .map(|p| (p, p * 20))
            .collect();
        let out = play(&mut jitter, &arrivals, 900);
        // What is made up is quieter, but no gap. How quiet differs between
        // libopus on x86_64 and on arm64.
        let quietest = out[100 * MS..]
            .chunks(STEP)
            .map(loudness)
            .fold(f32::INFINITY, f32::min);
        assert!(quietest > 0.01, "{quietest}");
    }

    #[test]
    fn a_pause_ends_in_silence_and_then_goes_on() {
        let mut jitter = Jitter::new().unwrap();
        let mut arrivals: Vec<_> = (0..20).map(|p| (p, p * 20)).collect();
        arrivals.extend((60..100).map(|p| (p, p * 20)));
        let out = play(&mut jitter, &arrivals, 2000);
        assert_eq!(loudness(&out[800 * MS..1100 * MS]), 0.);
        assert!(loudness(&out[1400 * MS..1900 * MS]) > 0.2);
    }

    #[test]
    fn an_uneven_network_gets_more_delay_and_a_stall_is_caught_up() {
        let mut jitter = Jitter::new().unwrap();
        // Every fifth packet is 90 ms late.
        let arrivals: Vec<_> = (0..500)
            .map(|p| (p, p * 20 + if p % 5 == 4 { 90 } else { 0 }))
            .collect();
        let out = play(&mut jitter, &arrivals, 10_000);
        assert!(jitter.delay >= 80 * MS, "{}", jitter.delay / MS);
        for piece in out[8000 * MS..9900 * MS].chunks(STEP) {
            assert!(loudness(piece) > 0.2, "{}", loudness(piece));
        }

        // Half a second of the network's standing still comes in at once.
        let mut jitter = Jitter::new().unwrap();
        let arrivals: Vec<_> = (0..1000)
            .map(|p| {
                (
                    p,
                    if (100..125).contains(&p) {
                        2500
                    } else {
                        p * 20
                    },
                )
            })
            .collect();
        play(&mut jitter, &arrivals, 19_900);
        assert!(
            jitter.kept() <= jitter.delay + 3 * FRAME,
            "{}",
            jitter.kept() / MS
        );
    }
}
