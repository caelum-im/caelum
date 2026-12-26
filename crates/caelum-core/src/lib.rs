// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Protocol-agnostic core of the apps: the chat model, the merge rules for
//! timelines and conversation lists, the UI/backend bridge and storage.
//!
//! Nothing here depends on GPUI or on a specific protocol.

// In the browser these are here only to turn on their JavaScript support
// (randomness from `crypto.getRandomValues`) for the crates that use them.
#[cfg(target_family = "wasm")]
use {getrandom as _, getrandom02 as _, getrandom04 as _, uuid as _};

mod app;
mod arriving;
pub mod backend;
mod call;
pub mod command;
pub mod event;
pub mod fs;
pub mod geo;
pub mod links;
pub mod markup;
pub mod media;
pub mod model;
pub mod net;
mod notifications;
mod passphrase;
mod ringing;
pub mod rt;
pub mod storage;
pub mod store;
mod tags;
#[cfg(not(target_family = "wasm"))]
pub mod tls;

pub use app::{
    ANEMO, AppInfo, Backend, BackendFuture, VIREO, app, licenses, live_share_until, run_account,
    set_licenses, start_app,
};
pub use arriving::{Arriving, Download, Part};
pub use backend::{
    AccountHandle, BackendContext, BackendTask, EventSink, Runtime, StartMode, account_channels,
    unsupported,
};
pub use call::{
    CallCourse, CallDescription, CallEnd, CallId, CallKey, CallMember, CallOutcome, CallRecord,
    IceCandidate, IceServer, IncomingCall, MediaRoom, SCREEN_STREAM, SdpKind, Voucher,
};
pub use command::{
    AccountCommand, BackendCommand, CallCommand, ConversationCommand, EncryptionCommand,
    MediaCommand, MessageCommand, RoomCommand, ThreadCommand,
};
pub use event::{
    AccountEvent, BackendEvent, CallEvent, EncryptionEvent, MediaEvent, RoomEvent, TimelineEvent,
};
pub use geo::{Following, LiveShare, Location, LocationFollower};
pub use media::LocalFile;
pub use model::*;
pub use notifications::NotificationQueue;
pub use ringing::RingingCalls;
pub use storage::{SecretSealer, Storage, StoredAccount, secret_keys};
pub use store::{ConversationList, Timeline, Timelines};
pub use tags::{call_thread, called, notification_tag, parse_notification_tag, read_between};
