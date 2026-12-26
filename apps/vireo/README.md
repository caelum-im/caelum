<img src="icons/icon.svg" width="96" alt="">

# Vireo

A chat client for **[XMPP](https://xmpp.org)** on Linux, macOS, Windows, Android
and the web. See [the repository's README](../../README.md) for what it shares
with its sibling [Anemo](../anemo/README.md), how to build and run it, and what
does not work yet.

| Desktop | Phone |
| --- | --- |
| ![Desktop, light](../../docs/screenshots/vireo/desktop-light.png) | ![Phone, chat](../../docs/screenshots/vireo/phone-chat.png) |
| ![Desktop, dark](../../docs/screenshots/vireo/desktop-dark.png) | ![Phone, conversations](../../docs/screenshots/vireo/phone-list.png) |
| ![OMEMO fingerprints](../../docs/screenshots/vireo/omemo.png) | ![Signing in](../../docs/screenshots/vireo/phone-login.png) |

## What it does on XMPP

[docs/XMPP-COMPATIBILITY.md](../../docs/XMPP-COMPATIBILITY.md) lists the RFCs
and XEPs one by one, as [`vireo.doap`](vireo.doap) does for machines (XEP-0453).

- Create an account from the sign-in form, on servers that let apps register
  (XEP-0077).
- Automatic discovery of STARTTLS and direct TLS (XEP-0368). Leave Server
  blank for discovery, enter `host[:port]` for STARTTLS (default 5222), or
  `xmpps://host[:port]` for direct TLS (default 5223).
- XMPP over WebSocket (RFC 7395) and over HTTP with BOSH (XEP-0206), for
  networks that only let HTTPS through: enter the service's `wss://` or
  `https://` URL as Server. With Server blank, Vireo tries the services the
  domain announces (XEP-0156) when no TCP connection succeeds.
- Roster, with each contact's availability and status message. Add contacts
  with the pencil over the list, and accept or decline requests from others in
  their chat. Rename or remove a contact from their chat's info, or
  put them in groups, which the list can then show one at a time. As you type
  a name to add, people in your server's directory show, if it has one
  (XEP-0055). Give yourself a name for your contacts in the settings
  (XEP-0172).
- One-to-one chat, with typing notifications (XEP-0085), delivery receipts
  (XEP-0184) and read markers (XEP-0333), which private group chats have too.
  What you read on one device shows as read on your others (XEP-0490).
- Group chats (MUC): join by address, accept or decline invitations, and leave
  from the chat's menu. Create them on your server's group chat service,
  private (members only, encrypted) or public, and invite people. In **Group
  chat settings**, from the menu or the info, owners rename one and moderators
  set its topic; owners change any setting the server offers for it under
  **More settings**, and can close it for everyone. Moderators delete
  others' messages (XEP-0425) and, from the list of members, remove people;
  admins ban and unban them there and make them admins, moderators or members. Where only
  some may write, ask the moderators to let you, or answer such requests in
  that list, where moderators also let someone write or only read, and where
  you can message an occupant privately. Change your nickname in the chat's
  info.
  **Browse public group chats**, under the pencil over the list, on your
  server's group chat service or another server's, and search them by name or
  description. Group chats are kept as
  bookmarks on the server (XEP-0402), so your other clients join and leave
  them too. Rooms that older clients bookmarked (XEP-0048) are joined the
  first time you sign in, and theirs get the rooms you join, where the server
  does not see to that itself.
- Mention people in a group chat by typing @ and picking them, or `@room` for
  everyone (XEP-0513, and XEP-0372 for older clients).
- Reactions (XEP-0444), replies (XEP-0461), corrections (XEP-0308) and
  retractions (XEP-0424), from a message's actions.
- Threads (XEP-0201): **Reply in a thread** starts one at a message, which
  then shows how many replies it has and the latest. The replies show in the
  conversation as well, marked as in a thread, as not every client keeps
  threads apart. The threads button in the header lists them, also those from
  before what is loaded, and is tinted while one has replies you have not
  seen. The bell in a thread's header follows it: then every reply notifies
  you, and otherwise only mentions.
- Messages encrypted in a way Vireo cannot read, such as with OpenPGP, say
  which.
- Shared images in the timeline, and sending files through HTTP File Upload
  (XEP-0363), with their name, size and hash (XEP-0447), which received files
  are checked against. Large pictures go with a small copy in the message
  (XEP-0264), which shows before the picture loads, and for people outside
  your contacts instead of it. What you type goes with the file as its
  caption; clients without XEP-0447 show it as a message before the file.
- Locations: share a place from the attach button, by its coordinates or a
  link to a map, or, on Android and in the browser, where you are. It goes as
  its `geo:` address, as in Conversations.
- Stickers (XEP-0449): the sticker button in the emoji picker sends them. Its
  + makes a pack of your pictures, the pencil beside a pack names it, adds and
  removes stickers or moves it up, and **Add sticker pack** on a sticker
  someone sent you adds the pack it is from.
- OMEMO end-to-end encryption in one-to-one chats and private group chats
  (members-only rooms that show members' addresses): OMEMO 2 with devices that
  speak it, and legacy OMEMO, as Conversations, Dino, Gajim and Monal use it,
  with the others. Both share one identity, so a fingerprint verified once
  holds for both. It turns on by itself once a contact, or a room member, has
  OMEMO devices, and never falls back to sending unencrypted. Files are
  encrypted too (XEP-0448, XEP-0454). The lock in a chat's header shows
  fingerprints to verify, and turns encryption off or on for that chat.
- Message Carbons, so messages sent from other clients show up too, and those
  from while Vireo was closed are fetched from the archive.
- History from the server archive (MAM), which search also asks where the
  server supports full-text search (XEP-0431). Encrypted messages are searched
  on the device: the newest 10,000 of each chat that it has read, kept
  encrypted.
- Chats open at once, without a connection too: the contact list and the
  newest 5,000 messages of each chat that this device has seen (2,000 on
  Android and in the browser) are kept on it, encrypted. They also stay where
  the server has no archive. Leaving a room deletes its messages from the
  device.
- Pictures of contacts and of yourself (XEP-0084, or the vCard picture of
  XEP-0153) and of rooms (XEP-0486), each checked against its hash. Set your
  own picture in **Settings**, and, as a group chat's owner, its picture in
  the group chat's settings.
- **Settings** for the account: your picture, your availability
  (online, away or busy) and status message, the people you block (XEP-0191),
  changing your password and closing the account (XEP-0077). Report and block
  someone from their chat's info or one of their messages (XEP-0377).
- Link previews are loaded by Vireo itself, and only once you tap them, as the
  site learns your IP address.
- Stream Management, and quick reconnects where the server offers them: one
  round trip signs in with a token instead of the password and resumes or sets
  up the session (SASL2, Bind 2 and FAST; XEP-0388, XEP-0386, XEP-0484).
- Calls between two people (Jingle). OMEMO keeps the servers from listening
  in, with clients that have it, and the call says whether the other device is
  verified. Without it, the call warns that the servers could listen in.
- What notifies you in group chats is shared with your other clients through
  their bookmarks (XEP-0492), and in one-to-one chats with your other Vireo
  devices. The default is every message in one-to-one chats and private group
  chats, and messages mentioning you in public rooms.
- A spoiler hides a message as a whole, with what you write before the marks
  as the hint.
- Voice messages go as an audio file.
- Pushes (XEP-0357) go through a push app server, `caelum-push` (a separate
  repository), and say only, encrypted, that a message waits. They are signed
  (VAPID), and on Android Vireo gives the distributor the app server's key, so
  that a distributor that supports it takes pushes for the account from that
  app server only. Group chats push too: closing Vireo leaves the session on
  the server, still in its rooms, and the next run resumes it.

## Signing in, and push

- Enter an address (JID) like `you@example.org`. Set the server field only if
  SRV records are missing, as `host` or `host:port`. In the browser, which can
  neither look up SRV records nor open TCP connections, Vireo finds the
  server's WebSocket or BOSH address in its host-meta (XEP-0156); enter a
  `wss://` or `https://` URL if the server does not publish one.
- For push, Vireo registers the endpoint that the UnifiedPush distributor or
  the browser gives it with a `caelum-push` app server, and enables push on
  the account's server, which must support XEP-0357 (ejabberd's `mod_push`,
  Prosody's `mod_cloud_notify`). It uses the app server the account's server
  offers among its services if there is one, or else `push.caelum.im`.
- Group chats push only if the server lets streams be resumed (XEP-0198):
  Vireo then leaves its session there when it stops. With Client State
  Indication (XEP-0352) as well, the server holds back presence while Vireo is
  away, instead of waking the phone for each one. On ejabberd, that is
  `mod_stream_mgmt`, `mod_client_state` and `mod_push_keepalive` (which keeps
  such sessions for 72 hours); `resend_on_timeout: if_offline` keeps the
  messages of one that timed out.
- For signing in with a token on reconnects, enable ejabberd's
  `mod_auth_fast`; ejabberd 26.09 offers it over TCP only, not over WebSocket
  or BOSH.
- A distributor may change the endpoint at any time, as those whose endpoints
  expire do (Conversations and its forks, with ejabberd's `mod_unified_push`,
  renew them daily). While Vireo is closed, it then starts the account in the
  background to tell its server.

## Known limitations

- **Calls:** there are no group calls. Only people on your contact list can
  ring you, as a call tells the other side your network address. When a device
  moves to another network in a call with Dino, the call goes on only if the
  other side can still be reached the way it was, or by an address found
  since, as Dino does not start over.
- **Rooms and messages:** public rooms cannot be encrypted, as OMEMO needs to
  know every member. The notification settings of one-to-one chats are shared
  only with your other Vireo devices, as XMPP names no place for them.
  Searching public rooms reads the service's list a page at a time, as XMPP
  has no search for them, so on a service with thousands of rooms a search may
  stop short. Your stickers show only as long as your server keeps the
  uploads, and the order you put their packs in stays on this device. A search
  finds only the encrypted messages that this device has read, and those read
  before Vireo kept them for searching once they load again. XMPP names no
  place for which threads you follow and how far you read them, so both stay
  on this device. It knows the threads of the messages it has loaded once, the
  newest 10,000 of each conversation.
- **Push** needs a server with XEP-0357, and for group chats one that lets
  streams be resumed (XEP-0198) for long enough.
- **Web:** Vireo works in the browser only with servers that offer WebSocket
  or BOSH.
