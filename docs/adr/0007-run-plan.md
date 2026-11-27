# ADR-0007: config.rs resolves the whole run into a `RunPlan`

Status: accepted (2026-11-28)

## Context
main.rs resolved half the configuration: which feeds run (`--url` vs config list vs
ad hoc), concurrency auto-detection + `[concurrency]` overrides, the DB path
(`resolve_db_path`, called from `feeds[0]` and again per feed), the `log` flag and the
`report_times` aggregation. `ResolvedFeedConfig` carried `dbpath` although the TOML
schema only allows it in `[defaults]` (it is run-level). The default DB location lived
in cache.rs. "name or domain title" was computed twice in main.

## Decision
`config::plan_run(&Args) -> RunPlan { feeds, db_path, concurrency, log_to_file,
report_times }` is the single entry point; `load_config`, `merge`, `resolve_path` are
private. `Concurrency` and its detection live in config.rs. `ResolvedFeedConfig` loses
`dbpath` and gains `display_name()`. `cache::open_db` creates the parent directory
(previously only the default location got one).

Precedence semantics are unchanged (including `log`/`report_times` being OR-ed);
tests cover feed selection, `--url` matching, dbpath resolution, overrides, and the
rejection of per-feed `dbpath`.
