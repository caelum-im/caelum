# gpui_renderer_wgpu 0.3.0, patched for Caelum

Upstream: <https://crates.io/crates/gpui_renderer_wgpu> (Apache-2.0). The workspace
uses this copy through `[patch.crates-io]`; it must stay at the version the
other GPUI crates pin.
Every change is in `patches/gpui_renderer_wgpu.patch`, which `scripts/vendor.py` checks and
applies.

The patch lets an emoji font be a font fallback. `load_family` skips every
face without a glyph for `m`, so that the editor can measure with it, and the
fallback chain loads its families through the same function. Emoji fonts have
no `m`, so "Noto Color Emoji" never joined the chain. Text then fell back to
cosmic-text's list, which tries DejaVu Sans first: it draws the common smileys
as black outlines. The check now applies only to the primary font
(`cosmic_text_system.rs`, the `primary` argument of `load_family`).

Drop this patch when upstream skips the check for fallbacks.

A second patch shows emoji as emoji. A grapheme that asks for emoji
presentation (U+FE0F, a keycap, or a character that is an emoji by default)
goes to the first fallback with color glyphs that has it, even when the primary
font has a plain glyph for it. Inter draws ❤ (U+2764), so ❤️ was a black heart
(`compute_run_spans_with_emoji` and `wants_emoji_presentation` in
`cosmic_text_system.rs`). Text-style hearts without U+FE0F stay text.
