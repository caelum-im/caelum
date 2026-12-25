#!/usr/bin/env bash
# Installs an app's desktop entry and icon for the current user, so Wayland
# compositors, which find a window's icon through the desktop entry named
# after its app id, and X11 docks and task bars show the app's icon.
#
#   scripts/install-linux.sh anemo          the entry and icons only
#   scripts/install-linux.sh vireo --bin    also builds the program and installs
#                                           it into ~/.local/bin, where the
#                                           entry runs it
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
source "$root/scripts/app.sh"
src="$root/apps/$app"
data="${XDG_DATA_HOME:-$HOME/.local/share}"

if [[ "${1:-}" == "--bin" ]]; then
    cargo install --locked --path "$src/desktop" --root "$HOME/.local"
fi

install -Dm644 "$src/desktop/$id.desktop" "$data/applications/$id.desktop"
install -Dm644 "$src/icons/icon.svg" "$data/icons/hicolor/scalable/apps/$id.svg"
for size in 16 32 48 64 128 256 512; do
    install -Dm644 "$src/icons/icon-$size.png" \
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
