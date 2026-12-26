// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Group calls through a LiveKit server, which passes everyone's sound and
//! pictures on to everyone else.

#[cfg(not(target_family = "wasm"))]
pub(crate) mod crypt;
mod proto;
pub(crate) mod room;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod socket;
