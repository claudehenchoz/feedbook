# Architecture map (baseline, 2026-11-28, commit 9ef65b1)

## Business
feedbook turns RSS/Atom feeds into EPUB/KEPUB files for e-readers (desktop, Kobo, Kindle).
One run = for each configured feed: conditional-GET the feed, scrape new articles
(Readability or CSS selectors), sanitize to XHTML, download/resize images, cache
everything in SQLite, then (unless nothing changed) build an EPUB with a generated cover.

## External contracts (must be preserved)
- CLI flags (`cli.rs`), TOML config schema with `deny_unknown_fields` (`config.rs`).
- SQLite schema in the user's data dir (tables `articles`, `images`, `covers`,
  `epub_fingerprints`, `feed_headers`) — existing caches must keep working.
- Output file naming (`slug.epub` / `slug.kepub.epub`), EPUB structure, stdout line format
  `host: message`, `feedbook.log` next to the binary, `--report-times` / `--trace` output.
- Fingerprint algorithm (changing it only forces one rebuild, but keep stable).
- Device install kits under `install/` and the release workflow.

## Modules (baseline)
| module | lines | responsibility | issues |
|---|---|---|---|
| main.rs | 717 | entrypoint + **everything orchestration**: tracing setup, config→feed list, concurrency detection, db-path resolution, 350-line `run_feed`, fingerprint, cover orchestration, run report | god module; triple-nested clone ladders; run-level config resolved here instead of config.rs |
| config.rs | 298 | TOML structs + CLI/feed/defaults merge | `dbpath` carried per-feed though it is run-level; concurrency/log/report_times resolution leaks to main |
| cli.rs | 61 | clap Args | ok |
| feed.rs | 250 | conditional GET + feed-rs parse | ok; "Feed" default title duplicated in main |
| scraper.rs | 234 | fetch article HTML, readability/selectors, sanitize | depends on images.rs for `sanitize_data_attrs` (HTML hygiene, not images) |
| sanitize.rs | 568 | ammonia policy + XHTML fixups | ok |
| images.rs | 532 | img-src extraction/rewrite/strip (HTML) + download/decode/resize/encode | two concerns; `url_sha1(abs)` keying recomputed in main ×2 and epub |
| cache.rs | 602 | SQLite schema + CRUD + pruning | depends on scraper/images types; TTL literal ×3; hard-codes cover dims 632×840 (owned by cover.rs); pruning split oddly (global TTL deletes run per feed) |
| cover.rs | 635 | favicon discovery + cover rendering | tests in middle of file, doc comments attached to wrong items; owns `reduce_to_apex` host helper |
| epub.rs | 398 | chapter XHTML, kobo spans, rbook write | ok-ish |
| throttle.rs | 120 | per-host min gap | check-then-set race lets concurrent requests to one host skip the gap |
| log.rs | 40 | user-facing line sink (stdout + optional file) | errors bypass it via `eprintln!` (not mirrored to log file) |
| profile.rs | 239 | tracing layer for `--report-times` | stringly-typed event contract (`kind = "cpu_time"` …) spread over 5 producer modules; cpu-timing boilerplate ×6 |
| util.rs | 14 | `extract_domain_title` | its tests live in cover.rs; three separate host-parsing helpers (main `feed_log_prefix`, util, cover `reduce_to_apex`) |

## Dependency graph (baseline)
main → everything. cache → scraper, images. epub → scraper, images. scraper → feed, images, sanitize, throttle, log.
images → throttle, log. No cycles, but storage (cache) and output (epub) depend on producer modules for plain data types.

## State ownership
- SQLite `Connection` per feed (main task, `!Send`); one extra connection at startup for image pruning.
- `HostTimes` (Arc<Mutex<HashMap>>) created per feed — throttle is per-feed, not global.
- `seen_sha1s` (Arc<Mutex<HashSet>>) per feed to dedupe image downloads.
- Profile state global via tracing subscriber.

## Competing tech choices
- HTML handling: regex (images.rs, sanitize.rs fixups), dom_query (scraper selectors, favicon), ammonia, dom_smoothie. Regex over sanitized
  (ammonia-normalised) output is intentional and cheap; kept.
- Image: `image` crate for decode/resize; `png` crate directly for cover encode; imagequant/oxipng/bytemuck in Cargo.toml — check usage.

## Tests/build/tooling
- `cargo test` only in the tag-triggered release workflow; no CI on push/PR; no clippy/fmt gate.
- Code style is hand-aligned (not rustfmt).

## Areas with no entropy found (baseline scan)
- **UI / design system:** CLI with line-oriented output (`host: message`). EPUB styling lives once in
  `epub.rs::STYLESHEET` (+ the cover-page inline style next to it); cover geometry constants once in cover.rs.
- **Auth / permissions:** none — anonymous outbound HTTP GETs, local file writes. Nothing to unify.
- **Errors / retries:** single `AppError` (thiserror). Policy was implicit but consistent; no retries.
  Duplicate found: embedded-font loading ×2 in cover.rs (fixed). Policy written down in ADR-0011.
- **Tests / build / tooling:** unit tests per module (httpmock for HTTP, `:memory:` SQLite); no integration
  harness for the binary → an e2e fixture comparison against the master binary was used during the refactor
  (scripted outside the repo; see PROGRESS.md). Release workflow builds 5 targets via `cross`.

## End state (2026-11-28) — see CLAUDE.md and ADR-0011 for the layered module map.
