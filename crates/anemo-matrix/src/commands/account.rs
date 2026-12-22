//! The user's account, its sessions and the people it knows.

use anemo_core::{AccountCommand, Protocol};
use anyhow::Result;

use crate::Session;

impl Session {
    pub(super) async fn account_command(&mut self, command: AccountCommand) -> Result<()> {
        match command {
            AccountCommand::AddContact(address) => self.start_direct_chat(&address).await?,
            // Matrix has no contact list.
            command @ (AccountCommand::AnswerContactRequest { .. }
            | AccountCommand::RemoveContact(_)) => {
                anemo_core::unsupported(Protocol::Matrix, &command)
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
            AccountCommand::SearchUsers(query) => self.search_users(query),
            AccountCommand::ListMutualRooms(user) => self.list_mutual_rooms(user)?,
        }
        Ok(())
    }
}
