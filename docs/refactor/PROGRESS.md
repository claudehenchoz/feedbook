# Refactor progress (branch `refactor/entropy`, worktree `../feedbook-refactor`)

Started 2026-11-28 from master `9ef65b1`. Baseline: 119 tests, 25 clippy warnings, no CI on push.
Now: 142 unit tests + 12 architecture rules (incl. layering and acyclicity), clippy clean under `-D warnings`, CI gate on push/PR.

## Method per round
scan → pick entropy → read all callers → choose lowest total complexity → migrate all callers →
delete replaced code → `clippy -D warnings` + `cargo test` → anti-regression rule → ADR → commit.

## Verification beyond unit tests
- **Independent reviews** (fresh agents, read-only, given the diff not my conclusions):
  - `master..8a9e11b`: no material regressions. Low-severity notes accepted: CPU time now also
    recorded for failed image decodes; `NoUrl` no longer truncates an existing log file; DB path
    resolved even with zero feeds (errors only if the OS has no data dir); `open_db` creates a
    missing parent dir; truncated cached cover blobs are re-rendered; stale-size cover rows now
    age out via TTL instead of being deleted on open.
  - `8a9e11b..fcf44d0`: no regressions. Summary/"No feeds" lines now also reach feedbook.log
    (intended, ADR-0008). Cover cache read now happens after scraping (only matters if SQLite
    read fails). Favicon panic isolation was lost → restored in 757d6a3.
- **End-to-end diff vs. master binary** on a local fixture site (feed, 2 articles, wide+small
  PNG, favicon), 3 runs (cold → 304/fingerprint skip → `--kobo` with cached cover): log lines,
  stderr, `--report-times` span names, CPU% figures, DB contents and fingerprint identical;
  KEPUB byte-identical content; EPUB differs only in build timestamp (after T14).
  Re-run on 89432a8 and on final HEAD 3a43821: same result (KEPUB manifest order differs only
  because master orders images randomly; the branch sorts them).

## Module map now
See CLAUDE.md. Dependency graph is declared in `tests/architecture.rs::ALLOWED_DEPS`.

## Remaining
Only pending-decision items (P01–P07 in TASKS.md), including merging this branch (P07).

## Public-interface audit (final round)
Every `pub` item was checked for use outside its module. All remaining ones are either used
elsewhere or appear in a public signature (`RunPlan`, `FetchOutcome`/`FeedData`, `CachedTemplate`,
`LogFile`, `Scraped`, `ProfileLayer`/`ProfileHandle`). The TOML schema structs (`Raw*`) were `pub`
without outside users and are now private, so `config::plan_run` is the single way in.
