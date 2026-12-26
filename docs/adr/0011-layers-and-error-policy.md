# ADR-0011: Three layers, and one error/retry policy

Status: accepted (2026-11-28)

## Layers (enforced: `dependencies_point_down_the_layers`, `declared_graph_is_acyclic`,
`declared_edges_are_all_used` in tests/architecture.rs)

| layer | modules | rule |
|---|---|---|
| 0 foundation | cli, error, hostname, log, model, profile, progress, sanitize | no knowledge of I/O systems (sanitize/hostname are pure) |
| 1 services | cache (SQLite), config (file + CLI), cover, epub, feed, http, images, kobo, nickel, scraper | each wraps one external system or format |
| 2 orchestration | kobo_ui, pipeline, run | sequence services for one feed, or the dialogs around a run; nothing depends on them but main |

`main.rs` is the composition root above all layers.

Business rules live in `policy.rs` (layer 1, deps: config + model only): `select_new_items`,
`up_to_date_output`, `compute_fingerprint`, `output_path`/file naming. They are pure
functions with direct tests; `policy_is_free_of_io` forbids rusqlite/wreq/tokio/fs/async
there. `run_feed` only fetches their inputs and acts on their results. `FeedItem` moved to
`model` so the scraper no longer depends on the feed parser.
A deeper ports-and-adapters split (traits for cache/HTTP) was considered and rejected:
there is exactly one implementation of each, and the existing httpmock/`:memory:` tests
already cover the services, so traits would be shallow pass-through layers.

## Error / retry policy (unchanged behavior, now written down)
- Per-run fatal: config errors, no URL, DB open failure → `main` returns `Err`.
- Per-feed fatal: any `AppError` from `run_feed` → logged as `host: Error: …` via
  `LogSink::eprintln`, counted as an error in the summary; other feeds continue.
- Per-item soft failures (article fetch/extract, image fetch/decode/encode, favicon,
  cover overlay) → logged via `LogSink`, item dropped or degraded; never fail the feed.
  Extraction failures are still cached (html = NULL) so they are not retried every run.
- No automatic retries anywhere; the next run is the retry. Adding retries/backoff is a
  behavior change → pending decision P06.
- `AppError::Other(String)` is used only for failures that are reported and never matched
  on (font/PNG encoding, task panics, missing data dir).

## Not applicable (recorded for completeness of the map)
- UI/design system: the CLI, and on a Kobo Nickel's own dialogs (ADR-0015). The EPUB "design system" is `epub.rs::STYLESHEET` plus the
  cover layout constants in `cover.rs` — each defined once.
- Auth/permissions: none; feedbook only performs anonymous outbound GETs and local file writes.
