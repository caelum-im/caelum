#!/usr/bin/env bash
# Build a native, ad-hoc signed app for local use.
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ $(uname -s) != Darwin ]]; then
    echo "Building Anemo.app requires macOS." >&2
    exit 1
fi

target="${CARGO_TARGET_DIR:-target}"
case "${1:-}" in
    "") profile=release; out="$target/release" ;;
    --debug) profile=dev; out="$target/debug" ;;
    *) echo "Usage: $0 [--debug]" >&2; exit 1 ;;
esac
src=crates/anemo-desktop
cargo build --locked -p anemo-desktop --profile "$profile" --target-dir "$target"
package=$(cargo pkgid --locked -p anemo-desktop)
version=${package##*#}

contents="$out/Anemo.app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources"
install -m 755 "$out/anemo" "$contents/MacOS/anemo"
sed "s/@VERSION@/$version/g" "$src/macos/Info.plist" > "$contents/Info.plist"
plutil -lint "$contents/Info.plist"

# Reuse the desktop artwork at native 1x and Retina resolutions.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
icons="$tmp/Anemo.iconset"
mkdir "$icons"
for size in 16 32 128 256 512; do
    cp "$src/linux/icons/im.anemo.Anemo-$size.png" "$icons/icon_${size}x${size}.png"
    if (( size < 512 )); then
        cp "$src/linux/icons/im.anemo.Anemo-$((2 * size)).png" "$icons/icon_${size}x${size}@2x.png"
    fi
done
iconutil -c icns "$icons" -o "$contents/Resources/Anemo.icns"
codesign --force --sign - "$out/Anemo.app"
codesign --verify --strict "$out/Anemo.app"
echo "Built $out/Anemo.app"
