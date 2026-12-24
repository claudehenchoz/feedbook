# ADR-0013: Typographic covers

## Context

The cover was a grid of tilted favicons with the feed name and date. It looked the same for every
feed and said nothing about the issue. Its canvas (2.1 MB of RGBA) was cached per feed, because
rendering the grid was expensive; only the date was drawn on each rebuild.

## Decisions

- **Five minimalist designs (Swiss, Block, Lead, Column, Poster), chosen by a hash of the feed
  URL**, so a publication keeps its look. The hash is
  written out in `cover.rs` and pinned by a test. The accent colour comes from the favicon,
  darkened to 5.5:1 against white so that it also works on grayscale screens; grey or missing
  icons fall back to a small palette.
- **Covers show the first headlines**, so they are drawn from scratch on every rebuild. Only the
  favicon, already at its printed size, is cached (at most 83 KB, in the existing `covers` table
  under an `icon|<feed url>` key). A site without a favicon is cached as a 0 × 0 icon.
- **The canvas is one palette index per pixel.** Four inks of 16 levels each, the rest of the
  palette for the icon. Drawing is storing a level, and PNG encoding handles a third of the bytes
  of RGB. Each glyph is rasterized once per size and placed on whole pixels.
- **1264 × 1680**, the native size of 7" Kobos, so type is not scaled up there.
- **Fonts are subsets, about 150 KB together** (OFL): Geist Sans for all text, covering Latin and
  Cyrillic, and Geist Serif for large type only. The serif has Latin only; Cyrillic names and
  headlines use the sans in its place. Neither has Greek, so Greek headlines are left out. ab_glyph only reads `kern` tables, so `scripts/build-cover-fonts.py` writes the
  kerning of common pairs into one. The faces are renamed because they are modified.
- **A cover that can't be drawn is left out**; the feed is no longer skipped (P05).
- Article titles are not part of the fingerprint: it stays valid, and existing EPUBs change only
  when they are rebuilt for another reason.

## Cost

Median per cover on an x86-64 desktop core, isolated from the rest of the run, nine headlines:

| | old (632 × 840) | new (1264 × 1680) |
|---|---|---|
| once per feed (icon / template) | 2.5 ms | 1.0 ms |
| every rebuild | 2.6 ms | 2.7–3.2 ms |
| cached per feed | 2.1 MB | 83 KB |
| PNG in the EPUB | 192 KB | 87–101 KB |

Four times the pixels cost about 10–25 % more per rebuild; at 948 × 1260 an earlier version of
these designs took 2.0–2.3 ms. Not measured on armv7, where drawing glyphs (floating-point work)
weighs more. If it ever matters, `SCALE` in `cover.rs` is the lever, together with `ICON_SIDE`
in `favicon.rs` (72 × `SCALE`).
