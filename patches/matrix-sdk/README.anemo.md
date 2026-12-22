# matrix-sdk 0.21.0, patched for Anemo

Upstream: <https://github.com/matrix-org/matrix-rust-sdk> (`matrix-sdk`,
Apache-2.0). The workspace uses this copy through `[patch.crates-io]`.
Every change is in `patches/matrix-sdk.patch`, which `scripts/vendor.py` checks and
applies.

One change to the code, marked "Anemo patch" in the source:

- The event cache subscribes the user to a thread (MSC4306) when a reply in it
  mentions them, not when one merely notifies. In a room that notifies of
  every message, any reply does, so a thread the user stopped following was
  followed again at the next reply.

The integration tests are left out, and with them their entry in `Cargo.toml`.

Drop this patch once a matrix-sdk release tells the two apart.
