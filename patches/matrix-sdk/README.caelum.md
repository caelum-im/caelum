# matrix-sdk 0.21.0, patched for Caelum

Upstream: <https://github.com/matrix-org/matrix-rust-sdk> (`matrix-sdk`,
Apache-2.0). The workspace uses this copy through `[patch.crates-io]`.
Every change is in `patches/matrix-sdk.patch`, which `scripts/vendor.py` checks and
applies.

The changes to the code, marked "Caelum patch" in the source:

- The event cache subscribes the user to a thread (MSC4306) when a reply in it
  mentions them, not when one merely notifies. In a room that notifies of
  every message, any reply does, so a thread the user stopped following was
  followed again at the next reply.
- A poll by its name in the specification (`m.poll.start`) can be a room's
  latest event, as one by its unstable name can.
- In the browser, `Encryption::room_key_export` and `import_room_key_export`
  write and read what `export_room_keys` and `import_room_keys` do with files
  elsewhere, which upstream leaves out there.

The integration tests are left out, and with them their entry in `Cargo.toml`.

Drop this patch once a matrix-sdk release does all of it.
