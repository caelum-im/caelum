// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Protocol-agnostic chat model shared by every backend and the UI.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::call::CallRecord;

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

    /// What the UI may offer for this protocol's messages.
    pub fn features(self) -> Features {
        match self {
            Protocol::Matrix => Features::ALL,
            Protocol::Xmpp => Features::ALL,
        }
    }

    /// What accounts of this protocol can do beyond their messages'
    /// [`features`](Self::features), and how they behave where the protocols
    /// differ. The UI asks this rather than which protocol it is, so that
    /// each difference has a name and one place.
    pub const fn capabilities(self) -> Capabilities {
        match self {
            Protocol::Matrix => Capabilities {
                user_directory: true,
                mutual_rooms: true,
                image_packs: true,
                own_stickers: false,
                organize: true,
                groups_rooms: true,
                room_settings: true,
                room_reports: true,
                display_name: true,
                invisible: true,
                busy: false,
                blocks_on_server: false,
                leaves_everywhere: false,
                names_readers: true,
                styled_bodies: false,
                video_thumbnails: true,
                fresh_timelines: true,
                members_before_joining: true,
                messages_through_room: false,
                gives_own_rank: true,
                browser_sign_in: true,
                registration_tokens: true,
                bare_user_names: true,
                polls: true,
                named_places: true,
                live_locations: true,
                room_previews: true,
                spaces: true,
                // The SDK leaves this out in the browser.
                key_files: true,
                linked_addresses: true,
                searches_further: true,
                loads_history: true,
                group_calls: true,
                legacy_calls: true,
            },
            Protocol::Xmpp => Capabilities {
                user_directory: true,
                mutual_rooms: false,
                image_packs: true,
                own_stickers: true,
                organize: false,
                groups_rooms: false,
                room_settings: false,
                room_reports: false,
                display_name: true,
                invisible: false,
                busy: true,
                blocks_on_server: true,
                leaves_everywhere: true,
                names_readers: false,
                styled_bodies: true,
                video_thumbnails: false,
                fresh_timelines: false,
                members_before_joining: false,
                messages_through_room: true,
                gives_own_rank: false,
                browser_sign_in: false,
                registration_tokens: false,
                bare_user_names: false,
                polls: false,
                named_places: false,
                live_locations: false,
                room_previews: false,
                spaces: false,
                key_files: false,
                linked_addresses: false,
                searches_further: false,
                loads_history: false,
                group_calls: false,
                legacy_calls: false,
            },
        }
    }
}

/// How the protocols differ: see [`Protocol::capabilities`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// People can be looked up by name (`SearchUsers`).
    pub user_directory: bool,
    /// The server can tell which rooms the user shares with a person.
    pub mutual_rooms: bool,
    /// Conversations have custom emoji or stickers.
    pub image_packs: bool,
    /// The sticker packs are the account's own: it can add those of others
    /// to them, and put them in order.
    pub own_stickers: bool,
    /// Conversations can be favourites, low priority or marked unread.
    pub organize: bool,
    /// The user's own groups can hold any conversation, rather than only
    /// contacts.
    pub groups_rooms: bool,
    /// Rooms have access, history, address and version settings.
    pub room_settings: bool,
    /// Rooms can be reported, not only people.
    pub room_reports: bool,
    /// The account has a name others see, apart from its address.
    pub display_name: bool,
    /// The user can appear offline and still get messages.
    pub invisible: bool,
    /// The user can be busy.
    pub busy: bool,
    /// Ignoring someone blocks them on the server, which drops what they
    /// send, rather than hiding it here.
    pub blocks_on_server: bool,
    /// Leaving a room makes the user's other devices leave it.
    pub leaves_everywhere: bool,
    /// Read receipts say who read a message, not just that it was read.
    pub names_readers: bool,
    /// A plain body may hold markup to show (XEP-0393).
    pub styled_bodies: bool,
    /// Videos come with a picture to show before they play.
    pub video_thumbnails: bool,
    /// Opening a conversation starts from its newest messages again, so
    /// older ones are asked for each time.
    pub fresh_timelines: bool,
    /// A room's members can be acted on before the room was joined.
    pub members_before_joining: bool,
    /// Writing to a room's member goes through the room.
    pub messages_through_room: bool,
    /// Someone can raise another member of a room to their own rank.
    pub gives_own_rank: bool,
    /// Signing in can go through the browser, or a code on another device.
    pub browser_sign_in: bool,
    /// Servers may ask for a token to create an account.
    pub registration_tokens: bool,
    /// A user name without its server can sign in, given the server.
    pub bare_user_names: bool,
    /// The user can start polls.
    pub polls: bool,
    /// A shared location can say what is there.
    pub named_places: bool,
    /// The user can share where they are as they move, for a while.
    pub live_locations: bool,
    /// A room can be looked at before joining it.
    pub room_previews: bool,
    /// Rooms are grouped in spaces, which the user can create.
    pub spaces: bool,
    /// Message keys can go to a file and come from one.
    pub key_files: bool,
    /// Email addresses and phone numbers can be linked to the account.
    pub linked_addresses: bool,
    /// A search can go on through history the device does not hold.
    pub searches_further: bool,
    /// The whole history of all rooms can load in the background to be
    /// searched (`SetLoadsHistory`).
    pub loads_history: bool,
    /// More than two can call each other.
    pub group_calls: bool,
    /// Two can also call each other by an older kind of call, for clients that
    /// have no other: `m.call.invite`.
    pub legacy_calls: bool,
}

impl Capabilities {
    /// For when there is no account to ask.
    pub const NONE: Capabilities = Capabilities {
        user_directory: false,
        mutual_rooms: false,
        image_packs: false,
        own_stickers: false,
        organize: false,
        groups_rooms: false,
        room_settings: false,
        room_reports: false,
        display_name: false,
        invisible: false,
        busy: false,
        blocks_on_server: false,
        leaves_everywhere: false,
        names_readers: false,
        styled_bodies: false,
        video_thumbnails: false,
        fresh_timelines: false,
        members_before_joining: false,
        messages_through_room: false,
        gives_own_rank: false,
        browser_sign_in: false,
        registration_tokens: false,
        bare_user_names: false,
        polls: false,
        named_places: false,
        live_locations: false,
        room_previews: false,
        spaces: false,
        key_files: false,
        linked_addresses: false,
        searches_further: false,
        loads_history: false,
        group_calls: false,
        legacy_calls: false,
    };
}

/// Message actions a backend implements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Features {
    /// Reacting with an emoji: Matrix annotations (MSC2677), XMPP
    /// reactions (XEP-0444).
    pub reactions: bool,
    /// Replying to a message.
    pub replies: bool,
    /// Correcting the text of an own message.
    pub edits: bool,
    /// Deleting an own message for everyone: Matrix redaction, XMPP
    /// retraction (XEP-0424).
    pub deletes: bool,
    /// Threads of replies to a message, read and answered apart from the
    /// conversation (Matrix, MSC3440; XMPP, XEP-0201).
    pub threads: bool,
}

impl Features {
    pub const NONE: Features = Features {
        reactions: false,
        replies: false,
        edits: false,
        deletes: false,
        threads: false,
    };
    pub const ALL: Features = Features {
        reactions: true,
        replies: true,
        edits: true,
        deletes: true,
        threads: true,
    };

    /// Whether a message has any action to offer.
    pub fn any(self) -> bool {
        self != Features::NONE
    }
}

/// Local identifier of an account. It is assigned when the account is added
/// and never changes, so it can name on-disk stores and secrets.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AccountId(pub String);

impl AccountId {
    /// Creates a new unique id from the protocol and the current time.
    pub fn generate(protocol: Protocol) -> Self {
        let nanos = web_time::SystemTime::now()
            .duration_since(web_time::UNIX_EPOCH)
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
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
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
    /// Includes unread thread replies.
    pub unread: u64,
    /// How many of the unread messages mention the user.
    pub mentions: u64,
    /// The part of unread belonging to each Matrix thread, keyed by root event ID.
    pub thread_unread: std::collections::HashMap<String, u64>,
    pub last_message: Option<String>,
    /// Milliseconds since the Unix epoch of the latest activity, for sorting.
    pub last_activity_ms: Option<i64>,
    pub encrypted: bool,
    /// The contact's availability, for one-to-one chats whose protocol
    /// shares it with us; `None` when unknown.
    pub presence: Option<Presence>,
    /// Where a one-to-one chat's contact stands in the user's contact list,
    /// for protocols that have one (XMPP); `None` otherwise.
    pub contact: Option<ContactStatus>,
    /// The contact asked to add the user, and waits for an answer (XMPP).
    pub contact_request: bool,
    /// The user was invited here and has not answered yet.
    pub invite: Option<Invite>,
    /// The other person in a direct chat and how far they are trusted, when
    /// they have a cross-signing identity (Matrix).
    pub peer: Option<PeerIdentity>,
    /// What in this conversation notifies the user.
    pub notify: NotifyLevel,
    /// Its picture, by the key `FetchAvatar` loads it with: the room's or
    /// the contact's.
    pub avatar: Option<String>,
    /// The user marked it a favourite (Matrix `m.favourite` tag): listed
    /// first.
    pub favourite: bool,
    /// The user marked it low priority (Matrix `m.lowpriority` tag):
    /// listed last.
    pub low_priority: bool,
    /// The user's own groups it is in (Matrix `u.*` tags, or a contact's
    /// roster groups), by name.
    pub tags: Vec<String>,
    /// The user marked it unread to come back to it, whatever its unread
    /// count says (Matrix `m.marked_unread`).
    pub marked_unread: bool,
    /// What the contact says about their availability, with `presence`.
    pub status: Option<String>,
    /// The user asked to join this room and waits for a member to let
    /// them in (Matrix knock).
    pub knocked: bool,
}

/// What in a conversation notifies the user. Matrix keeps it in the
/// account's push rules, so it follows the user to other clients; XMPP keeps
/// a group chat's in its bookmark (XEP-0492), and a contact's on this device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NotifyLevel {
    /// The account's default for this kind of conversation: on XMPP every
    /// message in one-to-one chats and private group chats, and mentions in
    /// public ones; on Matrix what the push rules say.
    #[default]
    Default,
    /// Every new message.
    All,
    /// Messages that mention the user (and, on Matrix, their keywords).
    Mentions,
    /// Nothing.
    Off,
}

/// What notifies the user where a conversation has no level of its own, for
/// the whole account: Matrix push rules, which the user's other clients
/// follow too.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotifyDefaults {
    /// In conversations of two people: every message or mentions only, or
    /// `None` if encrypted ones and others differ, which another client may
    /// have set.
    pub direct: Option<NotifyLevel>,
    /// In larger rooms, likewise.
    pub groups: Option<NotifyLevel>,
    /// Words that notify the user even where only mentions do.
    pub keywords: Vec<String>,
    /// Nothing notifies, whatever the rest says.
    pub all_off: bool,
    /// How each kind of message that notifies does so. Kinds that do not
    /// notify, or that the server has no rules for, are left out.
    pub alerts: Vec<(NotifyAbout, Alert)>,
}

/// What a notification is about, as far as the account's settings tell
/// them apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NotifyAbout {
    /// A message in a conversation of two people.
    Direct,
    /// A message in a larger room.
    Groups,
    /// A message that mentions the user.
    Mention,
    /// A message that mentions everyone in the room.
    RoomMention,
    /// A message with one of the user's keywords.
    Keyword,
    Invite,
    Call,
}

impl NotifyAbout {
    pub const ALL: [Self; 7] = [
        Self::Direct,
        Self::Groups,
        Self::Mention,
        Self::RoomMention,
        Self::Keyword,
        Self::Invite,
        Self::Call,
    ];
}

/// How something notifies the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alert {
    /// With a sound, where the platform lets the app say.
    pub sound: bool,
    /// It counts and shows as a mention.
    pub highlight: bool,
}

/// An email address or phone number linked to the account on its server
/// (Matrix), to reset the password with, or to be found by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedAddress {
    pub kind: AddressKind,
    /// A phone number is in digits, with the country's code in front and
    /// no `+`.
    pub address: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressKind {
    Email,
    Phone,
}

impl LinkedAddress {
    /// What the user typed, as an email address or as a phone number with
    /// its country's code.
    pub fn parse(typed: &str) -> Option<Self> {
        let typed = typed.trim();
        if let Some((name, domain)) = typed.rsplit_once('@') {
            let ok = !name.is_empty()
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
                && !typed.contains(char::is_whitespace);
            return ok.then(|| Self {
                kind: AddressKind::Email,
                address: typed.to_owned(),
            });
        }
        let number = typed.strip_prefix('+')?;
        let digits: String = number.chars().filter(char::is_ascii_digit).collect();
        let written = |c: char| c.is_ascii_digit() || " -().".contains(c);
        ((7..=15).contains(&digits.len()) && number.chars().all(written)).then_some(Self {
            kind: AddressKind::Phone,
            address: digits,
        })
    }

    /// The address as people write it.
    pub fn shown(&self) -> String {
        match self.kind {
            AddressKind::Email => self.address.clone(),
            AddressKind::Phone => format!("+{}", self.address),
        }
    }
}

/// How far linking an address to the account has come.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddressStep {
    /// The server sent a message to the address, which the user confirms:
    /// by opening the link in it or, with `code`, by typing the code in it.
    Confirm { address: LinkedAddress, code: bool },
    /// It did not work; the user may try again.
    Failed(String),
    /// The address is linked, or given up.
    Done,
}

/// Where pushes for an account go: a UnifiedPush endpoint, or a browser's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushEndpoint {
    pub url: String,
    /// The Web Push keys to encrypt pushes for the endpoint (RFC 8291),
    /// when the distributor gave them.
    pub keys: Option<PushKeys>,
    /// The Matrix push gateway that sends pushes to a browser, which takes
    /// them only encrypted and signed. Without it, one for UnifiedPush is
    /// looked for.
    pub gateway: Option<String>,
}

/// A UnifiedPush receiver's Web Push keys, base64url as UnifiedPush gives
/// them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushKeys {
    /// The receiver's P-256 public key.
    pub p256dh: String,
    /// The authentication secret.
    pub auth: String,
}

/// Something new that the account's notification settings say the user
/// should hear about: a message from someone else, an invitation or a
/// contact request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    /// Event ID of the Matrix thread to open, if this is a reply.
    pub thread: Option<String>,
    pub conversation: ConversationId,
    /// The conversation's name.
    pub title: String,
    /// Who sent it, in group conversations; in a one-to-one chat the title
    /// already names them.
    pub sender: Option<String>,
    /// What it says, short enough for a notification.
    pub text: String,
    /// It mentions the user.
    pub mention: bool,
    /// It comes with a sound.
    pub sound: bool,
    /// Invitations and contact requests must be reviewed in the app.
    pub actionable: bool,
    /// Someone calls: its buttons answer and decline.
    pub call: bool,
    /// The picture of who it is from, or else of the conversation, as for
    /// [`Conversation::avatar`].
    pub avatar: Option<String>,
    /// That picture's content, where it could be had in time: a round PNG,
    /// which [`crate::NotificationQueue`] fills in.
    pub picture: Option<std::sync::Arc<Vec<u8>>>,
}

impl Notification {
    /// The longest text a notification shows, in characters.
    pub const MAX_TEXT: usize = 300;

    /// A notification with `text` cut to [`Self::MAX_TEXT`] characters.
    pub fn new(
        conversation: ConversationId,
        title: impl Into<String>,
        sender: Option<String>,
        text: &str,
        mention: bool,
    ) -> Self {
        let mut text = text.trim().to_owned();
        if let Some((cut, _)) = text.char_indices().nth(Self::MAX_TEXT) {
            text.truncate(cut);
            text.push('…');
        }
        Self {
            conversation,
            thread: None,
            title: title.into(),
            sender,
            text,
            mention,
            sound: true,
            actionable: true,
            call: false,
            avatar: None,
            picture: None,
        }
    }

    pub fn with_avatar(mut self, avatar: Option<String>) -> Self {
        self.avatar = avatar;
        self
    }

    /// The picture as a `data:` URL, as browsers take a notification's icon.
    pub fn picture_url(&self) -> Option<String> {
        use base64::Engine as _;
        let png = self.picture.as_ref()?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(png.as_slice());
        Some(format!("data:image/png;base64,{encoded}"))
    }

    pub fn open_only(mut self) -> Self {
        self.actionable = false;
        self
    }

    /// The text with its sender in front, for platforms that show one line.
    pub fn body(&self) -> String {
        match &self.sender {
            Some(sender) => format!("{sender}: {}", self.text),
            None => self.text.clone(),
        }
    }
}

/// Whether `text` mentions `name`: the name as a whole word, ignoring case.
/// Used for nicknames in XMPP group chats.
pub fn mentions(text: &str, name: &str) -> bool {
    let name = name.trim();
    if name.is_empty() {
        return false;
    }
    let text = text.to_lowercase();
    let name = name.to_lowercase();
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    text.match_indices(&name).any(|(at, found)| {
        !word(text[..at].chars().next_back()) && !word(text[at + found.len()..].chars().next())
    })
}

/// The few `members` that best match what the user typed after "@": names
/// starting with `query` first, then a word of the name, then the address,
/// then the name or address containing it anywhere; alphabetical within
/// each. Every member matches an empty query.
pub fn best_members(members: Vec<Member>, query: &str) -> Vec<Member> {
    const SHOWN: usize = 6;
    let query = query.trim().to_lowercase();
    let mut ranked: Vec<(u8, String, Member)> = members
        .into_iter()
        .filter_map(|member| {
            let name = member.name.to_lowercase();
            let id = member.id.to_lowercase();
            let address = id.trim_start_matches('@');
            let rank = if name.starts_with(&query) {
                0
            } else if name.split_whitespace().any(|w| w.starts_with(&query)) {
                1
            } else if address.starts_with(&query) {
                2
            } else if name.contains(&query) || address.contains(&query) {
                3
            } else {
                return None;
            };
            Some((rank, name, member))
        })
        .collect();
    ranked.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    ranked.dedup_by(|a, b| a.2.id == b.2.id);
    ranked.into_iter().take(SHOWN).map(|(_, _, m)| m).collect()
}

/// The other person in a direct chat, as far as verification goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerIdentity {
    pub user_id: String,
    pub trust: IdentityTrust,
}

/// Whether the user verified another person's identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentityTrust {
    Unverified,
    Verified,
    /// Verified once, but their identity changed since.
    Changed,
}

/// A member of a group conversation, as offered for mentioning, or a
/// person found in the user directory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Member {
    /// Matrix user ID, or the occupant's address in an XMPP room.
    pub id: String,
    /// The name written for them: display name, or room nickname.
    pub name: String,
    /// Their picture, as for [`Conversation::avatar`], when known.
    pub avatar: Option<String>,
    /// Their power level in the room (Matrix): 100 for administrators, 50
    /// for moderators by default.
    pub power: i64,
    pub membership: Membership,
    /// They may only read, in a room where writing takes leave (XMPP
    /// visitors).
    pub only_reads: bool,
}

impl Member {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            ..Default::default()
        }
    }

    /// Everyone in a group chat, to mention them all at once.
    pub fn everyone() -> Self {
        Self::new(EVERYONE, EVERYONE)
    }

    pub fn is_everyone(&self) -> bool {
        self.id == EVERYONE
    }

    /// What their power level makes them, as people call it.
    pub fn role(&self) -> Option<&'static str> {
        match self.power {
            OWNER_POWER => Some("Owner"),
            p if p >= 100 => Some("Admin"),
            p if p >= 50 => Some("Moderator"),
            p if p > 0 => Some("Custom role"),
            _ => None,
        }
    }
}

/// What people write to mention everyone in a group chat.
const EVERYONE: &str = "@room";

/// The power of a room's creators from Matrix room version 12 on, above
/// any power level.
pub const OWNER_POWER: i64 = i64::MAX;

/// Where someone stands in a room.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Membership {
    #[default]
    Joined,
    Invited,
    /// Asked to join, and waits for a member to let them in (Matrix
    /// knock).
    Knocking,
    /// Is there but may not write, and asks to (XMPP voice requests).
    AsksToWrite,
    /// Banned: cannot join again until unbanned.
    Banned,
}

/// Whether the user may write in a room.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Voice {
    #[default]
    Granted,
    /// They only read, and may ask a moderator to let them write (XMPP
    /// visitors).
    Missing,
    /// They asked.
    Asked,
}

/// An invitation to a conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    /// Who sent it, by display name or address, when known.
    pub inviter: Option<String>,
    /// The sender's address (Matrix user ID or JID), when known.
    pub inviter_address: Option<String>,
}

impl Conversation {
    pub fn new(id: impl Into<String>, name: impl Into<String>, kind: ConversationKind) -> Self {
        Self {
            id: ConversationId(id.into()),
            name: name.into(),
            kind,
            unread: 0,
            mentions: 0,
            thread_unread: Default::default(),
            last_message: None,
            last_activity_ms: None,
            encrypted: false,
            presence: None,
            contact: None,
            contact_request: false,
            invite: None,
            peer: None,
            notify: NotifyLevel::Default,
            avatar: None,
            favourite: false,
            low_priority: false,
            tags: Vec::new(),
            marked_unread: false,
            status: None,
            knocked: false,
        }
    }

    /// Whether the user has yet to get in: invited, or waiting for an
    /// answer to their request to join. Such a conversation has nothing to
    /// read or write.
    pub fn pending(&self) -> bool {
        self.invite.is_some() || self.knocked
    }

    /// Whether the list shows it as having something to read: unread
    /// messages, or marked unread by the user.
    pub fn looks_unread(&self) -> bool {
        self.unread > 0 || self.marked_unread
    }
}

/// A way the user groups a conversation (Matrix room tags, and for
/// `User`, XMPP roster groups).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ConversationTag {
    Favourite,
    LowPriority,
    /// One of the user's own groups, by name.
    User(String),
}

/// Whether `text` holds every word of `query`, ignoring case: how message
/// search matches where no index does it.
pub fn matches_query(text: &str, query: &str) -> bool {
    let text = text.to_lowercase();
    let mut words = query.split_whitespace().peekable();
    words.peek().is_some() && words.all(|word| text.contains(&word.to_lowercase()))
}

/// A Matrix space the user joined: a group of rooms, to show only those.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Space {
    pub id: ConversationId,
    pub name: String,
    /// Its picture, as for [`Conversation::avatar`].
    pub avatar: Option<String>,
    /// 0 for a space at the top, 1 for one inside it, and so on.
    pub level: u8,
    /// The joined rooms it holds: its own children for a space at the top,
    /// everything below it for one inside.
    pub rooms: Vec<ConversationId>,
    /// The user may change which rooms it lists.
    pub can_edit: bool,
    pub can_rename: bool,
    pub can_invite: bool,
    pub topic: Option<String>,
    pub can_set_topic: bool,
    pub can_set_avatar: bool,
}

/// A room listed in a space or in a server's room directory, joined or
/// not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpaceChild {
    pub id: ConversationId,
    pub name: String,
    pub topic: Option<String>,
    pub avatar: Option<String>,
    /// How many people joined it.
    pub members: u64,
    pub joined: bool,
    /// It is a space itself.
    pub space: bool,
    /// The space's owners suggest joining it.
    pub suggested: bool,
    /// Its main address, such as `#room:example.org`, when it has one.
    pub alias: Option<String>,
}

/// A room before the user joins it, as far as its server tells.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoomPreview {
    pub room: SpaceChild,
    /// Who may join; `None` where the server did not say.
    pub join_rule: Option<JoinRule>,
    /// Anyone may read its messages.
    pub world_readable: bool,
}

/// What a link points at, as a message shows it under its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkPreview {
    pub url: String,
    pub title: Option<String>,
    pub description: Option<String>,
    /// The site's name.
    pub site: Option<String>,
    /// The page's picture.
    pub image: Option<std::sync::Arc<Vec<u8>>>,
}

/// The answer to `FetchLinkPreview`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkPreviewResult {
    Ready(LinkPreview),
    /// The page says nothing to show.
    Nothing,
    /// Fetching it would tell someone the user did not choose to trust
    /// about the user: the user asks for it first.
    AskFirst,
    Failed(String),
}

/// A poll in a message (Matrix, MSC3381).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Poll {
    pub question: String,
    pub answers: Vec<PollAnswer>,
    /// How many answers each person may choose.
    pub max_selections: u32,
    /// The votes show while the poll runs, not only once it ended.
    pub disclosed: bool,
    pub ended: bool,
    /// How many people voted.
    pub voters: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PollAnswer {
    /// What a vote for it names.
    pub id: String,
    pub text: String,
    pub votes: usize,
    /// The user voted for it.
    pub own: bool,
}

impl Poll {
    /// Whether the counts may show: once the user voted or the poll ended,
    /// or all along when its votes are disclosed.
    pub fn shows_results(&self) -> bool {
        self.ended || (self.disclosed && self.answers.iter().any(|a| a.own))
    }

    /// Whether who started it may change it: only until someone votes, as
    /// votes are for the poll they saw (MSC3381).
    pub fn can_change(&self) -> bool {
        !self.ended && self.voters == 0
    }

    /// The answers with the most votes, once the poll ended.
    pub fn is_winner(&self, answer: &PollAnswer) -> bool {
        let most = self.answers.iter().map(|a| a.votes).max().unwrap_or(0);
        self.ended && most > 0 && answer.votes == most
    }
}

/// A poll the user starts, or changes one to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewPoll {
    pub question: String,
    /// Two to [`NewPoll::MAX_ANSWERS`] of them.
    pub answers: Vec<String>,
    /// As in [`Poll`].
    pub max_selections: u32,
    pub disclosed: bool,
}

impl NewPoll {
    /// The most answers a poll can offer (MSC3381).
    pub const MAX_ANSWERS: usize = 20;
}

/// Whether the user added a contact, which lets them see the contact's
/// presence (an XMPP presence subscription).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContactStatus {
    /// Not added: the user neither sees their presence nor asked to.
    NotAdded,
    /// The user asked to add them; they have not answered yet.
    Requested,
    /// Added: the user sees their presence.
    Added,
}

/// A contact's availability, from the most available of their devices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Presence {
    Offline,
    /// Away or extended away.
    Away,
    /// Do not disturb.
    Busy,
    Online,
}

impl Presence {
    pub fn label(self) -> &'static str {
        match self {
            Presence::Online => "Online",
            Presence::Away => "Away",
            Presence::Busy => "Busy",
            Presence::Offline => "Offline",
        }
    }
}

/// How far a message got. For own messages the last two come from the
/// recipient: a delivery receipt, then a read receipt or chat marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MessageState {
    /// Local echo, not yet acknowledged by the server.
    Sending,
    Sent,
    /// The recipient's client received it.
    Delivered,
    /// The recipient has seen it.
    Read,
    Failed,
}

impl MessageState {
    /// Whether a recipient confirmed this message.
    pub fn is_receipt(self) -> bool {
        matches!(self, MessageState::Delivered | MessageState::Read)
    }
}

/// One emoji reaction to a message and who sent it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reaction {
    pub key: String,
    pub count: usize,
    /// Whether the account's own user is among the senders.
    pub own: bool,
}

/// The message a reply answers, as shown above the reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplyPreview {
    pub sender_name: String,
    /// The quoted text; a placeholder while the original is loading.
    pub body: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MessageKind {
    Text,
    Notice,
    Emote,
    /// An encrypted message this device has no key for (yet).
    Undecryptable,
    Redacted,
    /// Content the client cannot display (media, polls, stickers, ...).
    Unsupported,
    /// Someone called. The body says how that went, for all that shows a
    /// message's text.
    Call(CallRecord),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    /// Unique within its conversation. Backends must keep it stable when a
    /// local echo becomes a remote event, so the UI can update in place.
    pub id: String,
    /// Stable Matrix event ID, independent of the local timeline item ID.
    pub event_id: Option<String>,
    pub sender_id: String,
    pub sender_name: String,
    pub body: String,
    pub timestamp_ms: i64,
    pub own: bool,
    pub state: MessageState,
    pub kind: MessageKind,
    pub encrypted: bool,
    pub edited: bool,
    /// Reactions in the order they were first added.
    pub reactions: Vec<Reaction>,
    pub reply_to: Option<ReplyPreview>,
    /// A file sent with the message; `body` is then its caption, if any.
    pub attachment: Option<Attachment>,
    /// The files after the first, in a message with several (XMPP). See
    /// [`Message::further_files`].
    pub more_files: Vec<Attachment>,
    /// The thread of replies this message starts, if it has any.
    pub thread: Option<ThreadSummary>,
    /// A message that opens the thread this one is in, where a thread's
    /// messages show in the conversation too (XMPP).
    pub in_thread: Option<String>,
    /// The sender's picture, as for [`Conversation::avatar`], where the
    /// protocol gives one.
    pub sender_avatar: Option<String>,
    /// The poll this message asks, if it is one.
    pub poll: Option<Poll>,
    /// The place this message shares, where the protocol sends it apart
    /// from `body` (Matrix). See [`Message::place`].
    pub location: Option<crate::Location>,
    /// The text with its formatting, when the protocol sends it apart from
    /// `body` (Matrix HTML). Otherwise the UI reads `body` as the protocol
    /// marks text up.
    pub formatted: Option<crate::markup::Rich>,
    /// The other people whose latest read receipt is at this message, in
    /// the order they read it. Each person is at one message only, so they
    /// move down as they read on. Empty where the protocol does not say
    /// (XMPP direct chats, whose reader the UI knows from the state).
    pub read_by: Vec<Reader>,
}

/// Someone who read up to a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reader {
    pub id: String,
    pub name: String,
    /// Their picture, as for [`Message::sender_avatar`].
    pub avatar: Option<String>,
}

/// A thread in the room’s paginated directory.
#[derive(Clone, Debug)]
pub struct ThreadEntry {
    pub root: String,
    pub sender: String,
    pub body: String,
    pub summary: ThreadSummary,
    /// Replies the user has not seen, where the conversation's
    /// `thread_unread` does not count them.
    pub unread: u64,
}

/// A thread's replies, as its first message shows them.
#[derive(Clone, Debug, PartialEq)]
pub struct ThreadSummary {
    pub replies: u32,
    /// The latest reply's sender and one line of it, once known.
    pub latest: Option<(String, String)>,
}

/// Between a message's id and the place of one of its further files.
const FILE_MARK: char = '\u{1f}';

/// The message an id names, and which of its files: 0 for the first or
/// only one. See [`Message::further_files`].
pub fn file_of(id: &str) -> (&str, usize) {
    id.rsplit_once(FILE_MARK)
        .and_then(|(message, file)| Some((message, file.parse().ok()?)))
        .unwrap_or((id, 0))
}

impl Message {
    /// Each file after the first as a message of its own, with an id that
    /// backends load and save that file by.
    pub fn further_files(&self) -> impl Iterator<Item = Message> + '_ {
        self.more_files.iter().zip(1..).map(|(file, n)| Message {
            id: format!("{}{FILE_MARK}{n}", self.id),
            body: String::new(),
            formatted: None,
            attachment: Some(file.clone()),
            more_files: Vec::new(),
            reactions: Vec::new(),
            reply_to: None,
            read_by: Vec::new(),
            ..self.clone()
        })
    }

    /// The message with only the file that `id` names, as
    /// [`Message::further_files`] gives them: the message itself for the
    /// first or only one.
    pub fn file(&self, id: &str) -> Option<Message> {
        match file_of(id).1 {
            0 => Some(self.clone()),
            further => self.further_files().nth(further - 1),
        }
    }

    /// The place this message shares: its own, or the `geo:` address that
    /// is all of its text, as XMPP clients send one.
    pub fn place(&self) -> Option<crate::Location> {
        self.location.clone().or_else(|| {
            (self.kind == MessageKind::Text && self.attachment.is_none())
                .then(|| crate::Location::from_uri(&self.body))?
        })
    }

    /// One line for conversation lists and reply quotes: the text, or a
    /// summary of the attachment when there is no caption.
    pub fn preview(&self) -> String {
        if let Some(poll) = &self.poll {
            return format!("Poll: {}", poll.question);
        }
        if let Some(place) = self.place() {
            return place.preview();
        }
        match &self.attachment {
            Some(attachment) if self.body.is_empty() => match self.more_files.len() {
                0 => attachment.summary(),
                more => format!("{} and {more} more", attachment.summary()),
            },
            _ => self.open_text(),
        }
    }

    /// The text for places that cannot reveal its hidden parts, which
    /// `[spoiler]` stands for.
    pub fn open_text(&self) -> String {
        match &self.formatted {
            Some(rich) if rich.has_spoilers() => rich.masked_text(),
            _ => self.body.clone(),
        }
    }

    /// The text to correct in the composer: as it was written, with hidden
    /// parts marked even where the sender's app left the marks out.
    pub fn source(&self) -> String {
        match &self.formatted {
            Some(rich)
                if rich.has_spoilers() && crate::markup::marked_spoilers(&self.body).is_empty() =>
            {
                rich.marked_text()
            }
            _ => self.body.clone(),
        }
    }
}

/// What kind of file an attachment is, for how to show it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AttachmentKind {
    Image,
    Video,
    Audio,
    #[default]
    File,
}

impl AttachmentKind {
    /// The kind of a file with this MIME type.
    pub fn from_mime(mime: &str) -> Self {
        match mime.split('/').next() {
            Some("image") => AttachmentKind::Image,
            Some("video") => AttachmentKind::Video,
            Some("audio") => AttachmentKind::Audio,
            _ => AttachmentKind::File,
        }
    }

    /// The kind of a file, going by its name.
    pub fn of_path(path: &std::path::Path) -> Self {
        mime_guess::from_path(path)
            .first_raw()
            .map_or(AttachmentKind::File, Self::from_mime)
    }

    pub fn label(self) -> &'static str {
        match self {
            AttachmentKind::Image => "Image",
            AttachmentKind::Video => "Video",
            AttachmentKind::Audio => "Audio",
            AttachmentKind::File => "File",
        }
    }
}

/// A file attached to a message. The backend that made the message knows
/// how to fetch its content (`FetchMedia`, `SaveMedia`).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Attachment {
    pub kind: AttachmentKind,
    /// File name, for display and as the suggested name when saving.
    pub name: String,
    pub mime: Option<String>,
    /// Size in bytes, when known.
    pub size: Option<u64>,
    /// Width and height in pixels of an image or video, when known.
    pub dimensions: Option<(u32, u32)>,
    /// How long audio or video lasts, in milliseconds, when known.
    pub duration_ms: Option<u64>,
    /// The loudness of audio over its length, each from 0 to
    /// [`WAVEFORM_MAX`]; empty when unknown.
    pub waveform: Vec<u16>,
    /// The audio is a recorded voice message (Matrix MSC3245).
    pub voice: bool,
    /// The image is a sticker: shown on its own, without a bubble.
    pub sticker: bool,
    /// The id of the sticker's pack, where the user can add that to theirs
    /// (XMPP).
    pub sticker_pack: Option<String>,
    /// The message holds a small picture of the file (XMPP).
    pub has_thumbnail: bool,
}

impl Attachment {
    /// One line for conversation previews, such as "Image: cat.png".
    pub fn summary(&self) -> String {
        if self.voice {
            return match self.duration_ms {
                Some(ms) => format!("Voice message ({})", format_duration(ms)),
                None => "Voice message".to_owned(),
            };
        }
        if self.sticker {
            return format!("Sticker: {}", self.name);
        }
        format!("{}: {}", self.kind.label(), self.name)
    }
}

/// The loudest a waveform value is: the scale of Matrix's MSC1767 audio
/// waveforms.
pub const WAVEFORM_MAX: u16 = 1024;

/// A waveform of `bars` values from loudness levels between 0 and 1,
/// taken at even steps: the loudest level of each stretch, or with fewer
/// levels than bars, each level for as many bars.
pub fn waveform(levels: &[f32], bars: usize) -> Vec<u16> {
    if levels.is_empty() {
        return Vec::new();
    }
    (0..bars)
        .map(|bar| {
            let start = bar * levels.len() / bars;
            let end = ((bar + 1) * levels.len() / bars).max(start + 1);
            let loudest = levels[start..end].iter().copied().fold(0.0f32, f32::max);
            (loudest.clamp(0.0, 1.0) * f32::from(WAVEFORM_MAX)).round() as u16
        })
        .collect()
}

/// "0:07", "3:25" or "1:02:03" for a duration in milliseconds.
pub fn format_duration(ms: u64) -> String {
    let seconds = ms / 1000;
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// "1.5 MB" and the like, for file sizes.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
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
            event_id: None,
            sender_name: sender_id.clone(),
            sender_id,
            body: body.into(),
            timestamp_ms,
            own: false,
            state: MessageState::Sent,
            kind: MessageKind::Text,
            encrypted: false,
            edited: false,
            reactions: Vec::new(),
            reply_to: None,
            attachment: None,
            more_files: Vec::new(),
            thread: None,
            in_thread: None,
            sender_avatar: None,
            poll: None,
            location: None,
            formatted: None,
            read_by: Vec::new(),
        }
    }
}

/// An already verified device granting a new Matrix login.
#[derive(Debug, Clone, PartialEq)]
pub enum LoginGrant {
    Waiting,
    Show {
        width: usize,
        modules: Vec<bool>,
    },
    EnterCode,
    /// This device scanned the new one's code: the new one asks for these
    /// digits.
    Digits(u8),
    Approve(String),
    Transferring,
    Done,
    Failed(String),
}

#[derive(Debug, Clone)]
pub enum GrantAction {
    /// Show a code for the new device to scan.
    Start,
    /// Go by the code the new device shows, as this device's camera read
    /// it.
    Scanned(Vec<u8>),
    Check(u8),
    Approved,
    Cancel,
}

/// How this device can sign in another one with a QR code (Matrix).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GrantWays {
    /// By showing a code the new device scans.
    pub show: bool,
    /// By scanning a code the new device shows.
    pub scan: bool,
}

/// Custom emoji and stickers that can be used in a conversation (Matrix
/// image packs, and the XMPP account's sticker packs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImagePack {
    /// Tells the pack apart from the others of the conversation.
    pub id: String,
    pub name: String,
    /// The pack's picture, by its key, as for avatars.
    pub avatar: Option<String>,
    pub images: Vec<PackImage>,
    /// The user may change what is in it.
    pub can_edit: bool,
    /// Whether the user can use it in every conversation, or only where it
    /// belongs; `None` where there is no such choice (XMPP, whose packs are
    /// the account's).
    pub everywhere: Option<bool>,
}

/// A change to an [`ImagePack`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackChange {
    Rename(String),
    AddPictures(Vec<std::path::PathBuf>),
    /// Take a picture out, by its shortcode. A pack goes with its last one.
    RemovePicture(String),
    /// Give a picture another shortcode.
    RenamePicture {
        shortcode: String,
        to: String,
    },
    Remove,
    /// Use it in every conversation, or only where it belongs, where
    /// [`ImagePack::everywhere`] is known.
    UseEverywhere(bool),
    /// List it before the pack it is after now (XMPP).
    MoveUp,
}

/// One custom emoji or sticker of an [`ImagePack`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackImage {
    /// What it is written as between colons: `blobcat` for `:blobcat:`.
    pub shortcode: String,
    /// What it shows, in words.
    pub body: String,
    /// The picture, by its key, as for avatars.
    pub key: String,
    /// It can go in text and be reacted with.
    pub emoticon: bool,
    /// It can be sent as a sticker.
    pub sticker: bool,
}

/// How to finish signing in on another device: open `url` there and
/// enter `code`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignInCode {
    pub url: String,
    pub code: String,
    /// A QR code of the page with the code filled in, when the server
    /// gives one: its width in modules, then the dark modules row by row.
    pub qr: Option<(usize, Vec<bool>)>,
}

/// Where signing in with a QR code this device shows stands: a device that
/// is signed in scans it (Matrix).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignInQr {
    /// The code to scan: its width in modules, then the dark modules row
    /// by row.
    Show { width: usize, modules: Vec<bool> },
    /// The other device scanned it and shows two digits, which prove that
    /// it was that one; answer with `SignInDigits`.
    EnterDigits,
    /// Nothing for the user to do here for now.
    Waiting,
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
    /// Matrix: sign in on the homeserver's web page (OAuth 2.0, MSC3861,
    /// or the older single sign-on) instead of with the password.
    pub browser: bool,
    /// Matrix: sign in by entering a code on a device that can open a web
    /// page (the OAuth 2.0 device authorization grant), for when the
    /// browser is elsewhere.
    pub code: bool,
    /// Matrix: sign in with a QR code shown here, which a device that is
    /// signed in scans.
    pub qr: bool,
    /// Matrix: create the account rather than sign in to it.
    pub register: bool,
    /// Matrix: the registration token a server that asks for one gave the
    /// user.
    pub token: Option<String>,
}

/// Returns the current time in milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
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

/// Trust in one device's encryption key (XMPP OMEMO).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyTrust {
    /// New, and not encrypted for: the owner has a verified device.
    #[default]
    Undecided,
    /// Encrypted for without verification, as long as none of the owner's
    /// devices is verified.
    Blind,
    /// The user compared the fingerprint.
    Verified,
    /// The user refused the key; not encrypted for.
    Untrusted,
}

/// One device's encryption key, as the security panel lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceKey {
    /// The user the device belongs to: the contact, or the account itself.
    pub owner: String,
    pub device: String,
    /// The key's fingerprint, once known.
    pub fingerprint: Option<String>,
    pub trust: KeyTrust,
    /// Listed among the owner's current devices.
    pub active: bool,
}

/// What the user can see and change about a conversation beyond its list
/// entry, for its details panel. Sent while the conversation is open.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConversationDetails {
    pub conversation: ConversationId,
    /// A room's topic (Matrix) or subject (XMPP).
    pub topic: Option<String>,
    /// The user may rename it: a room, or a contact in the roster (XMPP).
    pub can_rename: bool,
    pub can_set_topic: bool,
    /// The user may change the room's picture.
    pub can_set_avatar: bool,
    /// The user may invite people to it.
    pub can_invite: bool,
    /// A contact the user may remove from the roster (XMPP).
    pub can_remove: bool,
    /// The room has settings to show as a [`SettingsForm`]: those its
    /// server offers its owners (XMPP), or what each thing in it takes and
    /// which servers take part, for all to read (Matrix).
    pub can_configure: bool,
    /// The user may close the room for everyone (XMPP).
    pub can_destroy: bool,
    /// The user's nickname in an XMPP room they are in, which they may
    /// change.
    pub nickname: Option<String>,
    pub voice: Voice,
    /// The settings of a Matrix room.
    pub room: Option<RoomSettings>,
}

/// A Matrix room's settings and the user's rights in it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoomSettings {
    /// The address the room goes by (`m.room.canonical_alias`).
    pub main_alias: Option<String>,
    /// Its other published addresses.
    pub alt_aliases: Vec<String>,
    pub can_change_aliases: bool,
    /// Listed in the homeserver's public room directory; `None` until known.
    pub published: Option<bool>,
    /// The user may list it in the directory or take it out.
    pub can_publish: bool,
    pub join_rule: JoinRule,
    pub can_change_join_rule: bool,
    /// The spaces whose members may join, where `join_rule` goes by them.
    pub join_spaces: Vec<JoinSpace>,
    /// The room's version knows [`JoinRule::Restricted`], and
    /// [`JoinRule::KnockRestricted`].
    pub can_restrict: bool,
    pub can_knock_restrict: bool,
    pub history: HistoryVisibility,
    pub can_change_history: bool,
    pub encrypted: bool,
    /// The user may turn on encryption, which cannot be turned off.
    pub can_encrypt: bool,
    /// Its room version.
    pub version: String,
    /// The user may replace it with an upgraded room.
    pub can_upgrade: bool,
    /// The room that replaced this one, with the reason given.
    pub successor: Option<(ConversationId, Option<String>)>,
    /// The room this one replaced.
    pub predecessor: Option<ConversationId>,
    /// Pinned messages, by event ID, in the order pinned.
    pub pinned: Vec<String>,
    pub can_pin: bool,
    /// The user's own power level.
    pub own_power: i64,
    /// The power levels needed to remove someone, to ban them, and to
    /// change power levels.
    pub kick_power: i64,
    pub ban_power: i64,
    pub change_power: i64,
    /// The user may let members of no rank write, or only read (XMPP
    /// moderated rooms).
    pub can_give_voice: bool,
    /// The power level needed to delete other people's messages; `None`
    /// where nobody can.
    pub redact_power: Option<i64>,
    /// How long the room keeps messages, where it limits that.
    pub message_lifetime: Option<MessageLifetime>,
}

/// Settings the UI shows without knowing what they mean, such as those a
/// server describes (XMPP data forms, XEP-0004).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingsForm {
    pub instructions: Option<String>,
    pub fields: Vec<SettingsField>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsField {
    /// What the server calls it.
    pub name: String,
    pub label: String,
    /// More about it than its label says.
    pub help: Option<String>,
    pub input: SettingsInput,
}

/// What a setting takes, and what it is now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsInput {
    /// Nothing: the label is a text for the user, such as a heading.
    Note,
    /// A value the user may only read.
    Fixed(String),
    Switch(bool),
    /// The power level something takes, as a number.
    Level(i64),
    Text(String),
    /// A text not to show, such as a password.
    Secret(String),
    /// Any number of lines, such as addresses.
    Lines(Vec<String>),
    /// One of the options.
    One {
        chosen: Option<String>,
        options: Vec<SettingsOption>,
    },
    /// Any of the options.
    Several {
        chosen: Vec<String>,
        options: Vec<SettingsOption>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsOption {
    pub value: String,
    pub label: String,
}

/// A space whose members may join a room.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinSpace {
    pub id: ConversationId,
    /// Its name, where the user is in it.
    pub name: Option<String>,
}

/// How long a room keeps its messages (Matrix MSC1763).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessageLifetime {
    /// Messages are deleted once this many milliseconds old.
    pub max_ms: u64,
    /// The account's server applies it. Otherwise the room only asks
    /// servers to, and they may not.
    pub enforced: bool,
}

impl RoomSettings {
    /// Whether the user may remove a member with `power`: rights to kick,
    /// and more power than them.
    pub fn can_kick(&self, power: i64) -> bool {
        self.own_power >= self.kick_power && power < self.own_power
    }

    /// Whether the user may delete other people's messages.
    pub fn can_delete_others(&self) -> bool {
        self.redact_power.is_some_and(|p| self.own_power >= p)
    }

    pub fn can_ban(&self, power: i64) -> bool {
        self.own_power >= self.ban_power && power < self.own_power
    }

    /// Whether the user may change the power of someone with `power`: no
    /// one above or level with them, but the user themself.
    pub fn can_change_power_of(&self, power: i64, own: bool) -> bool {
        self.own_power >= self.change_power && (own || power < self.own_power)
    }
}

/// Who may join a room.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JoinRule {
    /// Only people invited.
    #[default]
    Invite,
    /// Anyone who knows its address.
    Public,
    /// Anyone may ask to join; members let them in.
    Knock,
    /// Members of certain spaces, or people invited.
    Restricted,
    /// As `Restricted`, and anyone else may ask to join.
    KnockRestricted,
    /// A rule Caelum does not know.
    Other,
}

impl JoinRule {
    pub fn label(self) -> &'static str {
        match self {
            JoinRule::Invite => "Only people invited",
            JoinRule::Public => "Anyone",
            JoinRule::Knock => "Anyone can ask to join",
            JoinRule::Restricted => "Members of a space",
            JoinRule::KnockRestricted => "Members of a space, others can ask",
            JoinRule::Other => "Custom",
        }
    }

    /// Whether it lets members of some spaces in.
    pub fn by_space(self) -> bool {
        matches!(self, JoinRule::Restricted | JoinRule::KnockRestricted)
    }

    /// Whether joining may take asking first.
    pub fn takes_requests(self) -> bool {
        matches!(self, JoinRule::Knock | JoinRule::KnockRestricted)
    }
}

/// Who may read a room's messages from before they joined.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HistoryVisibility {
    /// Anyone, members or not.
    WorldReadable,
    /// Members, all of its history.
    #[default]
    Shared,
    /// Members, from when they were invited.
    Invited,
    /// Members, from when they joined.
    Joined,
}

impl HistoryVisibility {
    pub fn label(self) -> &'static str {
        match self {
            HistoryVisibility::WorldReadable => "Anyone, even people who did not join",
            HistoryVisibility::Shared => "Members, since the room was made",
            HistoryVisibility::Invited => "Members, since they were invited",
            HistoryVisibility::Joined => "Members, since they joined",
        }
    }
}

/// One of the account's sessions: a device signed in to it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    /// The name it shows to the user (and, on Matrix, to others).
    pub name: Option<String>,
    /// When it was last active, in milliseconds since the Unix epoch.
    pub last_seen_ms: Option<i64>,
    /// The address it was last active from.
    pub last_seen_ip: Option<String>,
    /// It is this device.
    pub current: bool,
    /// The account's identity vouches for it: `None` when unknown.
    pub verified: Option<bool>,
}

/// What to report to the homeserver's administrators.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReportTarget {
    Message {
        conversation: ConversationId,
        /// The Matrix event ID.
        event_id: String,
    },
    Room(ConversationId),
    /// A user, by address.
    User(String),
}

/// The user's own availability as they set it (Matrix presence).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnPresence {
    pub presence: Presence,
    pub status: Option<String>,
}

/// End-to-end encryption of one conversation, for the security panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationSecurity {
    pub conversation: ConversationId,
    /// Messages sent now are encrypted.
    pub enabled: bool,
    /// The contact has published encryption keys.
    pub available: bool,
    pub own_device: String,
    pub own_fingerprint: String,
    /// The contact's devices, then the account's other devices.
    pub devices: Vec<DeviceKey>,
}

/// Formats a hex fingerprint in groups of eight for reading aloud.
pub fn group_fingerprint(hex: &str) -> String {
    hex.as_bytes()
        .chunks(8)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

/// One emoji of a short authentication string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SasEmoji {
    pub symbol: String,
    pub name: String,
}

/// Someone in a conversation whose identity changed and who the user has
/// not yet acknowledged (Matrix).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityChange {
    pub user_id: String,
    /// Display name, or the user ID.
    pub name: String,
    /// The user had verified them, so a new verification is due.
    pub verified_before: bool,
}

/// What resetting the user's encryption needs before it can go on
/// (Matrix).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResetAuth {
    /// The account password; `retry` after the server refused one.
    Password { retry: bool },
    /// Approval in the browser, at this URL (accounts signed in with
    /// OAuth 2.0).
    Approve(String),
}

/// Who a verification is with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum VerificationPeer {
    /// Another of the user's own devices: verifies this device.
    #[default]
    OwnDevice,
    /// Another person, by display name or user ID: verifies them.
    User(String),
}

/// One step of a verification, with another of the user's devices or with
/// another person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerificationStage {
    /// The other side asked to verify; accept or decline. `device` names the
    /// device that asked.
    Incoming {
        device: String,
    },
    /// This side asked; waiting for the other side to accept.
    Waiting,
    /// Both sides agreed; the emoji exchange is starting.
    Starting,
    /// Compare these with the other side. `emojis` is empty when the other
    /// device only supports numbers.
    Compare {
        emojis: Vec<SasEmoji>,
        decimals: [u16; 3],
    },
    /// This side confirmed a match; waiting for the other device.
    Confirmed,
    /// The other side can scan this QR code to verify; emojis remain
    /// possible instead. `modules` holds `width` rows of `width` modules,
    /// `true` for dark ones. With `scan`, the other side shows a code too,
    /// which this device can scan instead.
    ShowQr {
        width: usize,
        modules: Vec<bool>,
        scan: bool,
    },
    /// The other side shows a QR code for this device to scan; emojis
    /// remain possible instead.
    ScanQr,
    /// This device scanned the other side's code: waiting for the user to
    /// confirm there that it shows the scan.
    ScannedTheirs,
    /// The other side scanned the QR code: the user confirms that it shows
    /// the scan succeeded.
    QrScanned,
    /// The user confirmed the scan; waiting for the other device to finish.
    QrConfirmed,
    Done,
    Cancelled(String),
}

impl VerificationStage {
    /// `true` once the flow has ended either way.
    pub fn is_finished(&self) -> bool {
        matches!(self, Self::Done | Self::Cancelled(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn members_matching_the_start_of_their_name_come_first() {
        let member = |id: &str, name: &str| Member::new(id, name);
        let members = vec![
            member("@zed:example.org", "Zed Annex"),
            member("@bob:example.org", "Bob"),
            member("@ann:example.org", "Ann Lee"),
            member("@x:example.org", "Joanna"),
            member("@annie:example.org", "Q"),
        ];
        let names = |found: Vec<Member>| found.into_iter().map(|m| m.name).collect::<Vec<_>>();
        assert_eq!(
            names(best_members(members.clone(), "an")),
            ["Ann Lee", "Zed Annex", "Q", "Joanna"]
        );
        assert_eq!(names(best_members(members.clone(), "BOB")), ["Bob"]);
        assert!(best_members(members.clone(), "nobody").is_empty());
        assert_eq!(best_members(members, "").len(), 5);
    }

    #[test]
    fn addresses_are_emails_or_numbers_with_their_country() {
        let parsed = |typed: &str| LinkedAddress::parse(typed).map(|a| (a.kind, a.shown()));
        assert_eq!(
            parsed(" ann@example.org "),
            Some((AddressKind::Email, "ann@example.org".to_owned()))
        );
        assert_eq!(
            parsed("+49 (30) 1234-567"),
            Some((AddressKind::Phone, "+49301234567".to_owned()))
        );
        for wrong in [
            "",
            "ann",
            "@ann:example.org",
            "ann@",
            "a b@example.org",
            "030 1234567",
            "+12",
        ] {
            assert_eq!(parsed(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn mentions_are_whole_words_in_any_case() {
        assert!(mentions("hey Ann, look", "ann"));
        assert!(mentions("@ann: hi", "Ann"));
        assert!(mentions("ANN", "ann"));
        assert!(mentions("ann_is not here but ann is", "ann"));
        assert!(!mentions("Anna said", "ann"));
        assert!(!mentions("joann", "ann"));
        assert!(!mentions("anything", ""));
        assert!(mentions("ping Zoë!", "zoë"));
    }

    #[test]
    fn notification_text_is_trimmed_and_cut() {
        let id = ConversationId("c".into());
        let short = Notification::new(id.clone(), "Room", Some("Ann".into()), "  hi \n", true);
        assert_eq!(short.text, "hi");
        assert_eq!(short.body(), "Ann: hi");
        let long = "é".repeat(Notification::MAX_TEXT + 10);
        let cut = Notification::new(id, "Bob", None, &long, false);
        assert_eq!(cut.text.chars().count(), Notification::MAX_TEXT + 1);
        assert!(cut.text.ends_with('…'));
        assert_eq!(cut.body(), cut.text);
    }
}
