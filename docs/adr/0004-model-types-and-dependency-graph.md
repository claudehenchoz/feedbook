# ADR-0004: Shared data in `model`, dependency graph declared and tested

Status: accepted (2026-11-28)

## Context
cache.rs (storage) and epub.rs (output) imported `scraper::ScrapedArticle` and
`images::ProcessedImage`, so storage/output depended on producer implementations
only to name plain data. "ScrapedArticle" was also misleading: most instances are
loaded from the cache.

## Decision
- `src/model.rs` holds `Article` (renamed from ScrapedArticle) and `ProcessedImage`.
- `tests/architecture.rs::ALLOWED_DEPS` declares every allowed `crate::` edge for
  every module (main.rs, the composition root, is exempt). A new edge fails the test
  until it is consciously added. Storage and output may depend on `model`, never on
  producers.
