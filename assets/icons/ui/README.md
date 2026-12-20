# Interface icons

These are icons from Lucide 1.87.0 (github.com/lucide-icons/lucide, tag `1.87.0`), licensed under ISC (see `LICENSE`).
Each file is the upstream SVG with `stroke-width` changed from 2 to 1.5.
The one exception is `check-glyph.svg`, Lucide's `check` at stroke 3, drawn small inside checked checkboxes.
GPUI tints SVGs at paint time but cannot change stroke width at runtime.

Add an icon by copying it from the same tag, applying the same stroke change, and adding a matching variant to `IconName` in `crates/lycoris-assets`.
The crate's tests check that every variant has a file with its stroke width.
