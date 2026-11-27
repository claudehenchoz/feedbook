# Task pool

Status: `done` · `pending-decision` (needs owner input; deliberately not done autonomously)

| id | area | item | status | commit |
|---|---|---|---|---|
| T01 | tooling | CI on push/PR (clippy `-D warnings` + tests), reused by release; architecture rules test | done | 3da2e38 |
| T02 | build | Remove unused deps `imagequant`, `oxipng`, `bytemuck`, chrono `serde` feature | done | 0ad7979 |
| T03 | structure | Test modules last; misattached doc comments fixed (clippy `items_after_test_module`) | done | 5811791 |
| T04 | shared utils | `hostname.rs` replaces 3 host helpers + util.rs | done | acad5fc |
| T05 | observability | Typed profiling event API; layer uses `ctx.current_span()` | done | 2d873fd |
| T06 | observability | Errors / summary through `LogSink` (mirrored to log file) | done | af08452 |
| T07 | config | `config::plan_run` → `RunPlan`; `dbpath` leaves per-feed config | done | 8a9e11b |
| T08 | domain | `model.rs` (`Article`, `ProcessedImage`); declared dependency graph | done | 4461ba8 |
| T09 | data access | Cache retention constants, `prune_expired`/`prune_feed`, `store_scraped`, cover validation in cover.rs, legacy-schema test | done | 86f12d8 |
| T10 | orchestration | `run.rs` steps + `pipeline.rs` stage; main.rs 717 → ~130 lines; fingerprint golden test | done | 6ba59c2 |
| T11 | http | `Http` handle (client config + throttle); throttle race fixed | done | 3acdf7a |
| T12 | images | `ImageRef` + single key derivation; `sanitize_data_attrs` → sanitize.rs | done | 9632420 |
| T13 | docs | CLAUDE.md rewritten; stale `[TIMING]` wording | done | 3d0c8f7 |
| T14 | output | Deterministic EPUB manifest order (found by e2e diff) | done | d41c51f |
| T15 | data access | Date storage encoding private to cache.rs | done | fcf44d0 |
| T16 | resilience | Favicon fetch keeps panic isolation (found in review) | done | 757d6a3 |
| P01 | style | Adopt rustfmt? Codebase is hand-aligned; reformatting everything is an owner decision | pending-decision | — |
| P02 | behavior | `domain_title` uses the naive 2nd-to-last label: `bbc.co.uk` → "co", `127.0.0.1` → "0". Using `apex()` would fix it but changes cover titles and end-of-run report names for such feeds (cache keys are unaffected) | pending-decision | — |
| P03 | config | Feed option fields are declared 4× (Args, RawDefaults, RawFeed, ResolvedFeedConfig). serde `flatten` is incompatible with `deny_unknown_fields`; unifying needs a declarative macro or the `serde_ignored` crate — readability/dependency trade-off | pending-decision | — |
| P04 | http | Throttle is per feed; two feeds on one host can still hit it concurrently. A run-wide throttle is more polite but slows such runs | pending-decision | — |
| T17 | domain | Layer rules + acyclic/stale-edge checks; pure decision functions in run.rs; font loading deduped; ADR-0011 | done | (this round) |
| T18 | domain | `policy.rs`: business rules extracted from run.rs/epub.rs, purity enforced; `FeedItem` → model | done | (this round) |
| P05 | behavior | A template render failure skips the whole feed (`Skipped`) rather than building without a cover. Only reachable on embedded-font load failure; kept as-is | pending-decision | — |
| P06 | errors | No retries/backoff anywhere (next run is the retry). Adding them changes timing and politeness | pending-decision | — |
| P07 | delivery | Merge `refactor/entropy` into master (and push) | pending-decision | — |
