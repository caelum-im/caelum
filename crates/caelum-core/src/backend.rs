// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The bridge between the UI thread and protocol backends.
//!
//! GPUI drives its own executor on the UI thread, while matrix-sdk and
//! tokio-xmpp need a tokio runtime. Each account runs as one task on a shared
//! multi-thread tokio [`Runtime`]. The UI sends [`BackendCommand`]s over a
//! per-account channel and reads [`BackendEvent`]s, tagged with the account,
//! from a single shared channel.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use async_channel::{Receiver, Sender};

use crate::command::BackendCommand;
use crate::event::BackendEvent;
use crate::model::AccountId;
use crate::storage::Storage;

/// Lets each group of an enum's variants be sent as the enum itself.
macro_rules! groups {
    ($all:ident { $($variant:ident($group:ident)),* $(,)? }) => {
        $(impl From<$group> for $all {
            fn from(one: $group) -> Self {
                Self::$variant(one)
            }
        })*
    };
}
pub(crate) use groups;

/// How a backend task should start.
#[derive(Debug, Clone)]
pub enum StartMode {
    /// Fresh login with credentials.
    Login(crate::model::LoginRequest),
    /// Matrix MSC4108 code from an already signed-in device.
    QrLogin(Vec<u8>),
    /// Restore the stored session of an existing account.
    Restore,
}

/// Sends events for one account into the shared UI channel.
#[derive(Clone)]
pub struct EventSink {
    account: AccountId,
    tx: Sender<(AccountId, BackendEvent)>,
}

impl EventSink {
    pub fn new(account: AccountId, tx: Sender<(AccountId, BackendEvent)>) -> Self {
        Self { account, tx }
    }

    /// Sends an event. Returns `false` if the UI side has gone away, which
    /// means the backend should stop.
    pub fn send(&self, event: impl Into<BackendEvent>) -> bool {
        self.tx
            .try_send((self.account.clone(), event.into()))
            .is_ok()
    }

    pub fn error(&self, message: impl std::fmt::Display) -> bool {
        self.send(BackendEvent::Error(message.to_string()))
    }
}

/// Notes a command a protocol has no use for. The UI should not offer what
/// leads to one (see [`crate::Protocol::capabilities`]), so without this a
/// slip there is a button that does nothing. Only the command's name is
/// logged, as its fields may hold messages and passwords.
pub fn unsupported(protocol: crate::Protocol, command: &dyn std::fmt::Debug) {
    log::warn!(
        "{} accounts ignore the command {}",
        protocol.label(),
        variant_name(command)
    );
}

/// The name of an enum's variant, from its derived `Debug`, which is stopped
/// after it: nothing in the variant is formatted.
fn variant_name(value: &dyn std::fmt::Debug) -> String {
    struct Name(String);
    impl std::fmt::Write for Name {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            let end = text.find(|c: char| !c.is_alphanumeric());
            self.0.push_str(&text[..end.unwrap_or(text.len())]);
            end.map_or(Ok(()), |_| Err(std::fmt::Error))
        }
    }
    let mut name = Name(String::new());
    // The error only says that it was stopped.
    let _ = std::fmt::write(&mut name, format_args!("{value:?}"));
    name.0
}

/// Everything a backend task receives when it starts.
pub struct BackendContext {
    pub account: AccountId,
    pub mode: StartMode,
    pub commands: Receiver<BackendCommand>,
    pub events: EventSink,
    pub storage: Storage,
    /// The platform can scan QR codes with a camera, so verifications may
    /// offer to scan the other side's code. A camera may come and go.
    pub can_scan_qr: Arc<AtomicBool>,
    /// Follows the device, to share where it goes, where the platform can.
    pub follow_location: Option<crate::LocationFollower>,
}

/// Owns the tokio runtime all backends run on. In the browser, backends
/// run on its event loop instead, through [`crate::rt`].
pub struct Runtime {
    #[cfg(not(target_family = "wasm"))]
    runtime: tokio::runtime::Runtime,
}

#[cfg(not(target_family = "wasm"))]
impl Runtime {
    pub fn new() -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("caelum-net")
            .enable_all()
            .build()?;
        Ok(Self { runtime })
    }

    pub fn spawn<F>(&self, future: F) -> BackendTask
    where
        F: Future<Output = ()> + Send + 'static,
    {
        BackendTask(self.runtime.spawn(future))
    }

    pub fn handle(&self) -> tokio::runtime::Handle {
        self.runtime.handle().clone()
    }

    /// Runs a future to completion on this thread, which must not be one of
    /// the runtime's.
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    /// Stops the runtime, waiting up to `timeout` for blocking work, such as
    /// database writes, to finish.
    pub fn shutdown(self, timeout: std::time::Duration) {
        self.runtime.shutdown_timeout(timeout);
    }
}

#[cfg(target_family = "wasm")]
impl Runtime {
    pub fn new() -> std::io::Result<Self> {
        Ok(Self {})
    }

    pub fn spawn<F>(&self, future: F) -> BackendTask
    where
        F: Future<Output = ()> + 'static,
    {
        BackendTask(crate::rt::spawn(future))
    }

    /// Nothing waits in the browser: its tasks end with the page.
    pub fn shutdown(self, _timeout: std::time::Duration) {}
}

/// A task running on the [`Runtime`]. Dropping it leaves the task running.
pub struct BackendTask(crate::rt::JoinHandle<()>);

impl BackendTask {
    /// Resolves once the task has ended, by returning or by panicking. Any
    /// executor can await it.
    pub async fn finished(self) {
        if let Err(e) = self.0.await
            && e.is_panic()
        {
            log::error!("backend task panicked");
        }
    }
}

/// The UI side of one running account.
#[derive(Clone)]
pub struct AccountHandle {
    pub account: AccountId,
    commands: Sender<BackendCommand>,
}

impl AccountHandle {
    pub fn send(&self, command: impl Into<BackendCommand>) {
        if self.commands.try_send(command.into()).is_err() {
            log::warn!("account {} backend is not running", self.account);
        }
    }
}

/// Creates the channels for one account and returns the UI handle plus the
/// context to pass to the backend task.
pub fn account_channels(
    account: AccountId,
    mode: StartMode,
    events: Sender<(AccountId, BackendEvent)>,
    storage: Storage,
) -> (AccountHandle, BackendContext) {
    let (cmd_tx, cmd_rx) = async_channel::unbounded();
    let handle = AccountHandle {
        account: account.clone(),
        commands: cmd_tx,
    };
    let ctx = BackendContext {
        events: EventSink::new(account.clone(), events),
        account,
        mode,
        commands: cmd_rx,
        storage,
        can_scan_qr: Arc::default(),
        follow_location: None,
    };
    (handle, ctx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EncryptionCommand;

    #[test]
    fn a_commands_name_leaves_out_what_it_holds() {
        let name = |command: EncryptionCommand| variant_name(&command);
        assert_eq!(name(EncryptionCommand::Recover("secret".into())), "Recover");
        let password = Some("secret".to_owned());
        assert_eq!(
            name(EncryptionCommand::ResetRecovery {
                password,
                passphrase: None
            }),
            "ResetRecovery"
        );
        let passphrase = Some("secret".to_owned());
        assert_eq!(
            name(EncryptionCommand::EnableRecovery { passphrase }),
            "EnableRecovery"
        );
    }
}
