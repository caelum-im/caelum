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
| [RFC 6121](https://www.rfc-editor.org/rfc/rfc6121) | XMPP IM | 🟡 | 0.1.0 | Gets the roster and handles roster pushes. Sends initial presence. Every roster contact becomes a conversation. Shows each contact's availability (online, away, busy or offline) from the most available of their resources; `xa` counts as away; after a reconnect that cannot resume the stream, availability starts afresh. Adds contacts (a roster item and a subscription request) and shows incoming subscription requests to accept or decline; accepting also asks back, and a request from a contact the user added is accepted by itself. Does not yet set a status, rename or remove contacts, or edit groups. |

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
| [XEP-0085](https://xmpp.org/extensions/xep-0085.html) | Chat State Notifications | 🟡 | 0.1.0 | Shows who is composing, in one-to-one chats and MUC; a "composing" left for 40 s expires. Sends `<active/>` with every message, and `<composing/>` and `<paused/>` (5 s after the last keystroke), only to contacts with a presence subscription from us and to joined rooms. Does not send `<inactive/>` or `<gone/>`. |
| [XEP-0115](https://xmpp.org/extensions/xep-0115.html) | Entity Capabilities | 🟡 | 0.1.0 | Sends a SHA-1 caps hash of our disco features with every available presence, so the server delivers the PEP notifications we ask for with `+notify`. Does not use other entities' caps. |
| [XEP-0163](https://xmpp.org/extensions/xep-0163.html) | Personal Eventing Protocol | 🟡 | 0.1.0 | Used for OMEMO: publishes the device list and bundle, with `pubsub#access_model` `open` as publish-options (retried without options if the server refuses them), and reads contacts' device lists from `+notify` events and fetches. Events are accepted only from the bare JID they describe. |
| [XEP-0380](https://xmpp.org/extensions/xep-0380.html) | Explicit Message Encryption | 🟡 | 0.1.0 | Marks OMEMO messages with the legacy OMEMO namespace. Not read: an incoming message Conflux cannot decrypt shows as such either way. |
| [XEP-0454](https://xmpp.org/extensions/xep-0454.html) | OMEMO Media Sharing | ✅ | 0.1.0 | In encrypted chats, files are encrypted with AES-256-GCM before upload under a random name that keeps the extension, and sent as an `aesgcm://` link in the encrypted body, without OOB. Received `aesgcm://` links (12- or 16-byte IV) are downloaded over HTTPS and decrypted. |
| [XEP-0184](https://xmpp.org/extensions/xep-0184.html) | Message Delivery Receipts | ✅ | 0.1.0 | Requests receipts on one-to-one messages and shows a double tick when one arrives. Answers requests only from contacts with a presence subscription from us (§8), and not for carbons, which the receiving client answers. Not used in MUC, as the XEP advises. |
| [XEP-0333](https://xmpp.org/extensions/xep-0333.html) | Displayed Markers | 🟡 | 0.1.0 | Marks one-to-one messages markable. Sends `<displayed/>` for the latest markable message when its conversation is opened or a message arrives while it is open, to the contact's bare JID, only for contacts with a presence subscription from us. A received marker turns that message and earlier ones to a blue double tick. Not in MUC. |
| [XEP-0334](https://xmpp.org/extensions/xep-0334.html) | Message Processing Hints | 🟡 | 0.1.0 | `<no-store/>` on standalone chat states; `<store/>` on displayed markers, reactions and retractions. |
| [XEP-0308](https://xmpp.org/extensions/xep-0308.html) | Last Message Correction | ✅ | 0.1.0 | Applies corrections from the original sender only (bare JID in chats, occupant JID in rooms), newest wins, also when paging history backwards. Any own text message can be corrected, not only the last one, as other clients increasingly allow; every correction refers to the original's `id`. |
| [XEP-0424](https://xmpp.org/extensions/xep-0424.html) | Message Retraction | 🟡 | 0.1.0 | Applies retractions from the original sender and shows "Message deleted". Retracts own messages with a fallback body and a `<store/>` hint, by stanza `id` in chats and by the room's stanza id in rooms. Also reads the older `urn:xmpp:message-retract:0` form. Does not read archive tombstones or moderation (XEP-0425). |
| [XEP-0428](https://xmpp.org/extensions/xep-0428.html) | Fallback Indication | 🟡 | 0.1.0 | Cuts reply quotes marked as fallback from the body. Marks the fallback of own replies and retractions. |
| [XEP-0363](https://xmpp.org/extensions/xep-0363.html) | HTTP File Upload | ✅ | 0.1.0 | Finds the upload service on the server or its disco items, and honours its `max-file-size`. Requests a slot, uploads over HTTPS with only the allowed headers, then sends the GET URL as body and XEP-0066 link. |
| [XEP-0066](https://xmpp.org/extensions/xep-0066.html) | Out of Band Data | 🟡 | 0.1.0 | Sent with uploads. A received message whose body is exactly its OOB URL shows as an attachment: images inline (up to 15 MB), other files by name, which can be saved. Images from people outside the roster load only when tapped, as loading reveals the user's address to the file's host. |
| [XEP-0368](https://xmpp.org/extensions/xep-0368.html) | SRV records for XMPP over TLS | 📅 | | STARTTLS only for now. |
| [XEP-0384](https://xmpp.org/extensions/xep-0384.html) | OMEMO Encryption | 🟡 | 0.1.0 | The widely deployed legacy protocol (version 0.3, `eu.siacs.conversations.axolotl`, Signal protocol v3), as Conversations, Dino, Gajim and Monal speak it; written in Conflux (`crates/conflux-omemo`) and tested against python-omemo's `oldmemo`. One-to-one chats only, not MUC. Turns on for a contact once they have published devices, and stays on until turned off in that chat; a message that cannot be encrypted for any of the contact's trusted devices fails rather than going out unencrypted. A failed device list fetch keeps the list known before; only a missing node counts as no devices. Trust is blind until a contact's device is verified by fingerprint, after which their new devices must be verified too (BTBV). Publishes 100 prekeys and replaces used ones, rotates the signed prekey weekly, and repairs its own device list. Keys and sessions are stored encrypted with a key from the OS keyring; decrypted messages are kept locally so archive history stays readable. Does not support OMEMO 0.8+ (`urn:xmpp:omemo:2`) or encrypted MUC. |
| [XEP-0402](https://xmpp.org/extensions/xep-0402.html) | PEP Native Bookmarks | 📅 | | Joined rooms are stored locally for now. |
| [XEP-0444](https://xmpp.org/extensions/xep-0444.html) | Message Reactions | 🟡 | 0.1.0 | Shows reactions with counts, each sender's latest set replacing their earlier one. Sends the full own set with a `<store/>` hint, referring to the stanza `id` in chats and to the room's stanza id in rooms. Does not read restricted-reaction limits (§2.2). |
| [XEP-0461](https://xmpp.org/extensions/xep-0461.html) | Message Replies | ✅ | 0.1.0 | Shows the original's sender and text above a reply; before the original is loaded, shows the sender's quote. Sends replies with a `> ` quote marked as fallback (XEP-0428). In rooms, only messages with a room stanza id can be replied to, as the XEP requires. |
| [XEP-0388](https://xmpp.org/extensions/xep-0388.html) | Extensible SASL Profile (SASL2) | 📅 | | Requires support in tokio-xmpp. |
| [XEP-0071](https://xmpp.org/extensions/xep-0071.html) | XHTML-IM | ❌ | | Deprecated. |
