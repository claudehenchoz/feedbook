# ADR-0002: Shared helpers live in concept-named modules

Status: accepted (2026-11-28)

## Context
Host parsing existed three times: `feed_log_prefix` (main.rs), `extract_domain_title`
(util.rs, with its tests living in cover.rs) and `reduce_to_apex` (cover.rs), plus an
inline parse in throttle.rs. `util.rs` was a one-function grab-bag.

## Decision
`src/hostname.rs` owns URL→host, log prefix, display title and apex reduction.
`util.rs` is deleted; grab-bag module names (`util`, `helpers`, `common`, `misc`) are
banned by `tests/architecture.rs`, as is `.host_str()` outside hostname.rs (cover.rs is
allow-listed for building favicon base URLs).

Semantics are unchanged. Note that `domain_title("bbc.co.uk")` returns `"co"` while
`apex` understands multi-part TLDs — unifying them changes cover titles/report names,
so it is logged as pending decision P02.
