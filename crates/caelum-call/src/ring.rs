// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What a call sounds like while it rings.

use std::f32::consts::TAU;

const RATE: u32 = 48_000;
/// The notes: when each starts, in seconds, and how high it is, in hertz.
const NOTES: [(f32, f32); 6] = [
    (0., 659.26),
    (0.18, 783.99),
    (0.36, 1046.5),
    (0.9, 659.26),
    (1.08, 783.99),
    (1.26, 1046.5),
];
/// After how long it starts again, in seconds.
const EVERY: f32 = 3.;

/// The ring, as samples at 48 kHz without an end.
#[derive(Default)]
pub struct Tone(u32);

impl Iterator for Tone {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        let now = self.0 as f32 / RATE as f32;
        self.0 = (self.0 + 1) % (RATE as f32 * EVERY) as u32;
        let sum: f32 = NOTES
            .iter()
            .filter(|(start, _)| *start <= now)
            .map(|(start, pitch)| {
                let since = now - start;
                // Struck like a bar: a quick start that fades, with one
                // higher tone that fades sooner.
                let struck = (since / 0.004).min(1.) * (-since * 5.).exp();
                let higher = 0.3 * (-since * 14.).exp() * (TAU * pitch * 4. * since).sin();
                struck * ((TAU * pitch * since).sin() + higher)
            })
            .sum();
        Some(sum * 0.22)
    }
}

/// One round of it.
pub fn round() -> Vec<f32> {
    let count = (RATE as f32 * EVERY) as usize;
    Tone::default().take(count).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_rings_and_pauses_without_clicks() {
        let round = round();
        let loud = |from: f32, to: f32| {
            let at = |s: f32| (s * RATE as f32) as usize;
            round[at(from)..at(to)]
                .iter()
                .fold(0f32, |m, s| m.max(s.abs()))
        };
        assert!(loud(0., 2.) > 0.1 && loud(0., 2.) < 1.);
        assert!(loud(2.9, 3.) < 0.001);
        let step = round
            .windows(2)
            .fold(0f32, |m, w| m.max((w[1] - w[0]).abs()));
        assert!(step < 0.2, "{step}");
    }
}
