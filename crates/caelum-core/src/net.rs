// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The networks this device is in.

use std::net::IpAddr;

/// The device's addresses that others may reach, unless the system does not
/// say.
#[cfg(not(target_family = "wasm"))]
pub fn addresses() -> Option<Vec<IpAddr>> {
    let interfaces = match if_addrs::get_if_addrs() {
        Ok(interfaces) => interfaces,
        Err(e) => {
            log::warn!("cannot list the network's addresses: {e}");
            return None;
        }
    };
    let mut addresses: Vec<IpAddr> = interfaces
        .into_iter()
        .map(|i| i.ip())
        .filter(|ip| match ip {
            IpAddr::V4(ip) => !ip.is_loopback() && !ip.is_link_local(),
            // Link-local ones need a zone, which candidates cannot say.
            IpAddr::V6(ip) => !ip.is_loopback() && !ip.is_unicast_link_local(),
        })
        .collect();
    addresses.sort();
    addresses.dedup();
    Some(addresses)
}

/// Browsers do not say, and end connections themselves.
#[cfg(target_family = "wasm")]
pub fn addresses() -> Option<Vec<IpAddr>> {
    None
}

/// Notices when the device leaves a network. Connections over it are dead
/// then, which they may show only after minutes.
#[derive(Default)]
pub struct Leaving(Vec<IpAddr>);

impl Leaving {
    /// Whether one of the addresses from when this was last asked is gone.
    pub fn has_left(&mut self) -> bool {
        addresses().is_some_and(|now| self.compare(now))
    }

    fn compare(&mut self, now: Vec<IpAddr>) -> bool {
        let left = self.0.iter().any(|address| !now.contains(address));
        self.0 = now;
        left
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_gone_counts() {
        let (home, away) = ([192, 0, 2, 1].into(), [198, 51, 100, 1].into());
        let mut leaving = Leaving::default();
        assert!(!leaving.compare(vec![home]));
        assert!(!leaving.compare(vec![home, away]));
        assert!(leaving.compare(vec![away]));
        assert!(!leaving.compare(vec![away]));
    }
}
