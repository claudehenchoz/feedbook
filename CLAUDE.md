# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Commands

```bash
cargo build [--release]
cargo run -- --url <feed-url> [--limit <n>]   # or just `cargo run` with a feedbook.toml
cargo test                                    # unit tests + tests/architecture.rs rules
cargo test <name_substring>                   # single test, e.g. `cargo test fingerprint`
cargo test --test architecture                # only the architecture rules
cargo clippy --all-targets -- -D warnings     # must be clean (CI gate)
CROSS_CONTAINER_ENGINE=podman cross test --target armv7-unknown-linux-musleabihf   # Kobo/Kindle ABI, under qemu
CONCURRENCY="4 4 2" scripts/bench-kobo.sh <label>   # cold/unchanged/warm timings, armv7 under qemu, 1 CPU (ADR-0012)
```

On this Windows machine bindgen needs `LIBCLANG_PATH="C:/Program Files/LLVM/bin"`
(the ESP toolchain's libclang is the wrong architecture).

To try the Kobo UI, use <https://github.com/claudehenchoz/kobo-emu> (its AGENTS.md explains it): install
`nickelmenu` and `nickeldbus`, push `install/kobo/.adds` and the armv7 binary, tap through NickelMenu.

CI (`.github/workflows/ci.yml`) runs clippy `-D warnings` + `cargo test`, and `cross test` for
armv7 musl, on every push/PR; the release workflow reuses it. MSRV is `rust-version` in Cargo.toml.
Tests make no real network calls (HTTP via `httpmock` local servers). A `v*` tag triggers
`release.yml`, which cross-builds armv7/aarch64/x86_64 musl, builds Windows and macOS, and packages the device
install kits from `install/` (`README.kobo.md`, `README.kindle.md`). The cover fonts are embedded
from `assets/` via `include_bytes!`; `scripts/build-cover-fonts.py` rebuilds them.

armv7 musl builds with `--cfg libc_unstable_musl_v1_2` (`.cargo/config.toml`) so `libc::time_t`
is 64-bit like the real musl ABI; btls (wreq's TLS backend) fails to compile otherwise. There are
no vendored crate patches — don't add one for this class of issue.
CI and release install cross from a pinned git rev: the 0.2.5 release's images have musl 1.1
headers (32-bit `time_t`) and fail the same way.

## Architecture

```
main.rs   composition root: tracing setup → config::plan_run → Http::build_client
          → cache::prune_expired → run::run_feed per feed (buffer_unordered) → report
          with --kobo-ui (install/kobo/.adds/feedbook/run.sh): the same inside kobo_ui's dialogs
run.rs    per feed: conditional GET (etag/last-modified) → new items → pipeline
          → cache::store_scraped → load_articles (limit) → fingerprint skip check
          → embedded images → cover (cached icon + headlines + date) → EPUB
          → clear Kobo cover thumbnails, on disk and in Nickel
pipeline  ArticlePipeline: scrape each item, then that article's images, bounded concurrency
```

| module | owns |
|---|---|
| `config.rs` | TOML schema (external contract, `deny_unknown_fields`), CLI > feed > defaults precedence, `RunPlan` (feeds, db path, concurrency, log/report flags) |
| `cli.rs` | clap `Args` (external contract) |
| `feed.rs` | feed fetch + feed-rs parse → `FeedData` / `FeedItem` |
| `scraper.rs` | article HTML → Readability or CSS selectors → sanitized XHTML `Article` |
| `sanitize.rs` | ammonia policy, XHTML fixups, pre-Readability `data-*` hygiene |
| `images.rs` | `ImageRef` (img refs in XHTML, `key()` = SHA-1 of absolute URL), download/resize/encode, size limits, integer downscale |
| `cache.rs` | **all** SQL: schema/migrations, retention (`TTL_SECS`, `MAX_ARTICLES_PER_FEED`), typed reads/writes. `Db` is `!Send` — keep it on the task that opened it |
| `cover.rs` | cover design: five layouts picked by feed URL, text setting, indexed canvas, PNG (ADR-0013) |
| `favicon.rs` | favicon discovery, preparing the icon at its printed size |
| `epub.rs` | chapter XHTML, Kobo spans, rbook write |
| `kobo.rs` | on a Kobo: deletes the firmware's cached cover thumbnails of a rewritten book (ADR-0014), writes the per-feed NickelMenu entries |
| `kobo_ui.rs` | `--kobo-ui`: progress and result dialogs, single-instance lock, waiting for Wi-Fi (ADR-0015) |
| `nickel.rs` | NickelDBus (`qndb`): dialogs, toasts, library rescan, Wi-Fi; SIGHUP to drop Nickel's in-memory covers (ADR-0014) |
| `progress.rs` | live status of each feed; written by `run`/`pipeline`, read by `kobo_ui` |
| `http.rs` | client configuration, per-host page throttle (`get_throttled`), per-host capped image downloads (`download_capped`) |
| `policy.rs` | business rules, no I/O: which items to scrape, rebuild decision, fingerprint, output naming |
| `model.rs` | plain data shared by stages: `FeedItem`, `Article`, `ProcessedImage`, `CoverIcon` |
| `log.rs` | user-facing lines (`LogSink`, stdout/stderr + optional `feedbook.log`) |
| `profile.rs` | `--report-times` tracing layer and its typed event API (`cpu_timed`, `record_*`) |
| `hostname.rs` | URL → host / apex / display title |
| `error.rs` | `AppError` |

### Rules (enforced by `tests/architecture.rs`; rationale in `docs/adr/`)

- Every `crate::` edge must be declared in `ALLOWED_DEPS`; storage/output depend on `model`, never on producers.
- SQL/rusqlite only in `cache.rs`; host parsing only in `hostname.rs`; image keys only via `ImageRef::key`.
- Profiling events only via `profile.rs`; console output only via `LogSink` (main banner and profile table excepted).
- No grab-bag modules (`util`, `helpers`, …); no unused dependencies; test modules last in a file (clippy).

### Contracts to preserve

CLI flags, TOML keys, SQLite schema (existing caches must open — see `open_db_migrates_legacy_schema`),
output filenames, `host: message` log lines, fingerprint value (`fingerprint_value_is_stable`), a feed's cover design (`design_choice_is_stable`),
`--report-times` span names.

### Key data flow detail

`--limit` is applied **twice**: once after fetching the feed (to avoid scraping more articles than needed), and once in `load_articles` (SQL `LIMIT`). The limit applies to the final EPUB, but articles already in the cache from prior unlimited runs are still available.

Refactor history, task pool and pending decisions: `docs/refactor/`.
