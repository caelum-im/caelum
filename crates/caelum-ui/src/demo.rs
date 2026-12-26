// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Canned accounts and conversations for screenshots and offline UI work.

use std::sync::Arc;

use caelum_core::{
    AccountEvent, Attachment, AttachmentKind, BackendEvent, ContactStatus, Conversation,
    ConversationId, ConversationKind, ConversationSecurity, DeviceKey, EncryptionEvent,
    IdentityTrust, Invite, KeyTrust, LinkPreview, LinkPreviewResult, MediaEvent, Message,
    MessageKind, MessageState, PeerIdentity, Poll, PollAnswer, Presence, Protocol, Reaction,
    Reader, ReplyPreview, RoomEvent, SettingsField, SettingsForm, SettingsInput, Space, SpaceChild,
    TimelineEvent, now_ms,
};
use gpui::{App, Entity};

use crate::state::ChatState;

const MIN: i64 = 60_000;

fn conversation(
    id: &str,
    name: &str,
    kind: ConversationKind,
    unread: u64,
    last: &str,
    ago_min: i64,
) -> Conversation {
    let mut c = Conversation::new(id, name, kind);
    c.unread = unread;
    c.last_message = Some(last.to_owned());
    c.last_activity_ms = Some(now_ms() - ago_min * MIN);
    c
}

/// Someone who read up to a message, with a picture when `avatar`.
fn reader(id: &str, name: &str, avatar: Option<&str>) -> Reader {
    Reader {
        id: id.into(),
        name: name.into(),
        avatar: avatar.map(Into::into),
    }
}

fn message(id: &str, sender: &str, name: &str, body: &str, ago_min: i64, own: bool) -> Message {
    let mut m = Message::text(id, sender, body, now_ms() - ago_min * MIN);
    m.sender_name = name.to_owned();
    m.own = own;
    m.encrypted = true;
    m
}

/// A 320×200 gradient as a 24-bit BMP, the demo's sample photo.
pub fn sample_image() -> Vec<u8> {
    let (w, h) = (320u32, 200u32);
    let pixels = w * h * 3;
    let mut bmp = Vec::with_capacity(54 + pixels as usize);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(54 + pixels).to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&54u32.to_le_bytes());
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&(w as i32).to_le_bytes());
    bmp.extend_from_slice(&(h as i32).to_le_bytes());
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&24u16.to_le_bytes());
    bmp.extend_from_slice(&[0; 24]);
    // Rows go bottom to top, as blue, green, red.
    for y in 0..h {
        for x in 0..w {
            let t = x as f32 / w as f32;
            let sky = y as f32 / h as f32;
            let r = 250. - 40. * (1. - sky);
            let g = 120. + 90. * sky * (1. - t * 0.5);
            let b = 90. + 140. * sky * t;
            bmp.extend_from_slice(&[b as u8, g as u8, r as u8]);
        }
    }
    bmp
}

/// The room both demos open.
fn design_room() -> ConversationId {
    ConversationId(match caelum_core::app().protocol {
        Protocol::Matrix => "!design:example.org".into(),
        Protocol::Xmpp => "design@rooms.example.net".into(),
    })
}

/// The Matrix room with a poll, a sticker and a link.
pub fn rust_room() -> ConversationId {
    ConversationId("!rust:example.org".into())
}

/// The Matrix space the demo rooms belong to.
pub fn space() -> ConversationId {
    ConversationId("!anemo:example.org".into())
}

const BLOG: &str = "https://example.org/blog/gpui-0-3";

fn rust_timeline() -> Vec<Message> {
    let mut link = message(
        "r1",
        "@kofi:example.org",
        "Kofi",
        &format!("gpui 0.3 is out: {BLOG}"),
        70,
        false,
    );
    link.sender_avatar = Some("mxc://example.org/kofi".into());
    let mut poll = message("r2", "@me:example.org", "Me", "", 64, true);
    poll.state = MessageState::Read;
    poll.poll = Some(Poll {
        question: "Which toolkit for the settings screen?".into(),
        answers: vec![
            PollAnswer {
                id: "a".into(),
                text: "Stay with gpui-base".into(),
                votes: 3,
                own: true,
            },
            PollAnswer {
                id: "b".into(),
                text: "Write our own controls".into(),
                votes: 1,
                own: false,
            },
            PollAnswer {
                id: "c".into(),
                text: "Wait for the next release".into(),
                votes: 0,
                own: false,
            },
        ],
        max_selections: 1,
        disclosed: true,
        ended: false,
        voters: 4,
    });
    let mut sticker = message("r3", "@kofi:example.org", "Kofi", "", 61, false);
    sticker.sender_avatar = Some("mxc://example.org/kofi".into());
    sticker.attachment = Some(Attachment {
        kind: AttachmentKind::Image,
        name: "Sunset".into(),
        dimensions: Some((320, 200)),
        sticker: true,
        ..Default::default()
    });
    let mut reply = message(
        "r4",
        "@lee:example.org",
        "Lee",
        "Voted. The text layout fixes alone are worth it.",
        60,
        false,
    );
    reply.reactions = vec![Reaction {
        key: "🦀".into(),
        count: 2,
        own: true,
    }];
    // Formatting, as Matrix clients send it alongside the plain text.
    let mut tip = message("r5", "@kofi:example.org", "Kofi", "", 58, false);
    tip.sender_avatar = Some("mxc://example.org/kofi".into());
    tip.body =
        "To see the layout timings, run it with RUST_LOG:\nRUST_LOG=gpui=debug cargo run".into();
    tip.formatted = Some({
        use caelum_core::markup::{Block, BlockKind, Rich, Span, Style};
        let mut line = Block::new(
            BlockKind::Paragraph,
            "To see the layout timings, run it with RUST_LOG:",
        );
        line.spans = vec![
            Span {
                range: 11..25,
                style: Style::Bold,
            },
            Span {
                range: 39..47,
                style: Style::Code,
            },
        ];
        Rich {
            blocks: vec![
                line,
                Block::new(BlockKind::Code, "RUST_LOG=gpui=debug cargo run"),
            ],
        }
    });
    let mut place = message("r6", "@lee:example.org", "Lee", "", 57, false);
    place.location = caelum_core::Location::new(52.5163, 13.3777).map(|mut place| {
        place.description = Some("The meetup, by the east gate".into());
        place.accuracy = Some(20.);
        place
    });
    vec![link, poll, sticker, reply, tip, place]
}

/// The conversation in the list's row `ix`, from its top.
pub fn listed(ix: usize, chat: &ChatState) -> ConversationId {
    let mut rows = chat.listed();
    rows.nth(ix).expect("as many conversations").id.clone()
}

/// What a backend answers when the demo browses [`space`].
pub fn space_rooms() -> BackendEvent {
    let room = |id: &str, name: &str, topic: Option<&str>, members, joined, space| SpaceChild {
        id: ConversationId(id.into()),
        alias: None,
        name: name.into(),
        topic: topic.map(Into::into),
        avatar: None,
        members,
        joined,
        space,
        suggested: id == "!releases:example.org",
    };
    BackendEvent::Room(RoomEvent::SpaceRooms {
        space: space(),
        rooms: vec![
            room(
                "!design:example.org",
                "Design review",
                Some("Screens before they ship"),
                6,
                true,
                false,
            ),
            room("!rust:example.org", "Rust GUI", None, 41, true, false),
            room(
                "!releases:example.org",
                "Releases",
                Some("Announcements only"),
                1_204,
                false,
                false,
            ),
            room(
                "!android:example.org",
                "Android",
                Some("Builds, keyboards and push"),
                87,
                false,
                false,
            ),
            room(
                "!translate:example.org",
                "Translations",
                None,
                19,
                false,
                true,
            ),
        ],
        more: false,
        error: None,
    })
}

/// What a backend answers when the demo searches [`rust_room`].
pub fn search_results(query: &str) -> BackendEvent {
    BackendEvent::Timeline(TimelineEvent::SearchResults {
        conversation: rust_room(),
        query: query.into(),
        messages: rust_timeline()
            .into_iter()
            .filter(|m| caelum_core::matches_query(&m.body, query))
            .collect(),
        note: Some("Searched the messages this device has loaded.".into()),
        error: None,
    })
}

/// The design review room's topic and what the user may change, and who is
/// in it, as the backend reports them when its details open.
pub fn design_details() -> Vec<BackendEvent> {
    let conversation = design_room();
    let member = |name: &str| {
        let id = name.to_lowercase();
        let address = match caelum_core::app().protocol {
            Protocol::Matrix => format!("@{id}:example.org"),
            Protocol::Xmpp => format!("{id}@example.net"),
        };
        caelum_core::Member::new(&address, name)
    };
    vec![
        details(Default::default(), None),
        BackendEvent::Room(RoomEvent::Members {
            conversation,
            members: ["Me", "Ana", "Kofi", "Lee", "Mira", "Sam"]
                .map(member)
                .to_vec(),
        }),
    ]
}

/// The design review room's details for an administrator, with addresses, who
/// may join and what is pinned.
pub fn room_settings() -> BackendEvent {
    let settings = caelum_core::RoomSettings {
        main_alias: Some("#design:example.org".into()),
        alt_aliases: vec!["#design-review:example.org".into()],
        can_change_aliases: true,
        published: Some(false),
        can_publish: true,
        join_rule: caelum_core::JoinRule::Restricted,
        can_change_join_rule: true,
        join_spaces: vec![caelum_core::JoinSpace {
            id: space(),
            name: Some("Anemo".into()),
        }],
        can_restrict: true,
        can_knock_restrict: true,
        can_change_history: true,
        version: "10".into(),
        can_upgrade: true,
        pinned: vec!["$4".into()],
        can_pin: true,
        own_power: 100,
        kick_power: 50,
        ban_power: 50,
        change_power: 100,
        ..Default::default()
    };
    details(Default::default(), Some(settings))
}

/// The message pinned there.
pub fn pinned() -> BackendEvent {
    let mut message = Message::text("$4", "@ana:example.org", "The screens to review", 0);
    message.event_id = Some("$4".into());
    message.sender_name = "Ana".into();
    BackendEvent::Room(RoomEvent::Pinned {
        conversation: design_room(),
        messages: vec![message],
    })
}

/// The design review room, where the user may only read.
pub fn read_only() -> BackendEvent {
    details(caelum_core::Voice::Missing, None)
}

fn details(voice: caelum_core::Voice, room: Option<caelum_core::RoomSettings>) -> BackendEvent {
    BackendEvent::Room(RoomEvent::Details(caelum_core::ConversationDetails {
        conversation: design_room(),
        topic: Some("Screens before they ship".into()),
        can_rename: true,
        can_set_topic: true,
        can_set_avatar: true,
        can_invite: true,
        can_remove: false,
        can_configure: false,
        can_destroy: false,
        nickname: None,
        voice,
        room,
    }))
}

/// Who `@a` in the design review room may mean.
pub fn mention_matches() -> BackendEvent {
    let member =
        |id: &str, name: &str| caelum_core::Member::new(format!("@{id}:example.org"), name);
    BackendEvent::Room(RoomEvent::MemberMatches {
        conversation: design_room(),
        query: "a".into(),
        members: vec![
            member("ana", "Ana"),
            member("amir", "Amir Haddad"),
            member("astrid", "Astrid"),
        ],
    })
}

/// What each thing in the design review room takes, for a moderator.
pub fn permissions() -> BackendEvent {
    let field = |name: &str, input: SettingsInput| SettingsField {
        name: name.into(),
        label: name.into(),
        help: None,
        input,
    };
    BackendEvent::Room(RoomEvent::SettingsForm {
        conversation: ConversationId("!design:example.org".into()),
        result: Ok(SettingsForm {
            instructions: Some(
                "Moderators usually have level 50, admins 100 and everyone else 0. \
                 Each of these takes the level beside it, or a higher one."
                    .into(),
            ),
            fields: vec![
                field("Send messages", SettingsInput::Level(0)),
                field("Invite people", SettingsInput::Level(0)),
                field("Remove people", SettingsInput::Level(50)),
                field("Ban people", SettingsInput::Level(50)),
                field("Upgrade the room", SettingsInput::Fixed("100".into())),
                field("Servers", SettingsInput::Note),
                field(
                    "Servers that may take part",
                    SettingsInput::Lines(vec!["*".into()]),
                ),
                field(
                    "Servers kept out",
                    SettingsInput::Fixed("spam.example, *.spam.example".into()),
                ),
                field(
                    "Let in servers that are only an IP address",
                    SettingsInput::Switch(false),
                ),
            ],
        }),
    })
}

/// The account's sessions, as the backend lists them for the settings.
pub fn devices() -> BackendEvent {
    let device =
        |id: &str, name: &str, ago_min: i64, current: bool, verified: bool| caelum_core::Device {
            id: id.into(),
            name: Some(name.into()),
            last_seen_ms: Some(now_ms() - ago_min * MIN),
            last_seen_ip: Some("192.0.2.7".into()),
            current,
            verified: Some(verified),
        };
    BackendEvent::Account(AccountEvent::Devices(Ok(vec![
        device("ABCDEFGHIJ", "Anemo on Linux", 1, true, true),
        device("KLMNOPQRST", "Element X on a phone", 90, false, false),
    ])))
}

/// The design review room's threads.
pub fn threads() -> BackendEvent {
    let entry = |root: &str, sender: &str, body: &str, replies, latest: (&str, &str)| {
        caelum_core::ThreadEntry {
            root: root.into(),
            sender: sender.into(),
            body: body.into(),
            summary: caelum_core::ThreadSummary {
                replies,
                latest: Some((latest.0.into(), latest.1.into())),
            },
            unread: 0,
        }
    };
    BackendEvent::Timeline(TimelineEvent::ThreadList {
        conversation: ConversationId("!design:example.org".into()),
        entries: vec![
            entry(
                "4",
                "Kofi",
                "Nice. Are encrypted rooms decrypting on first open?",
                3,
                ("Me", "Yes, as soon as the room keys arrive."),
            ),
            entry(
                "2",
                "Ana",
                "The room list felt much faster on my phone.",
                1,
                ("Kofi", "Same here."),
            ),
        ],
        more: false,
        error: None,
    })
}

/// The design review room's picture failing to load.
pub fn failed_picture() -> BackendEvent {
    BackendEvent::Media(MediaEvent::Media {
        conversation: design_room(),
        message_id: "4b".into(),
        thumbnail: true,
        whole: false,
        result: Err("The server no longer has it".into()),
    })
}

/// The direct chat with Ana, a verified Matrix user.
pub fn ana() -> Conversation {
    let mut ana = conversation(
        "!ana:example.org",
        "Ana",
        ConversationKind::Direct,
        2,
        "See you at 3?",
        25,
    );
    ana.presence = Some(Presence::Online);
    ana.encrypted = true;
    ana.peer = Some(PeerIdentity {
        user_id: "@ana:example.org".into(),
        trust: IdentityTrust::Verified,
    });
    ana
}

/// A message of the design review room as it is in Vireo's demo.
fn on_xmpp(mut m: Message) -> Message {
    if let Some((name, _)) = m.sender_id.trim_start_matches('@').split_once(':') {
        m.sender_id = format!("{name}@example.net");
    }
    // Not the rest of the way: groups do not say who read what.
    m.read_by.clear();
    match m.id.as_str() {
        "3" => m.body = "Yes, it signs in with Bind 2 now. That takes under a second here.".into(),
        "5" => m.body = "Yes, as soon as the others know your device.".into(),
        _ => {}
    }
    m
}

/// Adds an account of the app's protocol. Returns the conversation to open.
pub fn populate(chat: &Entity<ChatState>, cx: &mut App) -> ConversationId {
    let room = design_room();
    let mut timeline = vec![
        message(
            "1",
            "@ana:example.org",
            "Ana",
            "Morning! Did the new build land?",
            190,
            false,
        ),
        message(
            "2",
            "@ana:example.org",
            "Ana",
            "The room list felt much faster on my phone.",
            189,
            false,
        ),
        {
            let mut m = message(
                "3",
                "@me:example.org",
                "Me",
                "Yes, sliding sync is on now. Initial load is under a second here.",
                150,
                true,
            );
            m.state = MessageState::Read;
            m.reply_to = Some(ReplyPreview {
                sender_name: "Ana".into(),
                body: "Morning! Did the new build land?".into(),
            });
            m.reactions = vec![
                Reaction {
                    key: "🎉".into(),
                    count: 2,
                    own: false,
                },
                Reaction {
                    key: "👍".into(),
                    count: 1,
                    own: true,
                },
            ];
            m
        },
        message(
            "4",
            "@kofi:example.org",
            "Kofi",
            "Nice. Are encrypted rooms decrypting on first open?",
            42,
            false,
        ),
        message(
            "5",
            "@me:example.org",
            "Me",
            "Yes, as soon as the room keys arrive.",
            40,
            true,
        ),
        {
            let mut m = message(
                "4b",
                "@ana:example.org",
                "Ana",
                "The new sunset palette",
                41,
                false,
            );
            m.attachment = Some(Attachment {
                kind: AttachmentKind::Image,
                name: "palette.bmp".into(),
                mime: Some("image/bmp".into()),
                size: Some(192_054),
                dimensions: Some((320, 200)),
                ..Default::default()
            });
            m
        },
        {
            let mut m = message("5b", "@kofi:example.org", "Kofi", "", 30, false);
            m.attachment = Some(Attachment {
                kind: AttachmentKind::File,
                name: "room-list-profile.pdf".into(),
                mime: Some("application/pdf".into()),
                size: Some(2_400_000),
                ..Default::default()
            });
            m
        },
        {
            let mut m = message("5c", "@ana:example.org", "Ana", "", 29, false);
            m.attachment = Some(Attachment {
                kind: AttachmentKind::Audio,
                name: "Voice message.ogg".into(),
                mime: Some("audio/ogg".into()),
                size: Some(41_000),
                duration_ms: Some(12_400),
                waveform: (0..40u16)
                    .map(|i| 200 + (i * 37 % 11) * 70 + if i % 7 < 3 { 150 } else { 0 })
                    .collect(),
                voice: true,
                ..Default::default()
            });
            m
        },
    ];
    let mut utd = message(
        "6",
        "@lee:example.org",
        "Lee",
        "Unable to decrypt this message yet",
        12,
        false,
    );
    utd.kind = MessageKind::Undecryptable;
    utd.read_by = vec![
        reader("@kofi:example.org", "Kofi", Some("mxc://example.org/kofi")),
        reader("@ana:example.org", "Ana", None),
        reader("@sam:example.org", "Sam", None),
        reader("@priya:example.org", "Priya", None),
        reader("@jo:example.org", "Jo", None),
    ];
    timeline.push(utd);
    // Someone who stopped reading a while back.
    if let Some(m) = timeline.iter_mut().find(|m| m.id == "3") {
        m.read_by = vec![reader("@mia:example.org", "Mia", None)];
    }
    let mut sending = message(
        "7",
        "@me:example.org",
        "Me",
        "I'll write up the release notes next.",
        1,
        true,
    );
    sending.state = MessageState::Sending;
    timeline.push(sending);

    let ana = ana();
    let mut juliet = conversation(
        "juliet@example.net",
        "Juliet",
        ConversationKind::Direct,
        1,
        "Are you coming tonight?",
        5,
    );
    juliet.presence = Some(Presence::Away);
    juliet.encrypted = true;
    juliet.contact = Some(ContactStatus::Added);
    let mut mercutio = conversation(
        "mercutio@example.net",
        "mercutio@example.net",
        ConversationKind::Direct,
        0,
        "",
        30,
    );
    mercutio.last_message = None;
    mercutio.contact = Some(ContactStatus::NotAdded);
    mercutio.contact_request = true;
    let juliet_id = ConversationId("juliet@example.net".into());
    let juliet_timeline = vec![
        message(
            "j1",
            "juliet@example.net",
            "Juliet",
            "Did the new keys reach you?",
            12,
            false,
        ),
        message(
            "j2",
            "me@example.net",
            "me",
            "Yes, I checked your fingerprint.",
            9,
            true,
        ),
        message(
            "j3",
            "juliet@example.net",
            "Juliet",
            "Are you coming tonight?",
            5,
            false,
        ),
        message("j4", "me@example.net", "me", "Yes, around eight.", 3, true),
        message(
            "j5",
            "me@example.net",
            "me",
            "Should I bring anything?",
            2,
            true,
        ),
    ];
    let mut juliet_timeline = juliet_timeline;
    for m in &mut juliet_timeline {
        m.state = match m.id.as_str() {
            "j2" | "j4" => MessageState::Read,
            "j5" => MessageState::Delivered,
            _ => m.state,
        };
    }
    let juliet_security = ConversationSecurity {
        conversation: juliet_id.clone(),
        enabled: true,
        available: true,
        own_device: "1849304712".into(),
        own_fingerprint: "05e1d1b9c7a3f0e2a6d4b8c0f2e4a6c8b0d2f4e6a8c0b2d4f6e8a0c2b4d6f8e0".into(),
        devices: vec![
            DeviceKey {
                owner: "juliet@example.net".into(),
                device: "771205503".into(),
                fingerprint: Some(
                    "3c9a1e7f5b2d8c4a6e0f1b3d5c7e9a2b4d6f8a0c2e4b6d8f0a1c3e5b7d9f1a3c".into(),
                ),
                trust: KeyTrust::Verified,
                active: true,
            },
            DeviceKey {
                owner: "juliet@example.net".into(),
                device: "120044871".into(),
                fingerprint: Some(
                    "8f2b6d0a4c8e2f6b0d4a8c2e6f0b4d8a2c6e0f4b8d2a6c0e4f8b2d6a0c4e8f2b".into(),
                ),
                trust: KeyTrust::Undecided,
                active: true,
            },
            DeviceKey {
                owner: "me@example.net".into(),
                device: "309112876".into(),
                fingerprint: Some(
                    "a4c8e2f6b0d4a8c2e6f0b4d8a2c6e0f4b8d2a6c0e4f8b2d6a0c4e8f2b6d0a4c8".into(),
                ),
                trust: KeyTrust::Blind,
                active: true,
            },
        ],
    };

    let mut design = conversation(
        "!design:example.org",
        "Design review",
        ConversationKind::Group,
        0,
        "Ana: The room list felt much faster",
        1,
    );
    design.encrypted = true;
    let mut film = conversation(
        "!film:example.org",
        "Film night",
        ConversationKind::Group,
        0,
        "",
        20,
    );
    film.last_message = None;
    film.invite = Some(Invite {
        inviter: Some("Kofi".into()),
        inviter_address: None,
    });

    let mut rust = conversation(
        "!rust:example.org",
        "Rust GUI",
        ConversationKind::Group,
        14,
        "Lee: Voted. The text layout fixes",
        60,
    );
    rust.avatar = Some("mxc://example.org/rust".into());
    rust.mentions = 1;
    let picture = Arc::new(sample_image());
    let avatar = |key: &str| {
        BackendEvent::Media(MediaEvent::Avatar {
            key: key.into(),
            result: Ok(picture.clone()),
        })
    };
    let mut xmpp_design = design.clone();
    xmpp_design.id = room.clone();
    let xmpp_timeline = timeline.iter().cloned().map(on_xmpp).collect();
    let matrix_events = vec![
        BackendEvent::LoggedIn {
            user_id: "@me:example.org".into(),
        },
        BackendEvent::Account(AccountEvent::OwnName(Some("Robin".into()))),
        BackendEvent::Room(RoomEvent::ConversationsReset(vec![
            design,
            ana,
            film,
            rust,
            conversation(
                "!home:example.org",
                "Home",
                ConversationKind::Group,
                0,
                "Groceries list updated",
                400,
            ),
        ])),
        BackendEvent::Timeline(TimelineEvent::TimelineReset {
            conversation: room.clone(),
            messages: timeline,
        }),
        BackendEvent::Timeline(TimelineEvent::HistoryExhausted(room.clone())),
        BackendEvent::Timeline(TimelineEvent::Typing {
            conversation: room.clone(),
            users: vec!["Kofi".into()],
        }),
        BackendEvent::Timeline(TimelineEvent::TimelineReset {
            conversation: rust_room(),
            messages: rust_timeline(),
        }),
        BackendEvent::Timeline(TimelineEvent::HistoryExhausted(rust_room())),
        avatar("mxc://example.org/rust"),
        avatar("mxc://example.org/kofi"),
        BackendEvent::Media(MediaEvent::LinkPreview {
            conversation: rust_room(),
            url: BLOG.into(),
            result: LinkPreviewResult::Ready(LinkPreview {
                url: BLOG.into(),
                title: Some("GPUI 0.3 released".into()),
                description: Some(
                    "Faster text layout, image fitting and a new list element.".into(),
                ),
                site: Some("Example Blog".into()),
                image: Some(picture.clone()),
            }),
        }),
        BackendEvent::Room(RoomEvent::Spaces(vec![
            Space {
                id: space(),
                name: "Anemo".into(),
                avatar: None,
                level: 0,
                rooms: vec![room.clone(), rust_room()],
                can_edit: true,
                can_rename: true,
                can_invite: true,
                topic: Some("Everything about the app".into()),
                can_set_topic: true,
                can_set_avatar: true,
            },
            Space {
                id: ConversationId("!friends:example.org".into()),
                name: "Friends".into(),
                avatar: None,
                level: 0,
                rooms: vec![ConversationId("!home:example.org".into())],
                ..Default::default()
            },
        ])),
    ];
    let xmpp_events = vec![
        BackendEvent::LoggedIn {
            user_id: "me@example.net".into(),
        },
        BackendEvent::Room(RoomEvent::ConversationsReset(vec![
            xmpp_design,
            juliet,
            mercutio,
            conversation(
                "devs@conference.example.net",
                "devs",
                ConversationKind::Group,
                0,
                "romeo: MAM works on the new server",
                90,
            ),
        ])),
        BackendEvent::Timeline(TimelineEvent::TimelineReset {
            conversation: juliet_id.clone(),
            messages: juliet_timeline,
        }),
        BackendEvent::Timeline(TimelineEvent::HistoryExhausted(juliet_id)),
        BackendEvent::Encryption(EncryptionEvent::Security(juliet_security)),
        BackendEvent::Timeline(TimelineEvent::TimelineReset {
            conversation: room.clone(),
            messages: xmpp_timeline,
        }),
        BackendEvent::Timeline(TimelineEvent::HistoryExhausted(room.clone())),
    ];
    let protocol = caelum_core::app().protocol;
    let (user, events, other) = match protocol {
        Protocol::Matrix => ("@me:example.org", matrix_events, "!home:example.org"),
        Protocol::Xmpp => ("me@example.net", xmpp_events, "devs@conference.example.net"),
    };
    chat.update(cx, |chat, cx| {
        let account = chat.add_demo_account(protocol, user, events, cx);
        // Something written in another room and not sent yet.
        chat.set_draft(
            (account, ConversationId(other.into()), None),
            "Don't forget the oat milk",
        );
    });
    room
}
