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
| End-to-end encryption (Olm/Megolm) | ✅ | 0.1.0 | Encrypts and decrypts through the SDK. The store is SQLite, encrypted with a random passphrase kept in the OS keyring. Once this device is verified, history sent before it existed comes from the key backup. |
| Cross-signing | ✅ | 0.1.0 | Set up automatically at sign-in for accounts that have no identity yet (see MSC3967). A device counts as verified when the account's identity signs it. |
| Device and user verification: emoji/decimal SAS (`m.sas.v1`) and QR codes (`m.qr_code.show.v1`, `m.qr_code.scan.v1`, `m.reciprocate.v1`) | 🟡 | 0.1.0 | Verifies this device with the account's own other devices, and other people from a direct chat with them (in-room requests, see MSC2241), started from either side, including both sides starting at once. When the other device can scan, Conflux shows a QR code, and the user confirms once the other device reports the scan. On Android, Conflux also offers `m.qr_code.scan.v1` and scans the code the other device shows with the camera; the other side then confirms. Either side can switch to emojis instead. Shows the 7 emojis, or numbers if the other side has no emoji support. Partial: Conflux on Linux and Windows cannot scan, as it has no camera access there. |
| User identity trust | ✅ | 0.1.0 | A direct chat's header shows whether the other person is verified. When someone in the open chat resets their identity, a banner says so. For someone never verified (a pin violation), it stays until the user acknowledges the new identity, which pins it. For someone verified, it offers to verify them again or to withdraw the verification. |
| Secret storage (`m.secret_storage`) and recovery | 🟡 | 0.1.0 | Unlocks with a recovery key or passphrase, which imports the cross-signing and backup keys and verifies this device. Sets up recovery for accounts without it and shows the new key once. A verified device makes a new recovery key, and the old one stops working. A device that cannot unlock recovery resets the encryption identity, confirmed with the account password (user-interactive auth) or on the server's account page (MSC3861), then sets up recovery again. Not yet: choosing a passphrase. |
| Server-side key backup (`m.megolm_backup.v1.curve25519-aes-sha2`) | ✅ | 0.1.0 | Turned on automatically when the account has no backup. Keys are downloaded for messages that fail to decrypt. |
| Room key requests (`m.room_key_request`) | ✅ | 0.1.0 | SDK `automatic-room-key-forwarding`, between the account's own verified devices. |
| Text messages (`m.text`, `m.notice`, `m.emote`) | ✅ | 0.1.0 | Shown. Sent messages are Markdown, with an `org.matrix.custom.html` formatted body. |
| Redactions | ✅ | 0.1.0 | Redacted events show as "Message deleted". Conflux can delete (redact) the user's own messages, after a confirmation. It does not offer redacting other people's messages as a moderator. |
| Read receipts (`m.read`) | ✅ | 0.1.0 | Sent when a room is opened, and again when someone else's message arrives while it is open. Once another member's receipt reaches an own message, that message and the ones before it show a blue double tick. |
| Push rules and notifications (`m.push_rules`) | 🟡 | 0.1.0 | Shows a system notification for each event the account's push rules say should notify, as the SDK evaluates them after decrypting; highlights count as mentions. Invitations notify through the same rules. A chat's notification level sets the room's push rules through the SDK's notification settings: all messages, mentions and keywords, off (mute), or default (the room's own rules removed), so other clients follow it too; changes made elsewhere show up. Not yet: editing keywords or the account-wide defaults. |
| Push notifications (HTTP pushers, Push Gateway API) | 🟡 | 0.1.0 | On Android with a UnifiedPush distributor, sets an HTTP pusher (app ID `rocks.conflux.app`, format `event_id_only`) for the distributor's endpoint, replacing the device's earlier one when the endpoint changes and removing it when push stops, from the background (an Android job) while Conflux is closed. The gateway is the push server's own Matrix gateway when `/_matrix/push/v1/notify` on the endpoint's host answers UnifiedPush discovery, or else `matrix.gateway.unifiedpush.org`. A push wakes Conflux, which restores the session without the UI, fetches the event it names (waiting for the room or its key from the sync), and notifies it as the push rules say, once even when the sync brings it too. Not yet: desktop, or using the unread counts in pushes to clear notifications read elsewhere while Conflux is closed. |
| Intentional mentions (`m.mentions`, spec v1.7) | ✅ | 0.1.0 | Received: a message whose `m.mentions` names the user notifies as a mention, through the push rules. Sent: every text message carries `m.mentions`, with the members the user picked after typing @ in a group chat, and each picked name links to the member (`https://matrix.to/#/@user:server`) in the formatted body. Not yet: room mentions (`@room`). |
| Typing notifications (`m.typing`) | ✅ | 0.1.0 | Shows who is typing in the open room. Sends typing while the composer has text, and stops after 5 s without a keystroke, on send, or when the room closes. |
| Rich replies (`m.in_reply_to`) | ✅ | 0.1.0 | Shows the quoted sender and text above a reply, and fetches the original when it is not loaded. Reply from a message's actions (tap or click the message). |
| Room membership | 🟡 | 0.1.0 | Joined rooms are listed. Joins by alias or ID. Invitations are listed with who sent them, and can be accepted (joined) or declined (left). Creates group rooms, private (the `private_chat` preset, encrypted from the start) or public (`public_chat`), inviting people as it does, and invites people to rooms where the power levels allow it. Leaves joined rooms from their header. No knocking. |
| Room name and topic (`m.room.name`, `m.room.topic`) | ✅ | 0.1.0 | The name titles the room and the topic shows under it. Both can be changed from the room's details where the power levels allow it (`user_can_send_state`). |
| Direct messages (`m.direct`) | ✅ | 0.1.0 | Starts a direct chat with a user ID, reusing an existing one: an encrypted room with the trusted private chat preset, marked direct. An invitation marked `is_direct` shows as a direct chat. |
| Media (`m.image`, `m.file`, `m.video`, `m.audio`) | 🟡 | 0.1.0 | Images show in the timeline, from a server thumbnail, or from the sender's thumbnail or the whole file when encrypted. Other files show their name and size and can be saved (on Android, to Downloads). Audio plays in its bubble, with its waveform (MSC3246) when the sender gave one, and seeks where the waveform is tapped. Tapping an image or a video downloads it (decrypted) and opens it in the system's viewer; other types never open, only save. Sending picks a file and uploads it through the send queue, encrypted in encrypted rooms, with the size and an image's dimensions. Not yet: playing video inside Conflux, captions on sent files, or thumbnails for sent images. |

## MSCs

| MSC | Name | Status | Since | Notes |
| --- | --- | --- | --- | --- |
| [MSC4186](https://github.com/matrix-org/matrix-spec-proposals/pull/4186) | Simplified Sliding Sync | ✅ | 0.1.0 | `SyncService` and `RoomListService` in matrix-sdk-ui. Needs a homeserver with native support, such as current Synapse or the Conduit family. |
| [MSC2676](https://github.com/matrix-org/matrix-spec-proposals/pull/2676) | Message editing | ✅ | 0.1.0 | Edits are applied and the message is marked "edited". Own text messages can be edited from their actions; the new text is sent as Markdown. |
| [MSC3575](https://github.com/matrix-org/matrix-spec-proposals/pull/3575) | Sliding Sync (proxy) | ❌ | | Replaced by MSC4186. |
| [MSC2241](https://github.com/matrix-org/matrix-spec-proposals/pull/2241) | Key verification in DMs | ✅ | 0.1.0 | Requests to verify another person go into the direct chat with them, which is created if needed; their requests show as a dialog and as a notice in the chat. The room is synced in full while a verification runs in it. |
| [MSC3967](https://github.com/matrix-org/matrix-spec-proposals/pull/3967) | No password prompt for the first cross-signing key upload | ✅ | 0.1.0 | Automatic cross-signing setup relies on it. On servers without it, set up cross-signing in another client first. |
| [MSC3916](https://github.com/matrix-org/matrix-spec-proposals/pull/3916) | Authenticated media | ✅ | 0.1.0 | Downloads and thumbnails use the authenticated endpoints when the server supports them, through the SDK. |
| [MSC2246](https://github.com/matrix-org/matrix-spec-proposals/pull/2246) | Asynchronous media uploads | 📅 | | Uploads are sent whole before the event. |
| [MSC2677](https://github.com/matrix-org/matrix-spec-proposals/pull/2677) | Annotations and reactions | 🟡 | 0.1.0 | Reactions show under a message with their counts, and the user's own are highlighted. Tapping one adds or removes the user's reaction. A message's actions offer six quick reactions; there is no full emoji picker yet. Other annotation types are ignored. |
| [MSC2781](https://github.com/matrix-org/matrix-spec-proposals/pull/2781) | Remove reply fallbacks (rich replies) | ✅ | 0.1.0 | Replies are sent without a fallback. The SDK strips fallbacks from replies other clients send. |
| [MSC3440](https://github.com/matrix-org/matrix-spec-proposals/pull/3440) | Threading | 🟡 | 0.1.0 | The room's timeline leaves out replies in threads; a thread's first message shows the number of replies and the latest (from the server's bundled `m.thread` relation and the SDK's thread cache). A thread opens in place of the room's timeline, with its first message on top, scrolls back through `/relations`, and sends text, files, voice messages and replies with `rel_type: m.thread` (and the reply fallback for clients without threads). Reactions, edits and deletes work in it. Not yet: a list of the room's threads, opening a thread from its notification, or thread subscriptions (MSC4306). |
| [MSC3771](https://github.com/matrix-org/matrix-spec-proposals/pull/3771) | Threaded read receipts | 🟡 | 0.1.0 | Reading an open thread sends a receipt for that thread as well as the room's. Unread counts in the conversation list leave out replies in threads. |
| [MSC3245](https://github.com/matrix-org/matrix-spec-proposals/pull/3245) | Voice messages | ✅ | 0.1.0 | Records from the microphone (Ogg Opus; AAC in MP4 on Android before 10) and sends `m.audio` with `org.matrix.msc3245.voice`, the duration, and a waveform of 64 values from the microphone's loudness. Received voice messages show as such, without their file name. |
| [MSC3246](https://github.com/matrix-org/matrix-spec-proposals/pull/3246) | Audio waveforms | ✅ | 0.1.0 | The `org.matrix.msc1767.audio` block's duration and waveform are shown on received audio and sent with voice messages. |
| [MSC3861](https://github.com/matrix-org/matrix-spec-proposals/pull/3861) | Next-generation auth (OAuth 2.0 / OIDC) | 🟡 | 0.1.0 | "Sign in with the browser" on the sign-in form, through the SDK's OAuth 2.0 API. Conflux registers as a native client and gets the redirect on a loopback server at `127.0.0.1` (RFC 8252), on desktop and Android. A full user ID is passed as a hint (MSC4198). Sessions are saved with their refreshed tokens and restored, and signing out revokes the token. Resetting the encryption identity opens the server's account page to approve it (`org.matrix.cross_signing_reset`) and finishes once approved. Not yet: managing the account on the server's page. |
| [MSC2964](https://github.com/matrix-org/matrix-spec-proposals/pull/2964) | OAuth 2.0 authorization code grant | ✅ | 0.1.0 | With PKCE, through the SDK. |
| [MSC2965](https://github.com/matrix-org/matrix-spec-proposals/pull/2965) | OAuth 2.0 server metadata discovery | ✅ | 0.1.0 | Decides whether a server offers browser sign-in. |
| [MSC2966](https://github.com/matrix-org/matrix-spec-proposals/pull/2966) | OAuth 2.0 dynamic client registration | ✅ | 0.1.0 | Registers at each sign-in, as a native application named Conflux. |
| [MSC2967](https://github.com/matrix-org/matrix-spec-proposals/pull/2967) | API scopes | ✅ | 0.1.0 | Requests the client API scope and a device scope, through the SDK. |
| [MSC4198](https://github.com/matrix-org/matrix-spec-proposals/pull/4198) | `login_hint` with a Matrix ID | ✅ | 0.1.0 | Sent when the user ID field holds a full user ID. |
| [MSC4108](https://github.com/matrix-org/matrix-spec-proposals/pull/4108) | Sign in with a QR code | 📅 | | Depends on MSC3861. |
| [MSC3401](https://github.com/matrix-org/matrix-spec-proposals/pull/3401) / [MSC4143](https://github.com/matrix-org/matrix-spec-proposals/pull/4143) | MatrixRTC group calls | 📅 | | |
| [MSC1767](https://github.com/matrix-org/matrix-spec-proposals/pull/1767) | Extensible events | ❌ | | Not until servers and other clients adopt it. |
