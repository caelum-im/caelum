<img src="docs/caelum.svg" width="96" alt="">

# Caelum

Two chat apps that are siblings, in one repository:

| Icon | Name | Protocol |
| --- | --- | --- |
| <img src="apps/anemo/icons/icon.svg" width="64" alt=""> | [**Anemo**](apps/anemo/README.md) | for [Matrix](https://matrix.org) |
| <img src="apps/vireo/icons/icon.svg" width="64" alt=""> | [**Vireo**](apps/vireo/README.md) | for [XMPP](https://xmpp.org) |

They look and work alike and share most of their code: the interface, calls,
media, storage and what each platform needs. Each speaks one protocol only.
Both run on Linux, macOS, Windows, Android and the web, and are written in Rust
with [GPUI](https://www.gpui.rs/), [gpui-base](https://crates.io/crates/gpui-base)
and [gpui-mobile](https://github.com/itsbalamurali/gpui-mobile).

| Anemo | Vireo |
| --- | --- |
| ![Anemo on the desktop](docs/screenshots/anemo/desktop-light.png) | ![Vireo on the desktop](docs/screenshots/vireo/desktop-light.png) |

> **Status: early MVP.** Text chat and media work in both apps, with
> end-to-end encryption. Voice and video calls are new.

## Features

What both apps do is below. Their READMEs say what each does besides:
[Anemo](apps/anemo/README.md), [Vireo](apps/vireo/README.md).

- A Discord-style layout: a rail of spaces, a sidebar of conversations in
  sections (requests, favourites, direct messages, rooms), the timeline, and
  on wide windows the members of the open group chat beside it. **Info** and
  **Members** are the two tabs of that panel.
- The pencil over the list has every way to start a conversation. A right
  click on a conversation in the list, or a long press, opens its menu: what
  of it notifies you, leaving it and, on Matrix, marking it unread and filing
  it, without opening it.
- Several accounts at once, with one conversation list per account. The
  account panel at the foot of the sidebar opens the account menu: switch or
  add accounts, and say whether you are there.
- **Settings**, behind the gear beside it, in pages: for the account, your
  profile, notifications, privacy and security, and the account itself; for
  the app on this device, light or dark, the size of everything, roomy or
  compact messages on desktop, and a color to tell your accounts apart by.
- Pictures of people, rooms and your own account where they have one, and
  initials where they do not. Each run of messages from one sender starts with
  their picture and name; the time of the others shows on hover.
- Text you write and do not send stays with its conversation, or thread, as a
  draft, also across restarts.
- **Forward** a message, its text or its file, to another conversation of the
  same account from the message's actions.
- Search the open conversation from the magnifier in its header, and tap a
  result to see it in the timeline, which loads back to it.
- An emoji picker, by group or searched by name: the smiley after a message's
  quick reactions reacts with any emoji, and the smiley beside the composer
  writes one.
- Spoilers: write `||like this||` to hide text until readers tap it.
- **Voice and video calls**, from the handset in a conversation's header,
  which asks what kind of call. Whoever calls rings on all of your devices
  until you answer or decline on one. The call shows over its conversation, or
  as a bar over the others while you read elsewhere, and can fill the window.
  Mute yourself, turn your camera on or off, share your screen or a single
  window or app with what plays there, and on a phone change between its
  cameras and turn the loudspeaker on. The devices take out echo and noise,
  and send smaller pictures where the connection is slow. A call goes on when
  you leave the Wi-Fi, and its conversation says how each one went: how long
  you talked, or that you missed it.
  - Two people's devices connect to each other where they can, through the
    server's STUN and TURN servers where they cannot, encrypted from one to
    the other.
  - On Android, a call rings over the lock screen, where you can answer, mute
    yourself and hang up without unlocking. It goes on in the background with
    a notification to hang up from, and rings while the app is closed if it
    stays connected or is woken by a push.
- Link previews: a message's first link shows the page's title, description
  and picture under it. Where loading the preview would tell someone about
  you, it waits until you tap **Preview**.
- Notifications for new messages in chats you are not looking at, with the
  sender, their picture and the start of the
  message. Clicking one opens the chat, and reading the chat, here or on
  another device, removes it. The bell in a chat's header sets what notifies
  you there: the default, every message, only mentions, or nothing.
- On the desktop, closing the window leaves the app running, so that messages
  keep arriving. An icon in the tray (on macOS, the Dock's) opens the window
  again, as does starting the app again. To quit, use the icon or **Quit** in
  the account menu. **Settings → Notifications → While the app is closed** makes
  closing the window quit instead, and starts the app, without its window,
  when you sign in to the computer.
- On Android, the app stays connected in the background while an account is
  signed in, through a foreground service with a silent "Connected"
  notification. It can stay connected after it is closed too, and after the
  phone restarts, so that messages notify without a push distributor: the app
  asks once when the phone has none, and **Settings → Notifications → While
  the app is closed** changes it.
- Push notifications on Android through
  [UnifiedPush](https://unifiedpush.org), with a distributor app such as ntfy.
  Once the app is closed, the server still tells the phone of each message
  that notifies, and the app starts in the background to fetch and decrypt it
  and show the notification. No message content passes through the push
  servers. **Settings → Notifications → While the app is closed** names
  the distributor in use.
- Push notifications in the browser, for messages that come while no tab of
  the app is open, through the browser's own push service (Web Push). A
  service worker starts the account to fetch and decrypt the message, as the
  app does on Android, and says who wrote what; clicking the notification
  opens the conversation. With a passphrase set, or where the message cannot
  be fetched in time, it says only that there is a new one. Pushes say no more
  than those on Android, encrypted. They come through `caelum-push`, a separate
  repository.
- Sessions persist. Passwords, tokens and store keys go in the OS keyring:
  Secret Service on Linux, Keychain on macOS and Credential Manager on
  Windows. On Android they are encrypted with a key held in the Android
  Keystore. In the browser they are kept in the site's storage, as other web
  clients keep theirs. Set a passphrase in **Settings → This app** to encrypt
  them there: the app then asks for it each time it opens (see Known
  limitations).
- Animated GIF, WebP, PNG (APNG) and AVIF pictures play inline while the
  window is active. The system’s reduced-motion setting keeps them still.
- Tapping a picture shows it whole over the window, downloading the original
  where the timeline had a thumbnail. It zooms with the wheel, a pinch, a
  double tap or click, or the + and − keys. When zoomed in, it moves by
  dragging. Swiping or the arrow keys step through the conversation's other
  pictures and videos. Pulling the picture up or down closes it, as do Back
  and Escape. Its bar forwards it, saves it, or opens it in another app.
- Audio messages play in the timeline, with a waveform to seek in. They go on
  while you are in another conversation: a bar at the top pauses or stops
  them, and leads back to the message. Voice messages are recorded from the
  microphone button that takes the Send button's place while nothing is typed.
  Desktop plays and records Ogg Opus itself; Android uses its own media player
  and recorder (Ogg Opus from Android 10, AAC before). The browser plays what
  it knows itself, and records Ogg Opus, or AAC where it has no Opus.
- Tapping a video plays it over the window, in the same viewer as pictures. A
  tap, Space or K pauses it, M mutes it, and a slider seeks. Desktop decodes
  videos in Rust, with no codecs to install: H.264, HEVC, VP8, VP9 and AV1 in
  MP4, MOV, WebM and Matroska files. Android and the browser use their own
  players. A video that cannot be played can be opened in another app from
  there.
- Adaptive layout: three panes on wide windows, a stacked list/chat view on
  phones and narrow windows. Light and dark follow the system.

### Protocol compatibility

- [docs/MATRIX-COMPATIBILITY.md](docs/MATRIX-COMPATIBILITY.md): the Matrix
  spec features and MSCs Anemo implements.
- [docs/XMPP-COMPATIBILITY.md](docs/XMPP-COMPATIBILITY.md): the XMPP RFCs
  and XEPs Vireo implements. Also published as
  [`vireo.doap`](apps/vireo/vireo.doap) (XEP-0453).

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
cargo run --release --bin anemo   # or: --bin vireo
```

The programs are `target/release/anemo` and `target/release/vireo`. They run
on Wayland and X11 and need a Vulkan driver.

Wayland compositors find a window's icon through the desktop entry named
after its app id (`im.caelum.Anemo` or `im.caelum.Vireo`), so without one the
window shows a generic icon. `scripts/install-linux.sh anemo` (or `vireo`)
installs the entry and icons into `~/.local/share`; with `--bin` it also
installs the program into `~/.local/bin`.
X11 shows the icon the window sets either way.

### macOS

Install the Xcode Command Line Tools (`xcode-select --install`), then build
and open the app bundle. With Homebrew, run

```sh
brew install cmake pkgconf
scripts/build-macos.sh anemo   # or: vireo
open target/release/Anemo.app
```

The script builds for the host Mac and signs the app locally with an ad hoc
signature. For a development build, use `scripts/build-macos.sh anemo --debug`
and open `target/debug/Anemo.app`. Launch the bundle so macOS can identify
the app for notifications and microphone access.

### Windows

Install the Visual Studio Build Tools (the "Desktop development with C++"
workload) and CMake, then run:

```sh
cargo run --release --bin anemo   # or: --bin vireo
```

Release builds use the GUI subsystem, so no console window opens. To
cross-check from Linux, run
`cargo xwin check --target x86_64-pc-windows-msvc -p anemo-desktop -p vireo-desktop`.

### Android

You need:

- The Android SDK with an NDK (r27 or newer).
- JDK 17 or newer, and python3.
- [cargo-ndk](https://github.com/bbqsrc/cargo-ndk).
- The Rust targets:

```sh
rustup target add aarch64-linux-android x86_64-linux-android
cargo install cargo-ndk
scripts/build-android.sh anemo            # debug APK for arm64 phones and x86_64 emulators
scripts/build-android.sh vireo --release  # release APK, signed with your key (below)
adb install -r target/apk/anemo-debug.apk
```

The script finds the SDK at `$ANDROID_HOME`, or `~/Android/Sdk` if that is
unset. It uses the newest NDK unless `ANDROID_NDK_HOME` is set. The debug
APK is large (about 500 MB) because it is unoptimised and keeps symbols.

To sign release builds, make a key and point `android/keystore.properties`
(gitignored) at it:

```sh
keytool -genkeypair -keystore ~/.config/caelum/release.jks \
    -storetype PKCS12 -alias caelum -keyalg RSA -keysize 4096 -validity 10000
```

```properties
storeFile=/home/you/.config/caelum/release.jks
storePassword=…
keyAlias=caelum
keyPassword=…
```

Both apps are signed with it. Without that file the release APK is built unsigned and will not install.
Android refuses to update an app signed with a different key, so uninstall
a debug build before installing a release one, and keep the key: a new key
means reinstalling and signing in again.

Android 13 and later ship a colour emoji font that gpui-mobile's text
renderer cannot draw. The script therefore copies a bitmap Noto Color Emoji
(about 10 MB) from the pinned gpui-mobile checkout into the APK's assets and
checks its SHA-256. Its licence (SIL OFL 1.1) is committed next to it in
`android/app/src/main/assets/fonts/`.

Both apps come from the one Gradle project, as the product flavors `anemo`
(`im.caelum.anemo`) and `vireo` (`im.caelum.vireo`), so they install side by
side. The Java code is the same in both, and finds its app's name and library
in `BuildConfig`; each has its icons, colors and what else it asks of Android
in `apps/<app>/android`.

The activity is a `NativeActivity` (`im.caelum.app.MainActivity`). It extends gpui-mobile's `GpuiInputActivity`, which is vendored under
`android/app/src/main/java/dev/gpui/mobile/`, and adds soft-keyboard height
reporting.

Push uses the UnifiedPush connector library
(`org.unifiedpush.android:connector`), which Gradle fetches from Maven
Central. When a push arrives and the app is not running,
`im.caelum.app.ConnectionService` loads the Rust library and runs the
account without the UI (`crates/caelum-android/src/wake.rs`) for 30
seconds after the last push. If the app is opened meanwhile, that run stops
before the UI starts the account.

TLS trusts the certificate authorities Android lists in its trust store,
read once per process through `im.caelum.app.TrustStore`: the system's,
less any the user turned off, and those the user installed. Elsewhere
the apps ask the platform's verifier (`rustls-platform-verifier`), which
on Android is not used: it downloads revocation lists during the
handshake, and those can be megabytes. The apps load the lists of the
certificates they meet after the handshake instead, once a day, and check
against those they have (`crates/caelum-core/src/tls/revocation.rs`).

### Web

Both apps also run in the browser, as a static page with a WebAssembly
module, on GPUI's web platform (WebGPU, or WebGL2 where the browser has no
WebGPU). The accounts run in the page: Matrix with matrix-sdk's IndexedDB
stores, XMPP over WebSocket (RFC 7395) or BOSH (XEP-0124/0206).

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version <wasm-bindgen's version in Cargo.lock> --locked
scripts/build-web.sh anemo            # debug build in target/web/anemo
scripts/build-web.sh vireo --release  # optimised for size, in target/web/vireo
python3 -m http.server -d target/web/anemo 8000   # then open http://localhost:8000
```

The script stops with the version to install when `wasm-bindgen` does not
match `Cargo.lock`. It copies the bundled Inter fonts into `fonts/`
and downloads Noto Sans Regular for fallback and Noto Sans Mono for code
from a pinned commit of the Noto project. It checks the downloads against
their SHA-256 hashes. The page loads these fonts before the app starts.
The browser supplies emoji and other missing characters.

The directory needs nothing but a static web server. Serve each app from an
origin of its own, as what a page keeps in the browser goes by origin, and
over https:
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
(as in `crates/caelum-xmpp/tests/ejabberd.yml`).

The page can be installed as an app where the browser offers that
(`manifest.webmanifest`). Serve that file as `application/manifest+json` or
JSON. On an iPhone or iPad, choose **Add to Home Screen** in Safari's share
menu: only there does Safari give a web app push. An app on the Home Screen
has storage of its own, so sign in there rather than in the tab.

For push, the page registers a service worker (`sw.js`, next to the page) for
each account, at `push/<account>/`. Serve `sw.js` as JavaScript from the
page's own origin. The worker holds the backend without the UI
(`crates/caelum-web-wake`), a module of its own that the browser downloads
once per build (about 8 MB compressed) and keeps. It runs an account only
while no tab does: tabs and workers take turns through a web lock.

Anemo pushes through the gateway that `index.html` names in
`<meta name="push-gateway">`: a `caelum-push` server with
`CAELUM_PUSH_HTTP` set, reachable over https, by default
`https://push.caelum.im`. Without that line, it has no push.
Vireo uses the same app server as on Android (see
[its README](apps/vireo/README.md)).

## Running

- Data lives in the platform data directory, here for Anemo; Vireo's is named
  `vireo`:
  - Linux: `~/.local/share/anemo`
  - macOS: `~/Library/Application Support/anemo`
  - Windows: `%APPDATA%\anemo`
  - Android: app-private storage
  - Browser: the site's IndexedDB (`anemo-files`, and matrix-sdk's databases
    beside it). Clearing the site's data signs every account out. The page
    asks the browser to keep it when space runs short; browsers grant that to
    sites people use, or ask.
- Set `ANEMO_DATA_DIR` or `VIREO_DATA_DIR` to use another directory. This is
  handy for a second profile or for testing.
- Set `RUST_LOG=info` (or `debug`) for logs on desktop. On Android, run `adb
  logcat -s anemo` (or `vireo`). In the browser, logs go to the developer
  console.
- For push on Android, install a UnifiedPush distributor, such as
  [ntfy](https://ntfy.sh), before or after signing in; the app uses the one
  set as default, or asks which one when there are several. A distributor may
  change the endpoint it gives at any time. While the app is closed, it then
  starts the account in the background to tell its server.
- What each app needs of the server is in its README.
- For push in the browser, allow notifications when it asks, at the first
  click in the app. There is no distributor to install.

## Project layout

```
apps/
  anemo/            the Matrix app: its README, icons and programs
  vireo/            the XMPP app, the same way
    desktop/        the program for Linux, macOS and Windows
    android/        the Android library, manifest and resources
    web/  web-wake/ the modules of the page and of its service worker
    icons/
crates/
  caelum-core/      which app this is, the protocol-neutral model, the backend
                    bridge, storage and secrets
  caelum-matrix/    Anemo's backend (matrix-sdk + matrix-sdk-ui)
  caelum-xmpp/      Vireo's backend (tokio-xmpp + xmpp-parsers)
  caelum-omemo/     OMEMO encryption for the XMPP backend, legacy and OMEMO 2
  caelum-call/      voice and video calls: WebRTC, LiveKit, their sound and pictures
  caelum-audio/     playing audio and recording voice messages on the desktop
  caelum-camera/    pictures from the camera and of the screen on the desktop
  caelum-image/     decoding pictures, sized for the screen
  caelum-video/     video decoding and playback for the desktop
  caelum-ui/        GPUI views and app state; `--features demo` adds sample data
  caelum-desktop/   what the programs for Linux, macOS and Windows share
  caelum-android/   what the Android libraries share (android_main)
  caelum-web/       what the pages share, with index.html and the service worker
  caelum-web-wake/  what the service workers run to read a pushed message
android/            Gradle project that packages both APKs
docs/               compatibility lists and screenshots
patches/            crates patched for the apps; each has a README on why, and a
                    `.patch` with every change
scripts/            builds, checks and live tests
```

An app's programs do two things: they say which app they are, with
`caelum_core::start_app` and the `BACKEND` of their protocol's crate, and call
into the shared code. `caelum_core::app()` then gives the shared code the app's
name, identifiers, accent and logo (`caelum-core/src/app.rs`). So neither app
links the other's protocol, which `scripts/check-split.sh` checks. Shared code
must not depend on `caelum-matrix` or `caelum-xmpp`, or name an app.

Each account's backend runs on a shared tokio runtime and talks to the UI
over channels: commands go in and events come out. GPUI never blocks on the
network. In the browser, where there are no threads, the backends run as
tasks on the page's event loop; `caelum_core::rt` and `caelum_core::fs`
give both builds the same tasks, timers and files.

Commands and events come in groups (`MessageCommand`, `RoomEvent`, …, in
`caelum-core/src/command.rs` and `event.rs`), and each backend has a module
per group in `src/commands/`. What the UI may offer for a protocol is in
`Protocol::capabilities()`: ask that rather than which protocol it is.

In `caelum-ui`, `state.rs` holds the accounts and conversations, and
`app.rs` with the modules in `app/` draws them. State that belongs to the
open conversation goes in `OpenConversation` (`app/open.rs`), which is
forgotten as a whole when another one opens.

Calls are split in two. A backend does the signalling of its protocol and
tells the UI how to connect (`CallCommand` and `CallEvent`). The UI's state
(`state/calls.rs`) then runs the call with `caelum-call`: on
[str0m](https://github.com/algesten/str0m) with Opus and VP8 on the desktop
and Android, on the browser's own WebRTC on the web, and with the
microphone, speakers, camera and screen the platform gives it as a
`CallDevice`.

### Vendored crates

`patches/NAME/` is what Cargo builds: the upstream release named in
`patches/upstream.json`, less the files we do not build, with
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
cargo clippy -p caelum-ui --features demo --all-targets -- -D warnings  # and the screenshots
cargo clippy --target wasm32-unknown-unknown -p anemo-web -p anemo-web-wake \
  -p vireo-web -p vireo-web-wake -p caelum-web -p caelum-web-wake -p caelum-ui \
  -p caelum-call -p caelum-matrix -p caelum-xmpp -p caelum-core -p caelum-omemo -- -D warnings
cargo test --workspace
# For Android (needs the NDK and cargo-ndk):
cargo ndk -t arm64-v8a -P 26 clippy -p anemo-android -p vireo-android \
  -p caelum-android --profile android-dev -- -D warnings
scripts/check-split.sh          # neither app has the other's protocol in it
scripts/check-android-java.py   # Java and Rust agree on the native methods
scripts/check-layout.py         # the interface uses the shared sizes and edges
scripts/licenses.py check       # the licenses screen lists what the apps are built from
# The tests against real servers, which it starts in Podman or Docker:
scripts/test-live.sh            # or some of: matrix oauth xmpp omemo livekit
# By hand, Matrix tests against a server need one with open registration, such as a
# local Synapse with enable_registration_without_verification (and, for the
# push test's gateway on this machine, ip_range_whitelist: ["127.0.0.0/8"],
# and for following threads experimental_features: {msc4306_enabled: true}):
CAELUM_TEST_HOMESERVER=http://localhost:8008 cargo test -p caelum-matrix --test e2ee -- --ignored
# OMEMO interop tests against python-omemo (legacy OMEMO and OMEMO 2), from a
# Python with `pip install 'oldmemo[xml]' 'twomemo[xml]'`
# (see crates/caelum-omemo/tests/omemo_peer.py):
CAELUM_OMEMO_PYTHON=/path/to/venv/bin/python cargo test -p caelum-omemo --test interop -- --ignored
# Whether this computer's graphics card decodes H.264, and the same as the processor:
cargo test -p caelum-video -- --ignored graphics_card
# Regenerate docs/screenshots (renders offscreen with demo data; needs Vulkan):
cargo run -p caelum-ui --features demo --example screenshots -- anemo docs/screenshots/anemo
cargo run -p caelum-ui --features demo --example screenshots -- vireo docs/screenshots/vireo
```

### Live tests

`scripts/test-live.sh` runs all the tests below against throwaway servers on
loopback, and stops them afterwards. The workflow `live.yml` does so every
night. The rest of this section says what they cover, and how to set the
servers up by hand.

#### XMPP

`crates/caelum-xmpp/tests/xmpp_live.rs` runs against a real server: contact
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
and OMEMO, between Vireo sessions (several devices, carbons, corrections,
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
podman run -d --name caelum-ejabberd --network host \
  -v $PWD/crates/caelum-xmpp/tests/ejabberd.yml:/home/ejabberd/conf/ejabberd.yml:ro \
  -v /path/to/server.pem:/home/ejabberd/conf/server.pem:ro \
  docker.io/ejabberd/ecs:26.09
# The slixmpp tests also need `pip install slixmpp-omemo`.
SSL_CERT_FILE=/path/to/test-ca.pem CAELUM_TEST_XMPP=127.0.0.1:5222 \
  CAELUM_OMEMO_PYTHON=/path/to/venv/bin/python \
  cargo test -p caelum-xmpp --test xmpp_live -- --ignored
```

For the same tests over direct TLS, set `CAELUM_TEST_XMPP=xmpps://127.0.0.1:5223`;
over WebSocket, `wss://localhost:5443/ws`; over BOSH, `https://localhost:5443/bosh`.
The server listens on loopback only (5222 for STARTTLS, 5223 for direct TLS, 5443 for its HTTP API,
uploads, WebSocket, BOSH and host-meta, 5347 for the push test's app server, the component
`push.localhost`). With the server running, `cargo test -p caelum-xmpp --lib -- --ignored`
also reads its host-meta (XEP-0156).

#### Matrix sign-in

`crates/caelum-matrix/tests/oauth.rs` signs in with the browser against a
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
CAELUM_TEST_OAUTH_HOMESERVER=http://localhost:8018 \
  CAELUM_TEST_HOMESERVER=http://localhost:8008 \
  cargo test -p caelum-matrix --test oauth -- --ignored
```

`CAELUM_TEST_HOMESERVER` (a server without MAS) is only needed by the test
that expects a refusal there.

#### Calls

`crates/caelum-matrix/tests/calls.rs` has two accounts call each other with
made-up sound and pictures, through a [coturn](https://github.com/coturn/coturn)
relay that Synapse names (`turn_uris` and `turn_shared_secret`), and three
people meet in a room through [LiveKit](https://github.com/livekit/livekit)
with [lk-jwt-service](https://github.com/element-hq/lk-jwt-service), which
gives Matrix users their tokens. `xmpp_live.rs` does the same for two over
Jingle, where ejabberd names the relay (`mod_stun_disco`).
`crates/caelum-call/tests/livekit.rs` needs LiveKit alone. These servers take
some setting up: `scripts/test-live.sh` with `matrix`, `xmpp` or `livekit`
starts them and says where they are.

#### Cameras through PipeWire

One test of `caelum-camera` needs a PipeWire server with a camera. Where
yours has none, GStreamer's test pattern can stand in for one:

```sh
gst-launch-1.0 videotestsrc is-live=true ! video/x-raw,format=YUY2,width=640,height=480 ! \
  pipewiresink mode=provide stream-properties='props,media.class=Video/Source'
cargo test -p caelum-camera -- --ignored camera
```

#### Sharing the screen on Linux

`scripts/try-screen.py` runs a command where a desktop seems to share its
screen, with a portal and a PipeWire server of its own, for a few more tests:

```sh
scripts/try-screen.py cargo test -p caelum-camera -- --ignored screen --test-threads=1
scripts/try-screen.py cargo test -p caelum-desktop -- --ignored screen
```

## Known limitations

Those of both apps; their READMEs have their own.

- **Calls:** Anemo's have been tried with Element Web and Element X, and
  Vireo's with Dino and Conversations, besides the apps themselves. A call
  goes on when the device moves to another network, such as from Wi-Fi to
  mobile data, after a few seconds without sound. In calls between two that do
  not go through a media server, a shared screen takes the place of your
  camera until you stop, unless the other side's app can show both, as ours
  and Element's legacy calls can. How long a past call took is left out of the
  conversation where the other client does not say when it ended.
  - **Web:** a call can be declined from its notification only while a tab of
    the app is open; otherwise the notification opens the app. Browsers on
    phones do not let pages share the screen, so the button is missing there.
    Which sound goes out with a screen is up to the browser: Chromium has it,
    and where it cannot leave out the voices of the call, only that of a
    shared tab. Firefox and Safari have none.
  - **Desktop:** sharing the screen needs macOS 14 or later, or on Linux a
    desktop with the ScreenCast portal and PipeWire, as GNOME and KDE have.
    What plays goes out with it: all of the computer's with a whole screen,
    and only the program's with its window. On Linux a window goes out without
    sound, as the portal does not say whose it is, and on Windows it needs
    version 2004 of Windows 10 or later.
  - **Android:** a call answered on a locked phone starts with sound only.
    Pictures, and your camera, need the phone unlocked. Until the app may use
    the microphone, answering asks to unlock it too. A shared screen goes out
    with what other apps play from Android 10 on, where they allow it.
- **Notifications:** without a UnifiedPush distributor there is no push: on
  Android, the app then offers to stay connected while it is closed, which
  uses more battery; otherwise notifications come only while it runs, and
  removing it from the recent apps quits it. Until its battery limits are
  lifted, Doze may delay messages. On Wayland, clicking a notification may not
  bring the window forward, as the compositor decides. A desktop without a
  tray, such as GNOME without an extension, shows no icon for the app while
  its window is closed: start the app again to open it.
- **Media:** only one audio message plays at a time. A video plays while it
  downloads if it is an MP4 file with its index at the start and was sent
  without encryption; others download whole first, as they all do in the
  browser. (Only the whole of an encrypted file shows that nobody changed it.)
  On desktop the graphics card helps with H.264 videos larger than 720p, where
  its driver can: with Vulkan's video extensions on Linux and Windows, with
  VideoToolbox on macOS. The processor decodes all others (HEVC, VP9 and AV1
  among them), so a large one of those may drop pictures on a slow computer.
  The picture viewer shows a picture of more than 128 megapixels (64 on
  Android and in the browser) with less detail when zoomed in; opening it in
  another app shows all of it. Desktop plays Opus, Vorbis, MP3, AAC (in MP4),
  FLAC and WAV. Downloaded media is kept for 14 days. On Android, saved files
  go to Downloads (on Android 8 and 9, the app's own downloads folder), as
  there is no dialog to choose where.
- **Android secrets:** the Keystore key does not leave the device. If the
  app's data is moved to another device, its accounts must sign in again.
- **Android TLS:** the app trusts the certificate authorities Android does,
  user-installed ones included. Whether a certificate was revoked is checked
  against the lists its issuers publish, as they were up to a day ago. The
  first connection to a server does not wait for them, so a revoked
  certificate is refused from the second one on, and a connection that is
  already open stays open. If a list cannot be loaded, the certificate counts
  as good.
- **Android composer:** Enter starts a new line, as in most phone chat apps;
  use the Send button to send.
- **Android debug builds:** wgpu's debug object labels are switched off (see
  `Cargo.toml`), because they crash the emulator's Vulkan driver.
- **Web:** while no tab is open and a passphrase locks the accounts,
  notifications say only that there is a message, not from whom or what it
  says. They come only while the browser runs, which on phones is up to the
  system. Browsers without service workers or push, and some private windows,
  notify only while a tab is open. Safari on iPhone and iPad gives push only
  to web apps on the Home Screen, where the app can be added. Unless you set a
  passphrase, passwords, tokens and store keys are kept unencrypted in the
  site's IndexedDB, where anyone with the browser profile can read them. The
  passphrase does not cover the addresses of your accounts and unsent drafts,
  nor does it keep out scripts running on the same origin while the app is
  open; serve the app from an origin of its own. Browsers let only pages
  served over HTTPS or from localhost record voice messages. Files to send are
  read into memory, and saved files go to the browser's downloads.

## License

Anemo, Vireo and the components they share in this repository are licensed under
the [GNU Affero General Public License v3.0 or later](LICENSE), with an
additional permission under its section 7, the
[App Store Distribution Exception](LICENSE-EXCEPTION.md), which allows
distributing the apps through app stores. Contributions come under the same
terms: see [CONTRIBUTING.md](CONTRIBUTING.md). The exception does not change the
licences of the third-party material below.

"About" in each app, in the settings and on the sign-in page, shows these
and the licences of everything the app is built from. They are collected in
`apps/<app>/licenses.json`: run `scripts/licenses.py` after changing
dependencies. Android libraries, bundled fonts and other things Cargo does not
know of are listed in that script by hand.

gpui-mobile offers Apache-2.0 among its licences, and we use it under
[that one](android/app/src/main/java/dev/gpui/mobile/LICENSE-APACHE):
the crate in `patches/gpui-mobile`, whose changes its `README.caelum.md` lists,
and the vendored `GpuiInputActivity.java`, `GpuiPathPicker.java` and
`GpuiClipboard.java`. The changes to `GpuiInputActivity.java` are described in
the header of that file; the other two are unchanged.
Icons are from [Lucide](https://lucide.dev) (ISC licence), embedded through
[gpui-icons](https://github.com/karyalabs/gpui-icons) (MIT).
All builds bundle [Inter 4.1](https://github.com/rsms/inter/releases/tag/v4.1)
([SIL Open Font License 1.1](crates/caelum-ui/assets/inter/LICENSE.txt))
for the interface. The Android apps
bundle [Noto Color Emoji](https://github.com/googlefonts/noto-emoji) (SIL
Open Font License 1.1). The web build serves
[Noto Sans and Noto Sans Mono](https://github.com/notofonts) (SIL Open Font
License 1.1), with their licence, which `scripts/build-web.sh` downloads.
