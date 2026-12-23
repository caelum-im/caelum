//! Protocol-agnostic core of Anemo: the chat model, the merge rules for
//! timelines and conversation lists, the UI/backend bridge and storage.
//!
//! Nothing here depends on GPUI or on a specific protocol.

// In the browser these are here only to turn on their JavaScript support
// (randomness from `crypto.getRandomValues`) for the crates that use them.
#[cfg(target_family = "wasm")]
use {getrandom as _, getrandom02 as _, getrandom04 as _, uuid as _};

mod arriving;
pub mod backend;
pub mod command;
pub mod event;
pub mod fs;
pub mod geo;
pub mod links;
pub mod markup;
pub mod media;
pub mod model;
mod notifications;
mod passphrase;
pub mod rt;
pub mod storage;
pub mod store;
mod tags;
#[cfg(not(target_family = "wasm"))]
pub mod tls;

pub use arriving::{Arriving, Download, Part};
pub use backend::{
    AccountHandle, BackendContext, BackendTask, EventSink, Runtime, StartMode, account_channels,
    unsupported,
};
pub use command::{
    AccountCommand, BackendCommand, ConversationCommand, EncryptionCommand, MediaCommand,
    MessageCommand, RoomCommand, ThreadCommand,
};
pub use event::{
    AccountEvent, BackendEvent, EncryptionEvent, MediaEvent, RoomEvent, TimelineEvent,
};
pub use geo::{Following, LiveShare, Location, LocationFollower};
pub use media::LocalFile;
pub use model::*;
pub use notifications::NotificationQueue;
pub use storage::{SecretSealer, Storage, StoredAccount, secret_keys};
pub use store::{ConversationList, Timeline, Timelines};
pub use tags::{notification_tag, parse_notification_tag, read_between};
