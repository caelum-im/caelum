# XMPP compatibility (XEPs and RFCs)

Which XMPP specifications Conflux implements. The XMPP side is built on
[tokio-xmpp](https://gitlab.com/xmpp-rs/xmpp-rs) 6 and xmpp-parsers 0.23
(`crates/conflux-xmpp`). The machine-readable copy of this list is
[`conflux.doap`](../conflux.doap) ([XEP-0453](https://xmpp.org/extensions/xep-0453.html)).

**Keep this file and `conflux.doap` true and in step.** Update both in the
same change as any change in protocol behaviour.

| Status | Meaning |
| --- | --- |
| ✅ | Supported |
| 🟡 | Partial: see notes |
| 📅 | Planned |
| ❌ | Not planned |

## RFCs

| RFC | Name | Status | Since | Notes |
| --- | --- | --- | --- | --- |
| [RFC 6120](https://www.rfc-editor.org/rfc/rfc6120) | XMPP Core | ✅ | 0.1.0 | Through tokio-xmpp: STARTTLS (rustls), SASL SCRAM-SHA-256/-1 and PLAIN, resource binding. Uses `tls-exporter` channel binding (`-PLUS`) when the server offers it. Connects via SRV, or to a given host and port. Unsupported IQ requests get `service-unavailable`. |
| [RFC 6121](https://www.rfc-editor.org/rfc/rfc6121) | XMPP IM | 🟡 | 0.1.0 | Gets the roster and handles roster pushes. Sends initial presence. Every roster contact becomes a conversation. Does not yet handle subscription requests, show contact presence or edit the roster. |

## XEPs

| XEP | Name | Status | Since | Notes |
| --- | --- | --- | --- | --- |
| [XEP-0030](https://xmpp.org/extensions/xep-0030.html) | Service Discovery | 🟡 | 0.1.0 | Answers `disco#info` (identity `client/pc`, or `client/phone` on Android). Does not query servers or contacts. |
| [XEP-0045](https://xmpp.org/extensions/xep-0045.html) | Multi-User Chat | 🟡 | 0.1.0 | Join by room JID, with the JID's local part as nickname. Groupchat send and receive, with own messages matched by reflection. Joined rooms are remembered and rejoined on every new stream. No private messages, invitations, subject, occupant list, nickname change or room configuration. |
| [XEP-0059](https://xmpp.org/extensions/xep-0059.html) | Result Set Management | ✅ | 0.1.0 | Pages MAM queries backwards (`before`, `max` = 30). |
| [XEP-0198](https://xmpp.org/extensions/xep-0198.html) | Stream Management | ✅ | 0.1.0 | Through tokio-xmpp: acks and stream resumption. A resumed stream does not repeat the session setup. |
| [XEP-0199](https://xmpp.org/extensions/xep-0199.html) | XMPP Ping | 🟡 | 0.1.0 | Answers pings. Does not send them, because XEP-0198 acks cover liveness. |
| [XEP-0203](https://xmpp.org/extensions/xep-0203.html) | Delayed Delivery | ✅ | 0.1.0 | `<delay/>` sets the message time, including inside forwarded MAM results. |
| [XEP-0280](https://xmpp.org/extensions/xep-0280.html) | Message Carbons | ✅ | 0.1.0 | Enabled on each new stream. Carbons are accepted only from the account's own bare JID. Sent carbons show as own messages in the peer's conversation. |
| [XEP-0297](https://xmpp.org/extensions/xep-0297.html) | Stanza Forwarding | ✅ | 0.1.0 | Unwrapped for carbons and MAM. |
| [XEP-0313](https://xmpp.org/extensions/xep-0313.html) | Message Archive Management | ✅ | 0.1.0 | When a conversation opens and on scroll-back: the user archive filtered by `with` for one-to-one chats, and the room archive for MUC. Stops at `complete`. |
| [XEP-0359](https://xmpp.org/extensions/xep-0359.html) | Unique and Stable Stanza IDs | ✅ | 0.1.0 | Sends `origin-id`. Deduplicates by `origin-id`, then by `stanza-id`, trusting the latter only when `by` names the archive. |
| [XEP-0085](https://xmpp.org/extensions/xep-0085.html) | Chat State Notifications | 📅 | | |
| [XEP-0115](https://xmpp.org/extensions/xep-0115.html) | Entity Capabilities | 📅 | | |
| [XEP-0184](https://xmpp.org/extensions/xep-0184.html) | Message Delivery Receipts | 📅 | | |
| [XEP-0333](https://xmpp.org/extensions/xep-0333.html) | Displayed Markers | 📅 | | |
| [XEP-0308](https://xmpp.org/extensions/xep-0308.html) | Last Message Correction | 📅 | | Corrections show as new messages today. |
| [XEP-0363](https://xmpp.org/extensions/xep-0363.html) | HTTP File Upload | 📅 | | |
| [XEP-0368](https://xmpp.org/extensions/xep-0368.html) | SRV records for XMPP over TLS | 📅 | | STARTTLS only for now. |
| [XEP-0384](https://xmpp.org/extensions/xep-0384.html) | OMEMO Encryption | 📅 | | Messages are not end-to-end encrypted on XMPP yet. |
| [XEP-0402](https://xmpp.org/extensions/xep-0402.html) | PEP Native Bookmarks | 📅 | | Joined rooms are stored locally for now. |
| [XEP-0444](https://xmpp.org/extensions/xep-0444.html) | Message Reactions | 📅 | | |
| [XEP-0461](https://xmpp.org/extensions/xep-0461.html) | Message Replies | 📅 | | |
| [XEP-0388](https://xmpp.org/extensions/xep-0388.html) | Extensible SASL Profile (SASL2) | 📅 | | Requires support in tokio-xmpp. |
| [XEP-0071](https://xmpp.org/extensions/xep-0071.html) | XHTML-IM | ❌ | | Deprecated. |
