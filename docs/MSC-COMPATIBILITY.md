# Matrix compatibility (MSCs)

Which Matrix Spec Change proposals (MSCs) and spec features Conflux
implements. Conflux talks to Matrix through
[matrix-sdk](https://github.com/matrix-org/matrix-rust-sdk) 0.20 and
matrix-sdk-ui 0.20 (`crates/conflux-matrix`).

**Keep this file true.** Update it in the same change as any change in
protocol behaviour. A row is ✅ only if Conflux uses the feature, not merely
because the SDK could.

| Status | Meaning |
| --- | --- |
| ✅ | Supported |
| 🟡 | Partial: see notes |
| 📅 | Planned |
| ❌ | Not planned |

## Spec features (merged into the Client-Server API)

| Feature | Status | Since | Notes |
| --- | --- | --- | --- |
| Password login (`m.login.password`) | ✅ | 0.1.0 | Full MXID, or a localpart plus homeserver. Discovery through `.well-known`. |
| Refresh tokens (spec v1.3) | ✅ | 0.1.0 | Requested at login. Refreshed tokens are saved as they arrive. |
| Logout | ✅ | 0.1.0 | Signs the device out on the server and deletes local data. |
| End-to-end encryption (Olm/Megolm) | 🟡 | 0.1.0 | Encrypts and decrypts through the SDK. The store is SQLite, encrypted with a random passphrase kept in the OS keyring. No device verification, cross-signing, key backup or recovery yet. A new login cannot read history sent before it existed. |
| Room key requests (`m.room_key_request`) | 🟡 | 0.1.0 | SDK `automatic-room-key-forwarding`. Only helps between verified devices, and Conflux cannot verify yet. |
| Text messages (`m.text`, `m.notice`, `m.emote`) | ✅ | 0.1.0 | Shown. Sent messages are Markdown, with an `org.matrix.custom.html` formatted body. |
| Redactions | 🟡 | 0.1.0 | Redacted events show as "Message deleted". Conflux cannot redact. |
| Read receipts (`m.read`) | ✅ | 0.1.0 | Sent when a room is opened. |
| Room membership | 🟡 | 0.1.0 | Joined rooms are listed. Joins by alias or ID. No invites, leave or knock. |
| Media (images, files, voice, video) | 📅 | | Shown as a placeholder line, for example "Image: name.png". |

## MSCs

| MSC | Name | Status | Since | Notes |
| --- | --- | --- | --- | --- |
| [MSC4186](https://github.com/matrix-org/matrix-spec-proposals/pull/4186) | Simplified Sliding Sync | ✅ | 0.1.0 | `SyncService` and `RoomListService` in matrix-sdk-ui. Needs a homeserver with native support, such as current Synapse or the Conduit family. |
| [MSC2676](https://github.com/matrix-org/matrix-spec-proposals/pull/2676) | Message editing | 🟡 | 0.1.0 | Edits are applied and the message is marked "edited". Conflux cannot send edits. |
| [MSC3575](https://github.com/matrix-org/matrix-spec-proposals/pull/3575) | Sliding Sync (proxy) | ❌ | | Replaced by MSC4186. |
| [MSC3916](https://github.com/matrix-org/matrix-spec-proposals/pull/3916) | Authenticated media | 📅 | | Comes with media support. The SDK already uses the authenticated endpoints. |
| [MSC2246](https://github.com/matrix-org/matrix-spec-proposals/pull/2246) | Asynchronous media uploads | 📅 | | With media support. |
| [MSC2677](https://github.com/matrix-org/matrix-spec-proposals/pull/2677) | Annotations and reactions | 📅 | | |
| [MSC2781](https://github.com/matrix-org/matrix-spec-proposals/pull/2781) | Remove reply fallbacks (rich replies) | 📅 | | Replies show only their body today. |
| [MSC3440](https://github.com/matrix-org/matrix-spec-proposals/pull/3440) | Threading | 📅 | | |
| [MSC3245](https://github.com/matrix-org/matrix-spec-proposals/pull/3245) | Voice messages | 📅 | | |
| [MSC3861](https://github.com/matrix-org/matrix-spec-proposals/pull/3861) | Next-generation auth (OAuth 2.0 / OIDC) | 📅 | | Includes MSC2964, MSC2965, MSC2966 and MSC2967. Needed for matrix.org-style MAS servers that have no password login. |
| [MSC4108](https://github.com/matrix-org/matrix-spec-proposals/pull/4108) | Sign in with a QR code | 📅 | | Depends on MSC3861. |
| [MSC3401](https://github.com/matrix-org/matrix-spec-proposals/pull/3401) / [MSC4143](https://github.com/matrix-org/matrix-spec-proposals/pull/4143) | MatrixRTC group calls | 📅 | | |
| [MSC1767](https://github.com/matrix-org/matrix-spec-proposals/pull/1767) | Extensible events | ❌ | | Not until servers and other clients adopt it. |
