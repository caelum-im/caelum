// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The user's account, its sessions and the people it knows.

use anyhow::Result;
use caelum_core::{AccountCommand, Protocol};

use crate::{Session, notify};

impl Session {
    pub(super) async fn account_command(&mut self, command: AccountCommand) -> Result<()> {
        match command {
            AccountCommand::AddContact(address) => self.start_direct_chat(&address).await?,
            // Matrix has no contact list.
            command @ (AccountCommand::AnswerContactRequest { .. }
            | AccountCommand::RemoveContact(_)) => {
                caelum_core::unsupported(Protocol::Matrix, &command)
            }
            AccountCommand::DeleteAccount { .. } => unreachable!(),
            AccountCommand::SetDisplayName(name) => self.set_display_name(&name).await?,
            AccountCommand::SetOwnAvatar(path) => self.set_own_avatar(path).await?,
            AccountCommand::ChangePassword { current, new } => {
                self.change_password(&current, &new).await?
            }
            AccountCommand::SetPresence(own) => self.set_presence(own).await?,
            AccountCommand::ListDevices => self.list_devices(),
            AccountCommand::RenameDevice { device, name } => {
                self.rename_device(&device, &name).await?
            }
            AccountCommand::SignOutDevices { devices, password } => {
                self.sign_out_devices(devices, password).await?
            }
            AccountCommand::SetIgnored { user, ignored } => {
                self.set_ignored(&user, ignored).await?
            }
            AccountCommand::Report { target, reason } => self.report(target, reason).await?,
            AccountCommand::SetPrivateReceipts(private) => self.set_private_receipts(private)?,
            AccountCommand::SetLoadsHistory(on) => self.set_loads_history(on)?,
            AccountCommand::SetNotifyDefault { direct, level } => {
                notify::set_default(&self.notify_settings, direct, level).await?;
                self.send_notify_defaults().await;
            }
            AccountCommand::SetKeyword { keyword, on } => {
                notify::set_keyword(&self.notify_settings, &keyword, on).await?;
                self.send_notify_defaults().await;
            }
            AccountCommand::SetAlert { about, alert } => {
                // The sync brings what it became.
                notify::set_alert(&self.client, &self.notify_settings, about, alert).await?;
            }
            AccountCommand::SetAllNotificationsOff(off) => {
                notify::set_all_off(&self.notify_settings, off).await?;
                self.send_notify_defaults().await;
            }
            AccountCommand::ListAddresses => self.list_addresses(),
            AccountCommand::AddAddress(address) => self.add_address(address).await,
            AccountCommand::ConfirmAddress { code, password } => {
                self.confirm_address(code, &password).await
            }
            AccountCommand::CancelAddress => self.cancel_address(),
            AccountCommand::RemoveAddress(address) => self.remove_address(address).await?,
            AccountCommand::SearchUsers(query) => self.search_users(query),
            AccountCommand::ListMutualRooms(user) => self.list_mutual_rooms(user)?,
        }
        Ok(())
    }
}
