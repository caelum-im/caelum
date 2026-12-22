# matrix-sdk-ui 0.21.0, patched for Anemo

Upstream: <https://github.com/matrix-org/matrix-rust-sdk> (`matrix-sdk-ui`,
Apache-2.0). The workspace uses this copy through `[patch.crates-io]`.
Every change is in `patches/matrix-sdk-ui.patch`, which `scripts/vendor.py` checks and
applies.

One change to the code, marked "Anemo patch" in the source:

- The timeline reads polls by their names in the Matrix specification
  (`m.poll.start`, `m.poll.response`, `m.poll.end`), which upstream leaves out,
  as well as by the unstable ones. It turns their content into that of the
  unstable events as they come in. `PollState::is_stable` tells which kind
  started a poll, so that it can be answered in kind.

The tests in `tests/` are left out, and with them their entry in `Cargo.toml`.

Drop this patch once a matrix-sdk-ui release reads stable polls.
