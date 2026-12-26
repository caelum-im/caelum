// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! People in a room whose identity changed and who the user has not yet
//! acknowledged: those the user verified (a verification violation), and
//! those whose first-seen identity was only remembered (a pin violation).

use std::collections::BTreeMap;

use caelum_core::IdentityChange;
use matrix_sdk::Room;
use matrix_sdk::ruma::OwnedUserId;
use matrix_sdk_crypto::{IdentityState, IdentityStatusChange};

/// Who in a room has a changed identity, and whether the user had
/// verified them.
#[derive(Debug, Default)]
pub struct Changed(BTreeMap<OwnedUserId, bool>);

impl Changed {
    /// Takes in one batch from the room's identity status stream.
    pub fn apply(&mut self, batch: Vec<IdentityStatusChange>) {
        for change in batch {
            match change.changed_to {
                IdentityState::PinViolation => {
                    self.0.insert(change.user_id, false);
                }
                IdentityState::VerificationViolation => {
                    self.0.insert(change.user_id, true);
                }
                IdentityState::Pinned | IdentityState::Verified => {
                    self.0.remove(&change.user_id);
                }
            }
        }
    }

    /// The changes, with each person's name in `room`.
    pub async fn list(&self, room: &Room) -> Vec<IdentityChange> {
        let users: Vec<OwnedUserId> = self.0.keys().cloned().collect();
        let names = crate::display_names(room, users.clone()).await;
        users
            .into_iter()
            .zip(names)
            .map(|(user, name)| IdentityChange {
                verified_before: self.0[&user],
                user_id: user.to_string(),
                name,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::user_id;

    use super::*;

    fn change(user: &str, to: IdentityState) -> IdentityStatusChange {
        IdentityStatusChange {
            user_id: user.try_into().unwrap(),
            changed_to: to,
        }
    }

    #[test]
    fn changes_stay_until_acknowledged_or_verified() {
        let mut changed = Changed::default();
        changed.apply(vec![
            change("@ann:example.org", IdentityState::PinViolation),
            change("@bob:example.org", IdentityState::VerificationViolation),
        ]);
        assert_eq!(changed.0.get(user_id!("@ann:example.org")), Some(&false));
        assert_eq!(changed.0.get(user_id!("@bob:example.org")), Some(&true));
        changed.apply(vec![
            change("@ann:example.org", IdentityState::Pinned),
            change("@bob:example.org", IdentityState::Verified),
        ]);
        assert!(changed.0.is_empty());
    }
}
