# ADR-0005: `ImageRef` is the one representation of an article image reference

Status: accepted (2026-11-28)

## Context
Image references travelled as `(String, String)` tuples whose meaning (raw entity-encoded
`src` vs. absolute decoded URL) lived only in comments, and the cache key
(`url_sha1(abs)`) was recomputed by hand in three places (download dedupe, EPUB image
collection, chapter src rewriting). `sanitize_data_attrs` — pre-Readability HTML
hygiene used only by the scraper — lived in images.rs, creating a scraper→images edge.

## Decision
`images::image_refs(html, article_url) -> Vec<ImageRef { src, url }>` with
`ImageRef::key()`. The architecture test forbids `url_sha1(` outside images.rs.
`sanitize_data_attrs` moves to sanitize.rs; scraper no longer depends on images.
Keys and on-disk data are unchanged (still SHA-1 of the absolute URL).
