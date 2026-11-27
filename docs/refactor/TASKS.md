# Task pool

Status: `todo` · `doing` · `done` · `pending-decision` (needs product/owner input; not done autonomously)

| id | area | item | value | status |
|---|---|---|---|---|
| T01 | tooling | CI workflow on push/PR: `cargo test` + `cargo clippy -D warnings` (+ anti-regression checks) | high | todo |
| T02 | build | Remove unused deps `imagequant`, `oxipng`, `bytemuck`; unused `chrono/serde` feature | high | todo |
| T03 | structure | Test modules mid-file + doc comments attached to wrong items (cover, scraper, images, epub, config) → clippy `items_after_test_module` | med | todo |
| T04 | shared utils | One host/domain helper module: `feed_log_prefix` (main), `extract_domain_title` (util), `reduce_to_apex` (cover) | med | todo |
| T05 | observability | Typed profiling events (single source for `kind` strings, cpu-timing helper ×6) | med | todo |
| T06 | observability | Errors/warnings routed through LogSink (mirrored to log file) instead of raw `eprintln!` | med | todo |
| T07 | config | Run-level resolution (feed selection, db path, concurrency, log, report_times) moves from main to config; `dbpath` leaves per-feed config | high | todo |
| T08 | domain | Plain data types (`Article`, `CachedImage`) in a model module so cache/epub stop depending on scraper/images | med | todo |
| T09 | data access | Cache: constants for TTL/cap; one startup `prune_expired`; cover dims check owned by cover, not cache | med | todo |
| T10 | orchestration | Split `run_feed` (350 lines) into steps; pipeline context struct removes clone ladders | high | todo |
| T11 | http | One `Http` handle (client + host throttle); fix throttle check-then-set race | med | todo |
| T12 | images | Image refs keyed in one place (`extract_image_refs` → raw/abs/key); `sanitize_data_attrs` moves to sanitize | med | todo |
| T13 | docs | CLAUDE.md is stale (reqwest/epub-builder/ZipLibrary); update architecture docs | med | todo |
| P01 | style | Adopt rustfmt? Codebase is hand-aligned; reformatting everything is a style decision for the owner | — | pending-decision |
| P02 | behavior | `extract_domain_title("bbc.co.uk")` → "co" (naive 2nd label) while `reduce_to_apex` knows multi-part TLDs. Fixing changes cover title + report names for such feeds | — | pending-decision |
| P03 | config | Feed option fields are declared 4× (Args, RawDefaults, RawFeed, ResolvedFeedConfig). serde `flatten` is incompatible with `deny_unknown_fields`; a macro or `serde_ignored` would unify them — trade-off for owner | — | pending-decision |
