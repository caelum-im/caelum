# Anemo

A chat client for **Matrix** and **XMPP**, in one window, on Linux, macOS,
Windows, Android and the web. Written in Rust with [GPUI](https://www.gpui.rs/),
[gpui-base](https://crates.io/crates/gpui-base) and
[gpui-mobile](https://github.com/itsbalamurali/gpui-mobile).

| Desktop | Phone |
| --- | --- |
| ![Desktop, light](docs/screenshots/desktop-light.png) | ![Phone, chat](docs/screenshots/phone-chat.png) |
| ![Desktop, dark](docs/screenshots/desktop-dark.png) | ![Phone, conversations](docs/screenshots/phone-list.png) |
| ![Room details](docs/screenshots/room-info.png) | ![Phone, emoji picker](docs/screenshots/phone-emoji-picker.png) |
| ![Verifying a device](docs/screenshots/verify-device.png) | ![Comparing emojis](docs/screenshots/phone-emojis.png) |
| ![OMEMO fingerprints in an XMPP chat](docs/screenshots/omemo.png) | ![A new recovery key](docs/screenshots/recovery-key.png) |
| ![A verified person's identity changed](docs/screenshots/identity-changed.png) | ![Comparing emojis with another person](docs/screenshots/phone-verify-person.png) |
| ![A picture opened whole](docs/screenshots/picture-viewer.png) | ![Phone, a picture opened whole](docs/screenshots/phone-picture-viewer.png) |

> **Status: early MVP.** Text chat and media work on both networks, with
> end-to-end encryption: on Matrix with verification of devices and people
> and with recovery, on XMPP with OMEMO. Voice and video calls are new, and
> have been tried with Element Web, Element X, Dino and Conversations. See
> the compatibility lists below.

## Features

- A Discord-style layout: a rail of spaces, a sidebar of conversations in
  sections (requests, favourites, direct messages, rooms), the timeline,
  and on wide windows the members of the open group chat beside it.
- Several accounts at once, from either network, with one conversation list
  per account. The account panel at the foot of the sidebar opens the
  account menu: switch or add accounts, choose a local avatar color, or
  switch between roomy and compact messages on desktop.
- Pictures of people, rooms and your own account where they have one, and
  initials where they do not. Each run of messages from one sender starts
  with their picture and name; the time of the others shows on hover.
- Text you write and do not send stays with its conversation, or thread,
  as a draft, also across restarts.
- **Forward** a message, its text or its file, to another conversation of
  the same account from the message's actions.
- Search the open conversation from the magnifier in its header, and tap
  a result to see it in the timeline, which loads back to it.
- An emoji picker, by group or searched by name: the smiley after a
  message's quick reactions reacts with any emoji, and the smiley beside
  the composer writes one.
- Spoilers: write `||like this||` to hide text until readers tap it. XMPP
  hides a message as a whole, with what you write before the marks as the
  hint.
- **Voice and video calls**, from the handset in a conversation's
  header, which asks what kind of call.
  Whoever calls rings on all of your devices until you answer or decline on
  one. The call shows over its conversation, or as a bar over the others
  while you read elsewhere, and can fill the window. Mute yourself, turn
  your camera on or off, share your screen or a single window or app with
  what plays there, and on a phone change between its cameras and turn the
  loudspeaker on. The devices take out echo and noise, and send smaller
  pictures where the connection is slow. A call goes on when you leave the
  Wi-Fi, and its conversation says how each one went: how long you talked,
  or that you missed it.
  - Two people's devices connect to each other where they can, through the
    server's STUN and TURN servers where they cannot, encrypted from one to
    the other. On XMPP, OMEMO keeps the servers from listening in, with
    clients that have it, and the call says whether the other device is
    verified. Without it, the call warns that the servers could listen in.
  - On Matrix, rooms have group calls too (MatrixRTC, as in Element Call),
    where your homeserver has a media server. A bar over the conversation
    says who is in one, with a button to join. What you say and show is
    encrypted for the others in the call, and the media server cannot
    hear it in an encrypted room. Your camera goes out in up to three
    sizes, so someone with a slow connection makes the picture smaller
    only for themselves.
  - On Android, a call rings over the lock screen, where you can answer,
    mute yourself and hang up without unlocking. It goes on in the
    background with a notification to hang up from, and rings while Anemo
    is closed if it stays connected or is woken by a push.
- Link previews: a message's first link shows the page's title,
  description and picture under it. Where loading the preview would tell
  someone about you, it waits until you tap **Preview**.
- **Matrix:**
  - Password login, or signing in with the browser on servers that use
    OAuth 2.0 (the Matrix Authentication Service, MSC3861).
  - Signing in with a code (the OAuth 2.0 device authorization grant): choose
    **Use a browser on another device**, open the page Anemo shows on any
    phone or computer, enter the code and approve the sign-in there. For
    devices whose own browser can't come back to Anemo.
  - QR sign-in (MSC4108) on servers with OAuth device authorization, which
    also passes on your encryption keys. Either device shows the code:
    enter your homeserver and choose **Show a QR code to scan** on the new
    device, or **Scan a QR code** there where it has a camera. The device that is signed in needs to be
    verified, with recovery set up, and offers both in **Encryption and
    recovery** from the key button. Type the two digits one device shows
    on the other, and approve the sign-in in the browser.
  - Simplified Sliding Sync (MSC4186) room list.
  - Timelines with scroll-back.
  - Start direct chats by user ID, join rooms by alias or ID, and accept
    or decline invitations. Before you join a room by its address, Anemo
    shows its name, topic, members and who can join. Joining a room that
    takes requests asks to join; its members let you in from the room's
    details.
  - Create group rooms, private and encrypted or public, and invite
    people. A room's details (the ⓘ in its header) show its topic and,
    where your power level allows, change its name and topic or invite
    someone.
  - Markdown sending.
  - Mention people in a group chat by typing @ and picking them from its
    members; their clients notify them (`m.mentions`). `@room` mentions
    everyone, where your power level allows.
  - Images in the timeline, and sending files and images (encrypted in
    encrypted rooms), large pictures with a thumbnail. What you type goes
    with the file as its caption. A large file's message goes ahead of the
    file (MSC2246), so that what you write next does not wait for it.
  - Reactions (MSC2677), replies, and editing and deleting your own
    messages: tap or click a message for its actions.
  - Spaces: the rail at the window's edge holds Home and your spaces.
    A space's rooms show in the sidebar, those of its inner spaces under
    their own headings, and the grid button beside its name lists all of
    its rooms, joined or not, to join them. Create spaces, invite people
    to them, change their name, topic and picture, and choose their rooms,
    the order of these and which to suggest. A room can let the members of a
    space join without an invitation.
  - Locations: share a place from the attach button, by its coordinates or
    a link to a map, or, on Android and in the browser, where you are. A
    place someone shared opens on OpenStreetMap; a live location shows
    where they were last.
  - Live locations (MSC3489): on Android and in the browser, share where you
    go for 15 minutes, an hour or eight. The conversation says so
    meanwhile, with a button to stop, and a pin marks it in the list. On
    Android it goes on while the app is in the background, whose
    notification then says so, and, if you allow that with **When closed
    too**, once you closed the app. The room has to let you: often only its
    moderators may, until **Share a live location** in its permissions is
    set to 0.
  - Polls (MSC3381): start one from the attach button, vote, change your
    vote, and end your own polls, or change them until someone votes. The votes show once you have voted, or
    for some polls once they end.
  - Stickers, as small pictures.
  - Custom emoji and stickers from image packs: the room's, its spaces',
    and those you enabled everywhere. The emoji picker lists them after
    the recently used emoji; a custom emoji goes in a message as its
    `:shortcode:`, which is sent as its picture, or as a reaction. The
    sticker button in the picker switches to the stickers, sent with a
    tap. A message of custom emoji alone shows their pictures large;
    among words they show a line tall, and copy as their shortcodes.
    In rooms where you may, the picker's + makes a pack and the pencil
    beside one changes it; the globe beside a pack offers it in all your
    rooms.
  - Search, on the device, of about the last three months of your rooms
    and whatever else it has loaded, encrypted rooms included, and with
    **Search older messages** back to the start of the room. A setting
    loads the whole history of all rooms in the background instead.
  - Link previews come from your homeserver; in encrypted rooms only
    once you tap them, as the server learns the link.
  - Threads (MSC3440): replies in a thread stay out of the room's
    timeline, and the message that starts one shows how many replies it
    has and the latest. Tapping that, or a message's Thread action, opens
    the thread, where everything sent goes into it. The threads button
    (two speech bubbles) in the room header lists its threads. Unread replies count
    toward the room total, and a reply notification opens its thread.
    Where the server lets you follow threads (MSC4306), only replies in
    those you follow notify you: ones you wrote in, were mentioned in, or
    turned on with the bell in the thread's header.
  - Read receipts, shown as ticks on your messages, or kept private
    (`m.read.private`), and typing notifications.
  - Create an account from the sign-in form, and sign in through a
    server's legacy single sign-on page.
  - **Account settings** in the account menu: your name, picture,
    availability and status message, private read receipts, your sessions
    (rename or sign out), the people you ignore, the email addresses and
    phone numbers linked to the account, changing your password, and
    closing the account.
  - Organize rooms: favourites, low priority and your own groups, with
    chips over the list to show only some, and **Mark as unread**.
  - Pinned messages, over the timeline and in a room's details.
  - **Browse public rooms** on your server or another one, and find
    people in the user directory as you type an address.
  - Room management from a room's details, where your power level
    allows: the picture, addresses, the room directory, who can join and
    read the history, turning on encryption, upgrading the room, members'
    roles, removing and banning, and deleting others' messages.
    **Permissions** shows and sets the level each of these takes, and which
    servers may take part. Report messages, rooms and people to your server.
  - End-to-end encrypted rooms through matrix-sdk, with an encrypted SQLite
    store.
  - Device verification with another of your devices by QR code, which
    either side scans (Anemo does where there is a camera), by comparing emojis, or with your recovery key.
    Recovery setup and server-side key backup, so a new device can read
    your earlier encrypted messages, with a recovery key and, if you like,
    a passphrase of your own. A lost recovery key can be replaced
    from the key button, or, with no device left to unlock it, the
    encryption reset with your password or on your server's account page.
    **Account settings** also saves the keys of your messages to a file
    under a passphrase, and reads such a file from another client.
  - Verify the people you chat with by comparing emojis, from the shield
    in a direct chat's header. Anemo warns when someone in a chat resets
    their identity, and offers to verify again someone you had verified.
- **XMPP:**
  - Create an account from the sign-in form, on servers that let apps
    register (XEP-0077).
  - Automatic discovery of STARTTLS and direct TLS (XEP-0368). Leave
    Server blank for discovery, enter `host[:port]` for STARTTLS (default
    5222), or `xmpps://host[:port]` for direct TLS (default 5223).
  - XMPP over WebSocket (RFC 7395) and over HTTP with BOSH (XEP-0206), for
    networks that only let HTTPS through: enter the service's `wss://` or
    `https://` URL as Server. With Server blank, Anemo tries the services
    the domain announces (XEP-0156) when no TCP connection succeeds.
  - Roster, with each contact's availability and status message. Add
    contacts with the person icon, and accept or decline requests from others in their chat.
    Rename or remove a contact from the details in their chat's header, or
    put them in groups, which the list can then show one at a time. As you
    type a name to add, people in your server's directory show, if it has
    one (XEP-0055). Give yourself a name for your contacts in the settings
    (XEP-0172).
  - One-to-one chat, with typing notifications (XEP-0085), delivery
    receipts (XEP-0184) and read markers (XEP-0333), which private group
    chats have too. What you read on one device shows as read on your
    others (XEP-0490).
  - Group chats (MUC): join by address, accept or decline invitations,
    and leave from the room's header. Create rooms on your server's group
    chat service, private (members only, encrypted) or public, and invite
    people; owners rename them and moderators set their topic. From a
    room's details, moderators remove people and delete their messages
    (XEP-0425), and admins ban and unban them and make them admins,
    moderators or members. Owners change any setting the server offers
    for the room under **More settings**, and can close the room for
    everyone. Where only some may write, ask the moderators to let you, or
    answer such requests in the member list, where moderators also let
    someone write or only read. Change your nickname in a
    room's details, and message an occupant privately from the members
    list. **Browse public rooms** on your server's group chat service or
    another server's, and search them by name or description. Rooms are
    kept as bookmarks on the server (XEP-0402), so your other clients
    join and leave them too. Rooms that older clients bookmarked
    (XEP-0048) are joined the first time you sign in, and theirs get the
    rooms you join, where the server does not see to that itself.
  - Mention people in a group chat by typing @ and picking them, or
    `@room` for everyone (XEP-0513, and XEP-0372 for older clients).
  - Reactions (XEP-0444), replies (XEP-0461), corrections (XEP-0308) and
    retractions (XEP-0424), from a message's actions.
  - Threads (XEP-0201): **Reply in a thread** starts one at a message,
    which then shows how many replies it has and the latest. The replies
    show in the conversation as well, marked as in a thread, as not every
    client keeps threads apart. The threads button in the header lists
    them, also those from before what is loaded, and is tinted while one has
    replies you have not seen. The bell in a thread's header follows it:
    then every reply notifies you, and otherwise only mentions.
  - Messages encrypted in a way Anemo cannot read, such as with OpenPGP,
    say which.
  - Shared images in the timeline, and sending files through HTTP File
    Upload (XEP-0363), with their name, size and hash (XEP-0447), which
    received files are checked against. Large pictures go with a small copy
    in the message (XEP-0264), which shows before the picture loads, and
    for people outside your contacts instead of it. What you type goes with the file
    as its caption; clients without XEP-0447 show it as a message before
    the file.
  - Locations: share a place from the attach button, as for Matrix, sent
    as its `geo:` address as in Conversations.
  - Stickers (XEP-0449): the sticker button in the emoji picker sends
    them. Its + makes a pack of your pictures, the pencil beside a pack
    names it, adds and removes stickers or moves it up, and **Add sticker
    pack** on a sticker someone sent you adds the pack it is from.
  - OMEMO end-to-end encryption in one-to-one chats and private group
    chats (members-only rooms that show members' addresses): OMEMO 2
    with devices that speak it, and legacy OMEMO, as Conversations, Dino,
    Gajim and Monal use it, with the others. Both share one identity, so a
    fingerprint verified once holds for both. It turns on by
    itself once a contact, or a room member, has OMEMO devices, and never
    falls back to sending unencrypted. Files are encrypted too (XEP-0448,
    XEP-0454).
    The lock in a chat's header shows fingerprints to verify, and turns
    encryption off or on for that chat.
  - Message Carbons, so messages sent from other clients show up too, and
    those from while Anemo was closed are fetched from the archive.
  - History from the server archive (MAM), which search also asks where
    the server supports full-text search (XEP-0431). Encrypted messages
    are searched on the device: the newest 10,000 of each chat that it has
    read, kept encrypted.
  - Chats open at once, without a connection too: the contact list and the
    newest 5,000 messages of each chat that this device has seen (2,000 on
    Android and in the browser) are kept on it, encrypted. They also stay
    where the server has no archive. Leaving a room deletes its messages
    from the device.
  - Pictures of contacts and of yourself (XEP-0084, or the vCard picture
    of XEP-0153) and of rooms (XEP-0486), each checked against its hash.
    Set your own picture in **Account settings**, and, as a room's owner,
    the room's in its details.
  - **Account settings** in the account menu: your picture, your
    availability (online, away or busy) and status message, the people
    you block (XEP-0191), changing your password and closing the account
    (XEP-0077). Report and block someone from their chat's details or
    one of their messages (XEP-0377).
  - Link previews are loaded by Anemo itself, and only once you tap
    them, as the site learns your IP address.
  - Stream Management, and quick reconnects where the server offers them:
    one round trip signs in with a token instead of the password and
    resumes or sets up the session (SASL2, Bind 2 and FAST; XEP-0388,
    XEP-0386, XEP-0484).
- Notifications for new messages in chats you are not looking at, with the
  sender, their picture (not yet on macOS and Windows) and the start of the
  message. Clicking one opens the chat, and
  reading the chat, here or on another device, removes it. The bell in a
  chat's header sets what notifies you there: the default, every message,
  only mentions, or nothing. On Matrix these are the account's push rules,
  which your other clients share, and the account's settings change its
  defaults and the keywords that notify you, whether each kind of message
  makes a sound and is highlighted (servers start with rooms silent), or
  turn all of them off. macOS leaves the app no say in the sound. On
  XMPP those of group chats are shared
  through their bookmarks (XEP-0492) and those of one-to-one chats with
  your other Anemo devices, and the default is every message in one-to-one chats and
  private group chats, and messages mentioning you in public rooms.
- On the desktop, closing the window leaves Anemo running, so that messages
  keep arriving. An icon in the tray (on macOS, the Dock's) opens the window
  again, as does starting Anemo again. To quit, use the icon or **Quit
  Anemo** in the account menu. **Account settings → While Anemo is closed** makes closing
  the window quit instead, and starts Anemo, without its window, when you
  sign in to the computer.
- On Android, Anemo stays connected in the background while an account is
  signed in, through a foreground service with a silent "Connected"
  notification. It can stay connected after it is closed too, and after
  the phone restarts, so that messages notify without a push distributor:
  Anemo asks once when the phone has none, and **Account settings → While Anemo is
  closed** changes it.
- Push notifications on Android through
  [UnifiedPush](https://unifiedpush.org), with a distributor app such as
  ntfy. Once Anemo is closed, the server still tells the phone of each
  message that notifies, and Anemo starts in the background to fetch and
  decrypt it and show the notification. No message content passes through
  the push servers:
  - Matrix pushes carry only the event's ID.
  - XMPP pushes (XEP-0357) go through a push app server,
    `anemo-push` (a separate repository), and say only, encrypted, that a
    message waits. They are signed (VAPID), and Anemo gives the
    distributor the app server's key, so that a distributor that supports
    it takes pushes for the account from that app server only. Group chats
    push too: closing Anemo leaves the session
    on the server, still in its rooms, and the next run resumes it.
- Push notifications in the browser, for messages that come while no Anemo
  tab is open, through the browser's own push service (Web Push). A
  service worker starts the account to fetch and decrypt the message, as
  Anemo does on Android, and says who wrote what; clicking the notification
  opens the conversation. With a passphrase set, or where the message cannot
  be fetched in time, it says only that there is a new one. Pushes say no
  more than those on Android, encrypted. For both Matrix and XMPP accounts
  they come through `anemo-push`.
- Sessions persist. Passwords, tokens and store keys go in the OS keyring:
  Secret Service on Linux, Keychain on macOS and Credential Manager on
  Windows. On Android they are
  encrypted with a key held in the Android Keystore. In the browser they
  are kept in the site's storage, as other web clients keep theirs. Set a
  passphrase in **Account settings** to encrypt them there: Anemo then
  asks for it each time it opens (see Known limitations).
- Animated GIF, WebP, PNG (APNG) and AVIF pictures play inline while the
  window is active. The system’s reduced-motion setting keeps them still.
- Tapping a picture shows it whole over the window, downloading the original
  where the timeline had a thumbnail. It zooms with the wheel, a pinch, a
  double tap or click, or the + and − keys. When zoomed in, it moves by
  dragging. Swiping or the arrow keys step through the conversation's other
  pictures and videos. Pulling the picture up or down closes it, as do Back
  and Escape. Its bar forwards it, saves it, or opens it in another app.
- Audio messages play in the timeline, with a waveform to seek in. They go
  on while you are in another conversation: a bar at the top pauses or stops
  them, and leads back to the message.
  Voice messages are recorded from the microphone button that takes the
  Send button's place while nothing is typed; on Matrix they go as voice
  messages (MSC3245) with their waveform, on XMPP as an audio file.
  Desktop plays and records Ogg Opus itself; Android uses its own media
  player and recorder (Ogg Opus from Android 10, AAC before). The browser
  plays what it knows itself, and records Ogg Opus, or AAC where it has no
  Opus.
- Tapping a video plays it over the window, in the same viewer as pictures.
  A tap, Space or K pauses it, M mutes it, and a slider seeks. Desktop
  decodes videos in Rust, with no codecs to install: H.264, HEVC, VP8, VP9
  and AV1 in MP4, MOV, WebM and Matroska files. Android and the browser use
  their own players. A video that cannot be played can be opened in another
  app from there.
- Adaptive layout: three panes on wide windows, a stacked list/chat view on
  phones and narrow windows. Light and dark follow the system.

### Protocol compatibility

- [docs/MATRIX-COMPATIBILITY.md](docs/MATRIX-COMPATIBILITY.md): Matrix spec
  features and MSCs.
- [docs/XMPP-COMPATIBILITY.md](docs/XMPP-COMPATIBILITY.md): XMPP RFCs and
  XEPs. Also published as [`anemo.doap`](anemo.doap) (XEP-0453).

Both lists are kept true to the code. A change in protocol behaviour updates
them in the same commit.

## Building

You need `rustup`, which installs the Rust version `rust-toolchain.toml`
names, a C compiler, CMake and pkg-config.
matrix-sdk bundles SQLite, and the TLS stack (aws-lc-rs) compiles C.

### Linux

```sh
# Arch:          sudo pacman -S --needed base-devel cmake pkgconf dbus fontconfig libxkbcommon libxkbcommon-x11 libxcb wayland vulkan-icd-loader alsa-lib
# Debian/Ubuntu: sudo apt install build-essential cmake pkg-config libdbus-1-dev libfontconfig-dev libxkbcommon-x11-dev libwayland-dev libvulkan1 libasound2-dev
cargo run --release
```

The binary is `target/release/anemo`. It runs on Wayland and X11 and needs
a Vulkan driver.

Wayland compositors find a window's icon through the desktop entry named
after its app id, `im.anemo.Anemo`, so without one the window shows a
generic icon. `scripts/install-linux.sh` installs the entry and icons into
`~/.local/share`; with `--bin` it also installs `anemo` into `~/.local/bin`.
X11 shows the icon the window sets either way.

### macOS

Install the Xcode Command Line Tools (`xcode-select --install`), then build
and open the app bundle. With Homebrew, run

```sh
brew install cmake pkgconf
scripts/build-macos.sh
open target/release/Anemo.app
```

The script builds for the host Mac and signs the app locally with an ad hoc
signature. For a development build, use `scripts/build-macos.sh --debug`
and open `target/debug/Anemo.app`. Launch the bundle so macOS can identify
Anemo for notifications and microphone access.

### Windows

Install the Visual Studio Build Tools (the "Desktop development with C++"
workload) and CMake, then run:

```sh
cargo run --release
```

Release builds use the GUI subsystem, so no console window opens. To
cross-check from Linux, run
`cargo xwin check --target x86_64-pc-windows-msvc -p anemo-desktop`.

### Android

You need:

- The Android SDK with an NDK (r27 or newer).
- JDK 17 or newer, and python3.
- [cargo-ndk](https://github.com/bbqsrc/cargo-ndk).
- The Rust targets:

```sh
rustup target add aarch64-linux-android x86_64-linux-android
cargo install cargo-ndk
scripts/build-android.sh            # debug APK for arm64 phones and x86_64 emulators
scripts/build-android.sh --release  # release APK, signed with your key (below)
adb install -r android/app/build/outputs/apk/debug/app-debug.apk
```

The script finds the SDK at `$ANDROID_HOME`, or `~/Android/Sdk` if that is
unset. It uses the newest NDK unless `ANDROID_NDK_HOME` is set. The debug
APK is large (about 500 MB) because it is unoptimised and keeps symbols.

To sign release builds, make a key and point `android/keystore.properties`
(gitignored) at it:

```sh
keytool -genkeypair -keystore ~/.config/anemo/anemo-release.jks \
    -storetype PKCS12 -alias anemo -keyalg RSA -keysize 4096 -validity 10000
```

```properties
storeFile=/home/you/.config/anemo/anemo-release.jks
storePassword=…
keyAlias=anemo
keyPassword=…
```

Without that file the release APK is built unsigned and will not install.
Android refuses to update an app signed with a different key, so uninstall
a debug build before installing a release one, and keep the key: a new key
means reinstalling and signing in again.

Android 13 and later ship a colour emoji font that gpui-mobile's text
renderer cannot draw. The script therefore copies a bitmap Noto Color Emoji
(about 10 MB) from the pinned gpui-mobile checkout into the APK's assets and
checks its SHA-256. Its licence (SIL OFL 1.1) is committed next to it in
`android/app/src/main/assets/fonts/`.

The Android app is a `NativeActivity` (`im.anemo.app.AnemoActivity`).
It extends gpui-mobile's `GpuiInputActivity`, which is vendored under
`android/app/src/main/java/dev/gpui/mobile/`, and adds soft-keyboard height
reporting.

Push uses the UnifiedPush connector library
(`org.unifiedpush.android:connector`), which Gradle fetches from Maven
Central. When a push arrives and Anemo is not running,
`im.anemo.app.ConnectionService` loads the Rust library and runs the
account without the UI (`crates/anemo-android/src/wake.rs`) for 30
seconds after the last push. If the app is opened meanwhile, that run stops
before the UI starts the account.

TLS trusts the certificate authorities Android lists in its trust store,
read once per process through `im.anemo.app.TrustStore`: the system's,
less any the user turned off, and those the user installed. Elsewhere
Anemo asks the platform's verifier (`rustls-platform-verifier`), which
on Android is not used: it downloads revocation lists during the
handshake, and those can be megabytes. Anemo loads the lists of the
certificates it meets after the handshake instead, once a day, and checks
against those it has (`crates/anemo-core/src/tls/revocation.rs`).

### Web

Anemo also runs in the browser, as a static page with a WebAssembly
module, on GPUI's web platform (WebGPU, or WebGL2 where the browser has no
WebGPU). Both backends run in the page: Matrix with matrix-sdk's IndexedDB
stores, XMPP over WebSocket (RFC 7395) or BOSH (XEP-0124/0206).

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version <wasm-bindgen's version in Cargo.lock> --locked
scripts/build-web.sh            # debug build in target/web
scripts/build-web.sh --release  # optimised for size
python3 -m http.server -d target/web 8000   # then open http://localhost:8000
```

The script stops with the version to install when `wasm-bindgen` does not
match `Cargo.lock`. It copies the bundled Inter fonts into `target/web/fonts`
and downloads Noto Sans Regular for fallback and Noto Sans Mono for code
from a pinned commit of the Noto project. It checks the downloads against
their SHA-256 hashes. The page loads these fonts before Anemo starts.
The browser supplies emoji and other missing characters.

`target/web` needs nothing but a static web server. Serve it over https:
browsers show notifications only to secure pages, and Matrix sign-in
services accept web apps only from https pages. Debug builds use the
`web-dev` profile, without DWARF, which would make the module gigabytes
large. `.cargo/config.toml` gives the module an 8 MiB stack: matrix-sdk's
futures overflow the default 1 MiB in debug builds, which corrupts memory
rather than failing cleanly.

The servers must answer requests from the page's origin (CORS). Matrix
homeservers and the Matrix Authentication Service do. An XMPP server needs
`Access-Control-Allow-Origin` on its BOSH endpoint, its host-meta and its
HTTP upload service; WebSocket needs none. ejabberd sends it for BOSH and
host-meta, and for uploads with `custom_headers` under `mod_http_upload`
(as in `crates/anemo-xmpp/tests/ejabberd.yml`).

The page can be installed as an app where the browser offers that
(`manifest.webmanifest`). Serve that file as `application/manifest+json` or
JSON. On an iPhone or iPad, choose **Add to Home Screen** in Safari's share
menu: only there does Safari give a web app push. An app on the Home Screen
has storage of its own, so sign in there rather than in the tab.

For push, Anemo registers a service worker (`sw.js`, next to the page) for
each account, at `push/<account>/`. Serve `sw.js` as JavaScript from the
page's own origin. The worker holds the backends without the UI
(`crates/anemo-web-wake`), a module of its own that the browser downloads
once per build (about 8 MB compressed) and keeps. It runs an account only
while no tab does: tabs and workers take turns through a web lock.

Matrix accounts push through the gateway that `index.html` names in
`<meta name="anemo-push-gateway">`: an `anemo-push` server with
`ANEMO_PUSH_HTTP` set, reachable over https, by default
`https://push.anemo.im`. Without that line, Matrix accounts have no push.
XMPP accounts use the same app server as on Android (see
[Running](#running)).

## Running

- Data lives in the platform data directory:
  - Linux: `~/.local/share/anemo`
  - macOS: `~/Library/Application Support/anemo`
  - Windows: `%APPDATA%\anemo`
  - Android: app-private storage
  - Browser: the site's IndexedDB (`anemo-files` for Anemo's own
    files, matrix-sdk's databases for Matrix). Clearing the site's data
    signs every account out. Anemo asks the browser to keep it when
    space runs short; browsers grant that to sites people use, or ask.
- Set `ANEMO_DATA_DIR` to use another directory. This is handy for a
  second profile or for testing.
- Set `RUST_LOG=info` (or `debug`) for logs on desktop. On Android, run
  `adb logcat -s anemo`. In the browser, logs go to the developer
  console.
- For Matrix, enter a full ID like `@you:matrix.org`, or a username plus a
  homeserver. The homeserver must support Simplified Sliding Sync. On a
  server that signs in through the Matrix Authentication Service, such as
  matrix.org, choose "Sign in with the browser": only the homeserver (or
  your full ID) is needed, and the server's page opens in your browser.
  In the browser it opens in a new tab ("Sign in on the server's page"),
  which hands the result back to Anemo's tab when you are done.
- For XMPP, enter a JID like `you@example.org`. Set the server field only if
  SRV records are missing, as `host` or `host:port`. In the browser, which
  can neither look up SRV records nor open TCP connections, Anemo finds
  the server's WebSocket or BOSH address in its host-meta (XEP-0156);
  enter a `wss://` or `https://` URL if the server does not publish one.
- For push on Android, install a UnifiedPush distributor, such as
  [ntfy](https://ntfy.sh), before or after signing in; Anemo uses the one
  set as default, or asks which one when there are several. Anemo sets a
  pusher on the homeserver for the endpoint the distributor gives it, through
  the Matrix gateway of the push server when it has one (ntfy does), or else
  UnifiedPush's public gateway at `matrix.gateway.unifiedpush.org`. For an
  XMPP account, it registers the endpoint with a anemo-push app server
  and enables push on the account's server, which must support XEP-0357
  (ejabberd's `mod_push`, Prosody's `mod_cloud_notify`). It uses the app
  server the account's server offers among its services if there is one, or
  else `push.anemo.im`. Group chats push only if the server lets
  streams be resumed (XEP-0198): Anemo then leaves its session there when
  it stops. With Client State Indication (XEP-0352) as well, the server
  holds back presence while Anemo is away, instead of waking the phone
  for each one. On ejabberd, that is `mod_stream_mgmt`, `mod_client_state`
  and `mod_push_keepalive` (which keeps such sessions for 72 hours);
  `resend_on_timeout: if_offline` keeps the messages of one that timed out.
  For signing in with a token on reconnects, enable ejabberd's
  `mod_auth_fast`; ejabberd 26.09 offers it over TCP only, not over
  WebSocket or BOSH.
  A distributor may change the endpoint at any time, as those whose
  endpoints expire do (Conversations and its forks, with ejabberd's
  `mod_unified_push`, renew them daily). While Anemo is closed, it then
  starts the account in the background to tell its server.

- For push in the browser, allow notifications when it asks, at the first
  click in Anemo. There is no distributor to install.

## Project layout

```
crates/
  anemo-core/     protocol-neutral model, backend bridge, storage and secrets
  anemo-matrix/   Matrix backend (matrix-sdk + matrix-sdk-ui)
  anemo-xmpp/     XMPP backend (tokio-xmpp + xmpp-parsers)
  anemo-omemo/    OMEMO encryption for the XMPP backend, legacy and OMEMO 2
  anemo-call/     voice and video calls: WebRTC, LiveKit, their sound and pictures
  anemo-audio/    playing audio and recording voice messages on the desktop
  anemo-camera/   pictures from the camera and of the screen on the desktop
  anemo-image/    decoding pictures, sized for the screen
  anemo-video/    video decoding and playback for the desktop
  anemo-ui/       GPUI views and app state; `--features demo` adds sample data
  anemo-desktop/  the `anemo` binary for Linux, macOS and Windows
  anemo-android/  the Android cdylib (android_main)
  anemo-web/      the browser build (wasm32-unknown-unknown), its index.html and service worker
  anemo-web-wake/ what the service worker runs to read a pushed message
android/            Gradle project that packages the APK
docs/               compatibility lists and screenshots
patches/            crates patched for Anemo; each has a README on why, and a
                    `.patch` with every change
scripts/            builds, checks and live tests
```

Each account's backend runs on a shared tokio runtime and talks to the UI
over channels: commands go in and events come out. GPUI never blocks on the
network. In the browser, where there are no threads, the backends run as
tasks on the page's event loop; `anemo_core::rt` and `anemo_core::fs`
give both builds the same tasks, timers and files.

Commands and events come in groups (`MessageCommand`, `RoomEvent`, …, in
`anemo-core/src/command.rs` and `event.rs`), and each backend has a module
per group in `src/commands/`. What the UI may offer for a protocol is in
`Protocol::capabilities()`: ask that rather than which protocol it is.

In `anemo-ui`, `state.rs` holds the accounts and conversations, and
`app.rs` with the modules in `app/` draws them. State that belongs to the
open conversation goes in `OpenConversation` (`app/open.rs`), which is
forgotten as a whole when another one opens.

Calls are split in two. A backend does the signalling of its protocol and
tells the UI how to connect (`CallCommand` and `CallEvent`). The UI's state
(`state/calls.rs`) then runs the call with `anemo-call`: on
[str0m](https://github.com/algesten/str0m) with Opus and VP8 on the desktop
and Android, on the browser's own WebRTC on the web, and with the
microphone, speakers, camera and screen the platform gives it as a
`CallDevice`.

### Vendored crates

`patches/NAME/` is what Cargo builds: the upstream release named in
`patches/upstream.json`, less the files Anemo does not build, with
`patches/NAME.patch` applied. `scripts/vendor.py check` tells whether that
holds, and CI runs it. To change a crate, edit its tree and run
`scripts/vendor.py diff NAME`; to move to another version, set it in
`upstream.json` and run `scripts/vendor.py apply NAME`.

### Why the GPUI versions are pinned

gpui-mobile (pinned to a git revision) depends on the official `gpui =0.3.0`.
gpui-base **1.0.0** and gpui-icons **0.11.0** are built against that exact
GPUI, so all of them are pinned with `=`. Moving any of them means moving
gpui-mobile, `gpui`, `gpui_platform`, `gpui_renderer_wgpu` (vendored in
`patches/`), gpui-base and gpui-icons together. `cargo tree -i gpui` must
show a single version.

## Development

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --target wasm32-unknown-unknown -p anemo-web -p anemo-web-wake -p anemo-ui \
  -p anemo-call -p anemo-matrix -p anemo-xmpp -p anemo-core -p anemo-omemo -- -D warnings
cargo test --workspace
# For Android (needs the NDK and cargo-ndk):
cargo ndk -t arm64-v8a -P 26 clippy -p anemo-android --profile android-dev -- -D warnings
scripts/check-android-java.py   # Java and Rust agree on the native methods
# The tests against real servers, which it starts in Podman or Docker:
scripts/test-live.sh            # or some of: matrix oauth xmpp omemo livekit
# By hand, Matrix tests against a server need one with open registration, such as a
# local Synapse with enable_registration_without_verification (and, for the
# push test's gateway on this machine, ip_range_whitelist: ["127.0.0.0/8"],
# and for following threads experimental_features: {msc4306_enabled: true}):
ANEMO_TEST_HOMESERVER=http://localhost:8008 cargo test -p anemo-matrix --test e2ee -- --ignored
# OMEMO interop tests against python-omemo (legacy OMEMO and OMEMO 2), from a
# Python with `pip install 'oldmemo[xml]' 'twomemo[xml]'`
# (see crates/anemo-omemo/tests/omemo_peer.py):
ANEMO_OMEMO_PYTHON=/path/to/venv/bin/python cargo test -p anemo-omemo --test interop -- --ignored
# Whether this computer's graphics card decodes H.264, and the same as the processor:
cargo test -p anemo-video -- --ignored graphics_card
# Regenerate docs/screenshots (renders offscreen with demo data; needs Vulkan):
cargo run -p anemo-ui --features demo --example screenshots -- docs/screenshots
```

### Live tests

`scripts/test-live.sh` runs all the tests below against throwaway servers on
loopback, and stops them afterwards. The workflow `live.yml` does so every
night. The rest of this section says what they cover, and how to set the
servers up by hand.

#### XMPP

`crates/anemo-xmpp/tests/xmpp_live.rs` runs against a real server: contact
requests, presence after a reconnect, a session pushed off by another on
its resource staying off, setting the availability and a status
message, the server holding back typing while the app is in the background,
forwarding messages and files, private group chats (invitations,
bookmarks across devices, leaving, encrypted messages and their archive),
creating and managing rooms and contacts (configuration, topic, renaming,
pictures, invitations, removing a contact), moderating a room (ranks,
removing, banning and unbanning), deleting others' messages as a
moderator, changing nicknames, private messages in a room, browsing
public rooms, blocking and reporting, the
user's picture, creating an account at sign-in, changing the password and
closing the account, reading on one device clearing the others, push through a stand-in app server
(registering, enabling, the server's push while away, notifying when woken,
and disabling),
and OMEMO, between Anemo sessions (several devices, carbons, corrections,
encrypted files, trust) and with
[slixmpp-omemo](https://github.com/Syndace/slixmpp-omemo) through
`tests/omemo_echo_bot.py`, in a chat and in a room, in OMEMO 2 and in
legacy OMEMO. slixmpp-omemo does not do Stanza Content Encryption, which
OMEMO 2 needs, so the bot builds and opens the envelopes itself. They need a local
ejabberd that lets them register throwaway users and set up rooms
(`tests/ejabberd.yml` turns on the modules they use, such as blocking and
in-band registration). With Podman, and a test CA whose `server.pem`
(certificate and key) is valid for `localhost`:

```sh
podman run -d --name anemo-ejabberd --network host \
  -v $PWD/crates/anemo-xmpp/tests/ejabberd.yml:/home/ejabberd/conf/ejabberd.yml:ro \
  -v /path/to/server.pem:/home/ejabberd/conf/server.pem:ro \
  docker.io/ejabberd/ecs:26.09
# The slixmpp tests also need `pip install slixmpp-omemo`.
SSL_CERT_FILE=/path/to/test-ca.pem ANEMO_TEST_XMPP=127.0.0.1:5222 \
  ANEMO_OMEMO_PYTHON=/path/to/venv/bin/python \
  cargo test -p anemo-xmpp --test xmpp_live -- --ignored
```

For the same tests over direct TLS, set `ANEMO_TEST_XMPP=xmpps://127.0.0.1:5223`;
over WebSocket, `wss://localhost:5443/ws`; over BOSH, `https://localhost:5443/bosh`.
The server listens on loopback only (5222 for STARTTLS, 5223 for direct TLS, 5443 for its HTTP API,
uploads, WebSocket, BOSH and host-meta, 5347 for the push test's app server, the component
`push.localhost`). With the server running, `cargo test -p anemo-xmpp --lib -- --ignored`
also reads its host-meta (XEP-0156).

#### Matrix sign-in

`crates/anemo-matrix/tests/oauth.rs` signs in with the browser against a
Synapse that delegates sign-in to the
[Matrix Authentication Service](https://github.com/element-hq/matrix-authentication-service)
(MAS). A cookie-keeping HTTP client fills in MAS's sign-in and consent
pages. The test then waits for the access token to expire, checks that
the refreshed tokens were saved, restores the session and signs out.
Another test signs in with a code, which the same client enters on MAS's
device page, then allows or declines. To set it up with Podman:

1. Run PostgreSQL for MAS, for example `postgres:17-alpine` with
   `--network host -e PGPORT=5433` and `-c listen_addresses=localhost`.
2. Write a config with `mas-cli config generate`. Bind it to loopback, set
   `http.public_base` and `http.issuer` to `http://localhost:8080/`, point
   `database.uri` at PostgreSQL, set `matrix.homeserver: localhost` and
   `matrix.endpoint` to Synapse, and set `experimental.access_token_ttl: 60`
   so the token expires during the test.
3. Give Synapse (here on port 8018) a `matrix_authentication_service`
   section with `enabled: true`, the MAS `endpoint` and the same `secret`,
   turn off `enable_registration`, and set
   `experimental_features: {msc4108_enabled: true}`, which signing in
   other devices with a QR code needs, and `public_baseurl` to Synapse's
   address, from which it makes that of the QR code's secure channel.
4. Run `mas-cli database migrate`, then `mas-cli server`, both with
   `--network host`, then
   `mas-cli manage register-user --yes -p anemo-test-password oidcuser`.

```sh
ANEMO_TEST_OAUTH_HOMESERVER=http://localhost:8018 \
  ANEMO_TEST_HOMESERVER=http://localhost:8008 \
  cargo test -p anemo-matrix --test oauth -- --ignored
```

`ANEMO_TEST_HOMESERVER` (a server without MAS) is only needed by the test
that expects a refusal there.

#### Calls

`crates/anemo-matrix/tests/calls.rs` has two accounts call each other with
made-up sound and pictures, through a [coturn](https://github.com/coturn/coturn)
relay that Synapse names (`turn_uris` and `turn_shared_secret`), and three
people meet in a room through [LiveKit](https://github.com/livekit/livekit)
with [lk-jwt-service](https://github.com/element-hq/lk-jwt-service), which
gives Matrix users their tokens. `xmpp_live.rs` does the same for two over
Jingle, where ejabberd names the relay (`mod_stun_disco`).
`crates/anemo-call/tests/livekit.rs` needs LiveKit alone. These servers take
some setting up: `scripts/test-live.sh` with `matrix`, `xmpp` or `livekit`
starts them and says where they are.

#### Cameras through PipeWire

One test of `anemo-camera` needs a PipeWire server with a camera. Where
yours has none, GStreamer's test pattern can stand in for one:

```sh
gst-launch-1.0 videotestsrc is-live=true ! video/x-raw,format=YUY2,width=640,height=480 ! \
  pipewiresink mode=provide stream-properties='props,media.class=Video/Source'
cargo test -p anemo-camera -- --ignored camera
```

#### Sharing the screen on Linux

`scripts/try-screen.py` runs a command where a desktop seems to share its
screen, with a portal and a PipeWire server of its own, for a few more tests:

```sh
scripts/try-screen.py cargo test -p anemo-camera -- --ignored screen --test-threads=1
scripts/try-screen.py cargo test -p anemo-desktop -- --ignored screen
```

## Known limitations

- **Matrix encryption:** in the browser, scanning a QR code needs a page
  served over HTTPS or from localhost. On Linux, the cameras of some newer
  laptops, made for libcamera, need PipeWire with its libcamera plugin.
- **Calls:** they have been tried with Element Web, Element X, Dino and
  Conversations, besides Anemo itself. A call goes on when the device moves
  to another network, such as from Wi-Fi to mobile data, after a few seconds
  without sound; with Dino only if the other side can still be reached the
  way it was, or by an address found since, as Dino does not start over.
  In calls between two that do not go through a media server, a shared
  screen takes the place of your camera until you stop, unless the other
  side's app can show both, as Anemo and Element's legacy calls can. How long
  a past call took is left out of the conversation where the other client
  does not say when it ended.
  - **Matrix:** where your homeserver has a media server, calls between two
    go through it as well, as in Element X, so someone whose client has only
    the older calls (`m.call.invite`) does not ring. For them, and where there
    is no media server, one-to-one chats offer legacy calls as well, which
    Element X cannot answer. People who are in a call by a sticky event alone
    (MSC4354) are seen only if your homeserver supports those.
  - **XMPP:** there are no group calls. Only people on your contact list can
    ring you, as a call tells the other side your network address.
  - **Web:** a call can be declined from its notification only while a tab
    of Anemo is open; otherwise the notification opens Anemo. Group calls
    in encrypted rooms need a browser that lets pages encrypt what they send
    (`RTCRtpScriptTransform` or `createEncodedStreams`), as current ones do.
    Browsers on phones do not let pages share the screen, so the button is
    missing there. Which sound goes out with a screen is up to the browser:
    Chromium has it, and where it cannot leave out the voices of the call,
    only that of a shared tab. Firefox and Safari have none.
  - **Desktop:** sharing the screen needs macOS 14 or later, or on Linux a
    desktop with the ScreenCast portal and PipeWire, as GNOME and KDE have.
    What plays goes out with it: all of the computer's with a whole screen,
    and only the program's with its window. On Linux a window goes out
    without sound, as the portal does not say whose it is, and on Windows it
    needs version 2004 of Windows 10 or later.
  - **Android:** a call answered on a locked phone starts with sound only.
    Pictures, and your camera, need the phone unlocked. Until Anemo may use
    the microphone, answering asks to unlock it too. A shared screen goes
    out with what other apps play from Android 10 on, where they allow it.
- **Live locations:** on Android, sharing yours goes on once you close the
  app only if you let Anemo know where you are "all the time". Otherwise,
  and in the browser, where the page has to stay open, closing it early
  leaves others with the last place, and sharing goes on when it opens
  again. On the desktop, Anemo does not know where you are.
- **Matrix:** search reaches back about three months, less in very busy
  rooms. Further back you start it for one room at a time, or let Anemo load
  the whole history of your rooms in the background, which takes data, space
  and maybe days. Of a room with more than 100,000 messages (20,000 on
  Android and in the browser) it loads the newest ones.
- **XMPP:** public rooms cannot be encrypted, as OMEMO needs to know every
  member. The notification settings of one-to-one chats are shared only
  with your other Anemo devices, as XMPP names no place for them.
  Searching public rooms reads the service's list a page at a time, as
  XMPP has no search for them, so on a service with thousands of rooms a
  search may stop short. Your stickers show only as long as your server
  keeps the uploads, and the order you put their packs in stays on this
  device. A search finds only the encrypted messages that this device has
  read, and those read before Anemo kept them for searching once they load
  again. XMPP names no place for which threads you follow and how far you
  read them, so both stay on this device. It knows the threads of the
  messages it has loaded once, the newest 10,000 of each conversation.
- **Notifications:** without a UnifiedPush distributor there is no push:
  on Android, Anemo then offers to stay connected while it is closed, which
  uses more battery; otherwise notifications come only while it runs, and
  removing it from the recent apps quits it. Of the Matrix messages from
  while the phone was off, at most the last ten of each room notify. XMPP
  pushes need a server with XEP-0357, and for group chats one that lets
  streams be resumed (XEP-0198) for long enough.
  Until its battery limits are lifted, Doze may delay messages. On Wayland,
  clicking a notification may not bring the window forward, as the
  compositor decides. A desktop without a tray, such as GNOME without an
  extension, shows no icon for Anemo while its window is closed: start
  Anemo again to open it.
- **Media:** only one audio message plays at a time. A video plays while it downloads if it is an MP4
  file with its index at the start and was sent without encryption; others
  download whole first, as they all do in the browser. (Only the whole of an
  encrypted file shows that nobody changed it.) On desktop the graphics
  card helps with H.264 videos larger than 720p, where its driver can: with
  Vulkan's video extensions on Linux and Windows, with VideoToolbox on
  macOS. The processor decodes all others (HEVC, VP9 and AV1 among them), so
  a large one of those may drop pictures on a slow computer. The picture viewer shows a picture
  of more than 128 megapixels (64 on Android and in the browser) with less
  detail when zoomed in; opening it in another app shows all of it. Desktop
  plays Opus, Vorbis, MP3, AAC (in MP4), FLAC and WAV.
  Downloaded media is kept for 14 days. On Android, saved files go to
  Downloads (on Android 8 and 9, the app's own downloads folder), as there
  is no dialog to choose where.
- **Android secrets:** the Keystore key does not leave the device. If the
  app's data is moved to another device, its accounts must sign in again.
- **Android TLS:** Anemo trusts the certificate authorities Android
  does, user-installed ones included. Whether a certificate was revoked is
  checked against the lists its issuers publish, as they were up to a day
  ago. The first connection to a server does not wait for them, so a
  revoked certificate is refused from the second one on, and a connection
  that is already open stays open. If a list cannot be loaded, the
  certificate counts as good.
- **Android composer:** Enter starts a new line, as in most phone chat
  apps; use the Send button to send.
- **Android debug builds:** wgpu's debug object labels are switched off
  (see `Cargo.toml`), because they crash the emulator's Vulkan driver.
- **Web:** while no tab is open and a passphrase locks the accounts,
  notifications say only that there is a message, not from whom or what it
  says. They come only while the browser runs, which on phones is up to the
  system. Browsers without service workers or push, and some private
  windows, notify only while a tab is open. Safari on iPhone and iPad gives
  push only to web apps on the Home Screen, where Anemo can be added.
  Unless you set a passphrase, passwords, tokens and store keys are kept
  unencrypted in the site's IndexedDB, where anyone with the browser
  profile can read them. The passphrase does not cover the addresses of
  your accounts and unsent drafts, nor does it keep out scripts running on
  the same origin while Anemo is open; serve Anemo from an origin of its
  own. Browsers let only pages served over HTTPS or from localhost record
  voice messages. XMPP works only with servers that offer WebSocket or BOSH. Files to
  send are read into memory, and saved files go to the browser's
  downloads.

## License

Anemo is licensed under the [GNU Affero General Public License v3.0 or later](LICENSE).
The vendored `GpuiInputActivity.java` and `GpuiPathPicker.java` come from
gpui-mobile, which offers AGPL-3.0-or-later among its licences. Anemo uses
them under that licence; the changes to `GpuiInputActivity.java` are listed in
the header of that file, and `GpuiPathPicker.java` is unchanged.
Icons are from [Lucide](https://lucide.dev) (ISC licence), embedded through
[gpui-icons](https://github.com/karyalabs/gpui-icons) (MIT).
All builds bundle [Inter 4.1](https://github.com/rsms/inter/releases/tag/v4.1)
([SIL Open Font License 1.1](crates/anemo-ui/assets/inter/LICENSE.txt))
for the interface. The Android app
bundles [Noto Color Emoji](https://github.com/googlefonts/noto-emoji) (SIL
Open Font License 1.1). The web build serves
[Noto Sans and Noto Sans Mono](https://github.com/notofonts) (SIL Open Font
License 1.1), with their licence, which `scripts/build-web.sh` downloads.
