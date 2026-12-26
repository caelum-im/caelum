// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Secrets sealed with a passphrase the user types when Caelum starts, for
//! the browser, which has no credential store.
//!
//! The key comes from the passphrase through Argon2id, with the settings
//! RFC 9106 recommends where memory is limited. The file starts with those
//! and the salt, so they can change without losing old files; then the
//! nonce and the secrets, in AES-256-GCM.

use aes_gcm::aead::array::Array;
use aes_gcm::aead::{Aead as _, KeyInit as _, Payload};
use aes_gcm::{Aes256Gcm, Key};
use anyhow::{Result, anyhow, bail};
use argon2::{Algorithm, Argon2, Params, Version};

use crate::storage::SecretSealer;

// From before there were two apps.
const MAGIC: &[u8] = b"anemo-lock-1";
const SALT: usize = 16;
const NONCE: usize = 12;
/// The magic, three numbers and the salt.
const HEADER: usize = MAGIC.len() + 3 * 4 + SALT;
/// Memory in KiB, passes and lanes.
const COST: [u32; 3] = [if cfg!(test) { 64 } else { 64 * 1024 }, 3, 1];
/// The most a file may ask for, as one from elsewhere could stall the page.
const MOST: [u32; 3] = [256 * 1024, 16, 4];

pub(crate) struct PassphraseSealer {
    header: [u8; HEADER],
    key: Key<Aes256Gcm>,
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("no randomness: {e}"))?;
    Ok(bytes)
}

impl PassphraseSealer {
    pub fn new(passphrase: &str) -> Result<Self> {
        let mut header = Vec::with_capacity(HEADER);
        header.extend(MAGIC);
        header.extend(COST.iter().flat_map(|n| n.to_be_bytes()));
        header.extend(random::<SALT>()?);
        Self::with_header(&header, passphrase)
    }

    /// The sealer that sealed `file`, if `passphrase` is the one it was
    /// sealed with; `None` if not.
    pub fn of(file: &[u8], passphrase: &str) -> Result<Option<Self>> {
        if file.len() < HEADER + NONCE || !file.starts_with(MAGIC) {
            bail!("the secrets file is damaged");
        }
        let sealer = Self::with_header(&file[..HEADER], passphrase)?;
        Ok(sealer.open(file).is_ok().then_some(sealer))
    }

    fn with_header(header: &[u8], passphrase: &str) -> Result<Self> {
        let header: [u8; HEADER] = header.try_into()?;
        let (numbers, salt) = header[MAGIC.len()..].split_at(3 * 4);
        let mut cost = [0; 3];
        for (cost, bytes) in cost.iter_mut().zip(numbers.as_chunks::<4>().0) {
            *cost = u32::from_be_bytes(*bytes);
        }
        if cost.iter().zip(MOST).any(|(cost, most)| *cost > most) {
            bail!("the secrets file asks for too much memory or time");
        }
        let params =
            Params::new(cost[0], cost[1], cost[2], Some(32)).map_err(|e| anyhow!("{e}"))?;
        let mut key = [0; 32];
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_into(passphrase.as_bytes(), salt, &mut key)
            .map_err(|e| anyhow!("{e}"))?;
        Ok(Self {
            header,
            key: key.into(),
        })
    }
}

impl SecretSealer for PassphraseSealer {
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>> {
        let nonce = random::<NONCE>()?;
        let sealed = Aes256Gcm::new(&self.key)
            .encrypt(
                &Array::from(nonce),
                Payload {
                    msg: plain,
                    aad: &self.header,
                },
            )
            .map_err(|_| anyhow!("the secrets could not be encrypted"))?;
        Ok([&self.header[..], &nonce, &sealed].concat())
    }

    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        let rest = sealed
            .strip_prefix(&self.header)
            .filter(|rest| rest.len() >= NONCE)
            .ok_or_else(|| anyhow!("sealed with another passphrase"))?;
        let (nonce, sealed) = rest.split_at(NONCE);
        let nonce: [u8; NONCE] = nonce.try_into()?;
        Aes256Gcm::new(&self.key)
            .decrypt(
                &Array::from(nonce),
                Payload {
                    msg: sealed,
                    aad: &self.header,
                },
            )
            .map_err(|_| anyhow!("wrong passphrase, or the file is damaged"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_passphrase_opens_what_it_sealed() {
        let sealer = PassphraseSealer::new("correct horse").unwrap();
        let mut file = sealer.seal(b"secrets").unwrap();
        assert_ne!(file, sealer.seal(b"secrets").unwrap());
        let again = PassphraseSealer::of(&file, "correct horse").unwrap();
        assert_eq!(again.unwrap().open(&file).unwrap(), b"secrets");
        assert!(PassphraseSealer::of(&file, "battery").unwrap().is_none());

        // What is changed is noticed, also in what comes before the secrets.
        *file.last_mut().unwrap() ^= 1;
        assert!(sealer.open(&file).is_err());
        assert!(PassphraseSealer::of(b"garbage", "correct horse").is_err());
        let mut greedy = sealer.seal(b"").unwrap();
        greedy[MAGIC.len()] = 0xff;
        assert!(PassphraseSealer::of(&greedy, "correct horse").is_err());
    }
}
