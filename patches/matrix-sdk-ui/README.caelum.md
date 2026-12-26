# matrix-sdk-ui 0.21.0, patched for Caelum

Upstream: <https://github.com/matrix-org/matrix-rust-sdk> (`matrix-sdk-ui`,
Apache-2.0). The workspace uses this copy through `[patch.crates-io]`.
Every change is in `patches/matrix-sdk-ui.patch`, which `scripts/vendor.py` checks and
applies.

Three changes to the code, marked "Caelum patch" in the source:

- The timeline reads polls by their names in the Matrix specification
  (`m.poll.start`, `m.poll.response`, `m.poll.end`), which upstream leaves out,
  as well as by the unstable ones. It turns their content into that of the
  unstable events as they come in. `PollState::is_stable` tells which kind
  started a poll, so that it can be answered in kind.
- In the browser, the date dividers ask for the time zone once a minute rather
  than for every item on every change, which held the page up for most of a
  second in a timeline of a few thousand items.
- `SpaceService`'s filters include the joined spaces below the first two
  levels, which upstream leaves out, so that these can be opened too.

The tests in `tests/` are left out, and with them their entry in `Cargo.toml`.

Drop this patch once a matrix-sdk-ui release reads stable polls, keeps the
time zone and lists spaces at every level.
