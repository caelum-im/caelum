//! Protocol-agnostic chat model shared by every backend and the UI.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The chat protocol an account speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Matrix,
    Xmpp,
}

impl Protocol {
    pub fn label(self) -> &'static str {
        match self {
            Protocol::Matrix => "Matrix",
            Protocol::Xmpp => "XMPP",
        }
    }
}

/// Local identifier of an account. It is assigned when the account is added
/// and never changes, so it can name on-disk stores and secrets.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AccountId(pub String);

impl AccountId {
    /// Creates a new unique id from the protocol and the current time.
    pub fn generate(protocol: Protocol) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let prefix = match protocol {
            Protocol::Matrix => "mx",
            Protocol::Xmpp => "xmpp",
        };
        Self(format!("{prefix}-{nanos:x}"))
    }
}

impl fmt::Display for AccountId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Protocol-level identifier of a conversation: a Matrix room id or an XMPP
/// bare JID (contact or MUC room).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ConversationId(pub String);

impl fmt::Display for ConversationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConversationKind {
    /// One-to-one chat.
    Direct,
    /// Matrix room with more than two members, or an XMPP MUC.
    Group,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Conversation {
    pub id: ConversationId,
    pub name: String,
    pub kind: ConversationKind,
    pub unread: u64,
    pub last_message: Option<String>,
    /// Milliseconds since the Unix epoch of the latest activity, for sorting.
    pub last_activity_ms: Option<i64>,
    pub encrypted: bool,
}

impl Conversation {
    pub fn new(id: impl Into<String>, name: impl Into<String>, kind: ConversationKind) -> Self {
        Self {
            id: ConversationId(id.into()),
            name: name.into(),
            kind,
            unread: 0,
            last_message: None,
            last_activity_ms: None,
            encrypted: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageState {
    /// Local echo, not yet acknowledged by the server.
    Sending,
    Sent,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageKind {
    Text,
    Notice,
    Emote,
    /// An encrypted message this device has no key for (yet).
    Undecryptable,
    Redacted,
    /// Content the client cannot display (media, polls, stickers, ...).
    Unsupported,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    /// Unique within its conversation. Backends must keep it stable when a
    /// local echo becomes a remote event, so the UI can update in place.
    pub id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub body: String,
    pub timestamp_ms: i64,
    pub own: bool,
    pub state: MessageState,
    pub kind: MessageKind,
    pub encrypted: bool,
    pub edited: bool,
}

impl Message {
    pub fn text(
        id: impl Into<String>,
        sender_id: impl Into<String>,
        body: impl Into<String>,
        timestamp_ms: i64,
    ) -> Self {
        let sender_id = sender_id.into();
        Self {
            id: id.into(),
            sender_name: sender_id.clone(),
            sender_id,
            body: body.into(),
            timestamp_ms,
            own: false,
            state: MessageState::Sent,
            kind: MessageKind::Text,
            encrypted: false,
            edited: false,
        }
    }
}

/// What the user typed into the login form.
#[derive(Clone, Debug)]
pub struct LoginRequest {
    pub protocol: Protocol,
    /// Matrix: user name or full MXID. XMPP: bare JID.
    pub user: String,
    /// Matrix: homeserver name or URL; empty means "derive from the MXID".
    /// XMPP: optional host override; empty means SRV lookup on the JID domain.
    pub server: String,
    pub password: String,
}

/// Returns the current time in milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// Whether the account's own cross-signing identity vouches for this device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DeviceTrust {
    #[default]
    Unknown,
    Verified,
    Unverified,
}

/// Whether the account keeps its encryption secrets in server-side storage,
/// unlocked by a recovery key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RecoveryStatus {
    #[default]
    Unknown,
    /// Set up, and this device holds every secret.
    Enabled,
    /// Not set up for this account.
    Disabled,
    /// Set up, but this device lacks some secrets: enter the recovery key.
    Incomplete,
}

/// End-to-end encryption state of one account on this device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EncryptionStatus {
    pub device: DeviceTrust,
    pub recovery: RecoveryStatus,
}

/// One emoji of a short authentication string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SasEmoji {
    pub symbol: String,
    pub name: String,
}

/// One step of verifying this device with another of the user's devices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerificationStage {
    /// Another device asked to verify this one; accept or decline.
    Incoming {
        device: String,
    },
    /// This device asked; waiting for another device to accept.
    Waiting,
    /// Both sides agreed; the emoji exchange is starting.
    Starting,
    /// Compare these with the other device. `emojis` is empty when the other
    /// device only supports numbers.
    Compare {
        emojis: Vec<SasEmoji>,
        decimals: [u16; 3],
    },
    /// This side confirmed a match; waiting for the other device.
    Confirmed,
    Done,
    Cancelled(String),
}

impl VerificationStage {
    /// `true` once the flow has ended either way.
    pub fn is_finished(&self) -> bool {
        matches!(self, Self::Done | Self::Cancelled(_))
    }
}
