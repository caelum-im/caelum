# ndk-context 0.1.1, patched for Caelum

Upstream: <https://github.com/rust-windowing/android-ndk-rs> (`ndk-context`,
MIT OR Apache-2.0). The workspace uses this copy through `[patch.crates-io]`.
Every change is in `patches/ndk-context.patch`, which `scripts/vendor.py` checks and
applies.

The patch makes two changes. The context sits behind a lock instead of a
`static mut`. Setting it again replaces it instead of panicking. Caelum
needs both because a push can wake it with no activity: then it sets the
Application context itself, for crates such as hickory-resolver that read the
system's DNS servers through it. When the activity starts later in the same
process, android-activity sets the context again, which upstream rejects.
Both point to the same Application.

Drop this patch when upstream allows setting the context again, or when
nothing on the wake path uses it.
