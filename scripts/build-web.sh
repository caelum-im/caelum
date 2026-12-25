#!/usr/bin/env bash
# Builds an app for the browser into target/web/<app>, ready to serve as
# static files.
#
#   scripts/build-web.sh anemo            # debug build
#   scripts/build-web.sh vireo --release  # release build, optimized for size
#
# Serve the directory over HTTPS, or from localhost, for example with
# `python3 -m http.server -d target/web/anemo 8000`. Give each app an origin
# of its own: what a page keeps in the browser goes by origin.
#
# Needs: rustup target wasm32-unknown-unknown, and wasm-bindgen-cli at the
# version of wasm-bindgen in Cargo.lock:
#   cargo install wasm-bindgen-cli --version <that version> --locked
#
# wasm-opt is left out on purpose: it takes a tenth off the modules, but what
# it leaves compresses worse, and the download grows by 4 to 10%. Serve the
# modules compressed.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/app.sh

profile=web-dev
cargo_flags=(--profile web-dev)
if [[ "${1:-}" == "--release" ]]; then
    profile=web-release
    cargo_flags=(--profile web-release)
fi

wanted="$(cargo metadata --format-version 1 | python3 -c '
import json, sys
print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "wasm-bindgen"))')"
have="$(wasm-bindgen --version 2>/dev/null | awk "{print \$2}")" || true
if [[ "$have" != "$wanted" ]]; then
    echo "wasm-bindgen-cli $wanted is needed (found: ${have:-none}):" >&2
    echo "  cargo install wasm-bindgen-cli --version $wanted --locked" >&2
    exit 1
fi

cargo build -p "$app-web" -p "$app-web-wake" --target wasm32-unknown-unknown "${cargo_flags[@]}"

out=target/web/$app
rm -rf "$out"
wasm-bindgen --target web --no-typescript --out-name app --out-dir "$out" \
    "target/wasm32-unknown-unknown/$profile/${app}_web.wasm"
# What the service worker runs, as a script: Firefox has no modules there.
wasm-bindgen --target no-modules --no-typescript --out-name wake --out-dir "$out" \
    "target/wasm32-unknown-unknown/$profile/${app}_web_wake.wasm"
cp -r "apps/$app/web/icons" "$out/"
cp "apps/$app/icons/icon.svg" "$out/favicon.svg"
# The service worker keeps the module it goes with, by this name.
build="$(cat "$out/wake_bg.wasm" "$out/wake.js" | sha256sum | cut -c1-16)"
# The page is the same for every app but for these, and only Matrix needs the
# address of a push gateway.
fill=(-e "s/@BUILD@/$build/g" -e "s/@APP@/$app/g" -e "s/@NAME@/$name/g"
    -e "s/@PROTOCOL@/$protocol/g"
    -e "s/@ACCENT_LIGHT@/$accent_light/g" -e "s/@ACCENT_DARK@/$accent_dark/g")
[[ "$protocol" == Matrix ]] || fill+=(-e '/<!-- Matrix: -->/,/<!-- :Matrix -->/d')
for file in index.html manifest.webmanifest sw.js; do
    sed "${fill[@]}" "crates/caelum-web/$file" >"$out/$file"
done

# Serve the same Inter faces as the native builds.
mkdir -p "$out/fonts"
cp crates/caelum-ui/assets/inter/*.ttf "$out/fonts/"
cp crates/caelum-ui/assets/inter/LICENSE.txt "$out/fonts/Inter-OFL.txt"

# GPUI's fallback and monospace fonts (SIL OFL 1.1), pinned and cached.
noto=https://raw.githubusercontent.com/notofonts/notofonts.github.io/0e03236297f1d4827976821753e93efc2bce365a/fonts
fonts=(
    "NotoSans/hinted/ttf/NotoSans-Regular.ttf 478c558ea716033cd60c03438f628dfa75694dcf6b5f6d505a2f05fd2b4f3823"
    "NotoSansMono/hinted/ttf/NotoSansMono-Regular.ttf 65b5e2b2c4a1fba9ae8be1f026cb35b03dcb8886d9b2a4147054fde12f7e767d"
    "NotoSansMono/hinted/ttf/NotoSansMono-Bold.ttf a21ea0ba6ea49fda7b34ca39a504b487f1130885d36e1a4f9f4255b3ba6994bc"
)
cache=target/web-fonts
mkdir -p "$cache"
for entry in "${fonts[@]}"; do
    read -r path sha256 <<<"$entry"
    file="$cache/$(basename "$path")"
    if ! echo "$sha256  $file" | sha256sum --check --status 2>/dev/null; then
        curl -sSfL -o "$file" "$noto/$path"
        echo "$sha256  $file" | sha256sum --check --quiet
    fi
    cp "$file" "$out/fonts/"
done
[[ -f "$cache/LICENSE" ]] || curl -sSfL -o "$cache/LICENSE" "$noto/LICENSE"
cp "$cache/LICENSE" "$out/fonts/LICENSE"
echo "Built $out ($(du -sh "$out" | cut -f1))"
