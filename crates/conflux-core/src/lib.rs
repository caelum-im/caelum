//! Protocol-agnostic core of Conflux: the chat model, the merge rules for
//! timelines and conversation lists, the UI/backend bridge and storage.
//!
//! Nothing here depends on GPUI or on a specific protocol.

// In the browser these are here only to turn on their JavaScript support
// (randomness from `crypto.getRandomValues`) for the crates that use them.
#[cfg(target_family = "wasm")]
use {getrandom02 as _, getrandom03 as _, getrandom04 as _, uuid as _};

pub mod backend;
pub mod fs;
pub mod links;
pub mod markup;
pub mod media;
pub mod model;
pub mod rt;
pub mod storage;
pub mod store;
pub mod tls;

pub use backend::{
    AccountHandle, BackendCommand, BackendContext, BackendEvent, BackendTask, EventSink, Runtime,
    StartMode, account_channels,
};
pub use media::LocalFile;
pub use model::*;
pub use storage::{SecretSealer, Storage, StoredAccount, secret_keys};
pub use store::{ConversationList, Timeline, Timelines};
