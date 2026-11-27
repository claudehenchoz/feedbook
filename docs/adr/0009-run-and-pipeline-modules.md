# ADR-0009: Per-feed orchestration in `run.rs`, article stage in `pipeline.rs`

Status: accepted (2026-11-28)

## Context
`main.rs::run_feed` was ~350 lines mixing conditional fetch, scraping, image
download, DB writes, fingerprinting, cover caching and EPUB writing. The concurrent
stage cloned eight handles at three nesting levels so each future owned its state.
A favicon task was `tokio::spawn`ed and immediately awaited: no overlap, but it does
isolate panics from third-party HTML parsing, so it is kept (with a comment).
Synchronous span guards were held across `.await`, which misattributes time when a
task migrates between worker threads.

## Decision
- `main.rs` = composition root only (tracing setup, plan, client, fan-out over feeds, report).
- `run.rs::run_feed` reads as the list of steps; each step is a small named function
  (`fetch_feed_state`, `new_items`, `compute_fingerprint`, `load_epub_images`,
  `cover_template`, `apply_cover_date`).
- `pipeline.rs::ArticlePipeline` owns the per-feed shared state (sanitizer, image
  semaphore, seen-image set, selectors); futures borrow `&self`, so no clone ladders.
- Spans keep their names (`--report-times` rows unchanged); across-await spans use
  `.instrument()`.
- A golden-value test pins the fingerprint (computed from the pre-refactor algorithm),
  since a change would silently force every user's EPUBs to rebuild.
- `cache::Db` names the connection type so orchestration code never imports rusqlite.
