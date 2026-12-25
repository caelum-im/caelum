# matrix-sdk-common 0.21.0, patched for Caelum

Upstream: <https://github.com/matrix-org/matrix-rust-sdk> (`matrix-sdk-common`,
Apache-2.0). The workspace uses this copy through `[patch.crates-io]`.
Every change is in `patches/matrix-sdk-common.patch`, which `scripts/vendor.py` checks and
applies.

One change, marked "Caelum patch" in the source:

- `OrderTracker::map_updates` applies the linked chunk's queued updates before
  the out-of-band ones it is given. The event cache gives it removals of
  duplicated events that exist only in storage, which happens most after a
  sliding sync session expires (`M_UNKNOWN_POS`) and the server sends recent
  events again. When such a removal named a chunk whose creation was still
  queued, the tracker panicked with "The chunk is not found", and with
  `panic = "abort"` the app crashed. Upstream issue: matrix-rust-sdk#5416; the
  fix is that of the closed, unmerged matrix-rust-sdk#7393, as upstream plans
  to rework the `OrderTracker` instead.

Drop this patch once a matrix-sdk release fixes the issue.
