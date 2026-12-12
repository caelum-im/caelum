//! Canned accounts and conversations for screenshots and offline UI work.

use conflux_core::{
    Attachment, AttachmentKind, BackendEvent, ContactStatus, Conversation, ConversationId,
    ConversationKind, ConversationSecurity, DeviceKey, IdentityTrust, Invite, KeyTrust, Message,
    MessageKind, MessageState, PeerIdentity, Presence, Protocol, Reaction, ReplyPreview, now_ms,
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

/// Adds a Matrix and an XMPP account. Returns the conversation to open.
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

pub fn populate(chat: &Entity<ChatState>, cx: &mut App) -> ConversationId {
    let room = ConversationId("!design:example.org".into());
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
    timeline.push(utd);
    let mut sending = message(
        "7",
        "@me:example.org",
        "Me",
        "I'll write up the XEP list next.",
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
    ];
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

    let matrix_events = vec![
        BackendEvent::LoggedIn {
            user_id: "@me:example.org".into(),
        },
        BackendEvent::ConversationsReset(vec![
            design,
            ana,
            film,
            conversation(
                "!rust:example.org",
                "Rust GUI",
                ConversationKind::Group,
                14,
                "Kofi: gpui 0.3 is out",
                60,
            ),
            conversation(
                "!home:example.org",
                "Home",
                ConversationKind::Group,
                0,
                "Groceries list updated",
                400,
            ),
        ]),
        BackendEvent::TimelineReset {
            conversation: room.clone(),
            messages: timeline,
        },
        BackendEvent::HistoryExhausted(room.clone()),
        BackendEvent::Typing {
            conversation: room.clone(),
            users: vec!["Kofi".into()],
        },
    ];
    let xmpp_events = vec![
        BackendEvent::LoggedIn {
            user_id: "me@example.net".into(),
        },
        BackendEvent::ConversationsReset(vec![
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
        ]),
        BackendEvent::TimelineReset {
            conversation: juliet_id.clone(),
            messages: juliet_timeline,
        },
        BackendEvent::HistoryExhausted(juliet_id),
        BackendEvent::Security(juliet_security),
    ];
    chat.update(cx, |chat, cx| {
        chat.add_demo_account(Protocol::Matrix, "@me:example.org", matrix_events, cx);
        chat.add_demo_account(Protocol::Xmpp, "me@example.net", xmpp_events, cx);
    });
    room
}
