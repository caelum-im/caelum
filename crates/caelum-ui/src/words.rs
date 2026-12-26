// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What a group conversation is called, the same everywhere in an app: a
//! room on Matrix, a group chat on XMPP.

use caelum_core::Protocol;

/// The words for group conversations on a network.
#[derive(Clone, Copy, Debug)]
pub struct Words {
    pub room: &'static str,
    pub rooms: &'static str,
    /// The same, starting a label.
    pub capital: &'static str,
    pub capitals: &'static str,
}

pub fn words(protocol: Protocol) -> Words {
    match protocol {
        Protocol::Matrix => Words {
            room: "room",
            rooms: "rooms",
            capital: "Room",
            capitals: "Rooms",
        },
        Protocol::Xmpp => Words {
            room: "group chat",
            rooms: "group chats",
            capital: "Group chat",
            capitals: "Group chats",
        },
    }
}
