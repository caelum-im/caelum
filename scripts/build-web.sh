#!/usr/bin/env bash
# Builds Conflux for the browser into target/web, ready to serve as static
# files.
#
#   scripts/build-web.sh            # debug build
#   scripts/build-web.sh --release  # release build, optimized with wasm-opt if installed
#
# Serve target/web over HTTPS, or from localhost, for example with
# `python3 -m http.server -d target/web 8000`.
#
# Needs: rustup target wasm32-unknown-unknown, and wasm-bindgen-cli at the
# version of wasm-bindgen in Cargo.lock:
#   cargo install wasm-bindgen-cli --version <that version> --locked
set -euo pipefail
cd "$(dirname "$0")/.."

profile=web-dev
cargo_flags=(--profile web-dev)
if [[ "${1:-}" == "--release" ]]; then
    profile=release
    cargo_flags=(--release)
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

cargo build -p conflux-web --target wasm32-unknown-unknown "${cargo_flags[@]}"

out=target/web
rm -rf "$out"
wasm-bindgen --target web --no-typescript --out-dir "$out" \
    "target/wasm32-unknown-unknown/$profile/conflux_web.wasm"
if [[ "$profile" == release ]] && command -v wasm-opt >/dev/null; then
    wasm-opt -O2 --enable-bulk-memory --enable-nontrapping-float-to-int \
        "$out/conflux_web_bg.wasm" -o "$out/conflux_web_bg.wasm"
fi
cp crates/conflux-web/index.html "$out/"

# GPUI's web platform draws text only in fonts the page gives it: Noto Sans
# (SIL OFL 1.1), from a pinned commit of the Noto project, kept in
# target/web-fonts between builds and checked against these hashes.
noto=https://raw.githubusercontent.com/notofonts/notofonts.github.io/0e03236297f1d4827976821753e93efc2bce365a/fonts
fonts=(
    "NotoSans/hinted/ttf/NotoSans-Regular.ttf 478c558ea716033cd60c03438f628dfa75694dcf6b5f6d505a2f05fd2b4f3823"
    "NotoSans/hinted/ttf/NotoSans-Italic.ttf 467e3f89eeca4108bb8710a2b9e0cf2281ac56d5b0609211a83776d0505eecb5"
    "NotoSans/hinted/ttf/NotoSans-Medium.ttf 635d93d1131d791f2576de90b3bb0f7cdf61929906e8420a61b5f7f8e76420bb"
    "NotoSans/hinted/ttf/NotoSans-SemiBold.ttf a4e91fd530ac2b4ef5367240144ff37d7d65d66cf76f2e9a2187b93c676f92d0"
    "NotoSans/hinted/ttf/NotoSans-Bold.ttf 1df075a380fc7cb898acf64c1f7b3b4dd780de3caa860178bf929de35817a913"
    "NotoSans/hinted/ttf/NotoSans-BoldItalic.ttf 1b602a9d6353be42c91df097a4857b69fa2696f26703d7a33b54a15d87c2622c"
    "NotoSansMono/hinted/ttf/NotoSansMono-Regular.ttf 65b5e2b2c4a1fba9ae8be1f026cb35b03dcb8886d9b2a4147054fde12f7e767d"
    "NotoSansMono/hinted/ttf/NotoSansMono-Bold.ttf a21ea0ba6ea49fda7b34ca39a504b487f1130885d36e1a4f9f4255b3ba6994bc"
)
cache=target/web-fonts
mkdir -p "$cache" "$out/fonts"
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
