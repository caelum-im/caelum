#!/usr/bin/env bash
# Installs Anemo's desktop entry and icon for the current user, so Wayland
# compositors, which find a window's icon through the desktop entry named
# after its app id, and X11 docks and task bars show the Anemo icon.
#
#   scripts/install-linux.sh          the entry and icons only
#   scripts/install-linux.sh --bin    also builds and installs `anemo` into
#                                     ~/.local/bin, which the entry runs
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
src="$root/crates/anemo-desktop/linux"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
id=im.anemo.Anemo

if [[ "${1:-}" == "--bin" ]]; then
    cargo install --locked --path "$root/crates/anemo-desktop" --root "$HOME/.local"
fi

install -Dm644 "$src/$id.desktop" "$data/applications/$id.desktop"
install -Dm644 "$src/icons/$id.svg" "$data/icons/hicolor/scalable/apps/$id.svg"
for size in 16 32 48 64 128 256 512; do
    install -Dm644 "$src/icons/$id-$size.png" \
        "$data/icons/hicolor/${size}x${size}/apps/$id.png"
done

# Desktops that cache icons and entries pick the new ones up sooner.
touch "$data/icons/hicolor"
command -v gtk-update-icon-cache >/dev/null \
    && gtk-update-icon-cache -qtf "$data/icons/hicolor" 2>/dev/null || true
command -v update-desktop-database >/dev/null \
    && update-desktop-database -q "$data/applications" || true
for kbuild in kbuildsycoca6 kbuildsycoca5; do
    command -v "$kbuild" >/dev/null && { "$kbuild" >/dev/null 2>&1 || true; break; }
done

echo "installed $id into $data"
