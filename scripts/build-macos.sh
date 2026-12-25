#!/usr/bin/env bash
# Build a native, ad-hoc signed app for local use.
#
#   scripts/build-macos.sh anemo|vireo [--debug]
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/app.sh

if [[ $(uname -s) != Darwin ]]; then
    echo "Building $name.app requires macOS." >&2
    exit 1
fi

target="${CARGO_TARGET_DIR:-target}"
case "${1:-}" in
    "") profile=release; out="$target/release" ;;
    --debug) profile=dev; out="$target/debug" ;;
    *) echo "Usage: $0 anemo|vireo [--debug]" >&2; exit 1 ;;
esac
src=apps/$app
cargo build --locked -p "$app-desktop" --profile "$profile" --target-dir "$target"
package=$(cargo pkgid --locked -p "$app-desktop")
version=${package##*#}

contents="$out/$name.app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources"
install -m 755 "$out/$app" "$contents/MacOS/$app"
sed "s/@VERSION@/$version/g" "$src/desktop/Info.plist" > "$contents/Info.plist"
plutil -lint "$contents/Info.plist"

# Reuse the desktop artwork at native 1x and Retina resolutions.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
icons="$tmp/$name.iconset"
mkdir "$icons"
for size in 16 32 128 256 512; do
    cp "$src/icons/icon-$size.png" "$icons/icon_${size}x${size}.png"
    if (( size < 512 )); then
        cp "$src/icons/icon-$((2 * size)).png" "$icons/icon_${size}x${size}@2x.png"
    fi
done
iconutil -c icns "$icons" -o "$contents/Resources/$name.icns"
codesign --force --sign - "$out/$name.app"
codesign --verify --strict "$out/$name.app"
echo "Built $out/$name.app"
