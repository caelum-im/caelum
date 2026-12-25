#!/usr/bin/env bash
# Checks that neither app has the other's protocol in it, on any platform:
# the shared crates must not depend on caelum-matrix or caelum-xmpp.
set -euo pipefail
cd "$(dirname "$0")/.."

failed=0
check() {
    local package=$1 target=$2
    shift 2
    local tree crate
    tree="$(cargo tree --locked --prefix none -e normal -p "$package" --target "$target")"
    for crate in "$@"; do
        if grep -q "^$crate v" <<<"$tree"; then
            echo "$package has $crate in it on $target" >&2
            failed=1
        fi
    done
}
for target in "desktop x86_64-unknown-linux-gnu" "android aarch64-linux-android" \
    "web wasm32-unknown-unknown" "web-wake wasm32-unknown-unknown"; do
    read -r part triple <<<"$target"
    check "anemo-$part" "$triple" caelum-xmpp caelum-omemo tokio-xmpp
    check "vireo-$part" "$triple" caelum-matrix matrix-sdk matrix-sdk-crypto
done
[[ $failed == 0 ]] && echo "each app has only its own protocol in it"
exit $failed
