# ADR-0003: Profiling events have one typed API

Status: accepted (2026-11-28)

## Context
`--report-times` is fed by a tracing layer (profile.rs) that matched on string
`kind` fields. Five producer modules emitted those strings by hand and repeated the
thread-CPU timing boilerplate six times; a typo silently dropped data.

## Decision
profile.rs owns the event contract: private `KIND_*` constants plus
`cpu_timed(f)`, `record_sem_wait`, `record_throttle_wait`, `record_image_path`.
Producers call only these. A unit test round-trips every producer through the
layer; `tests/architecture.rs` forbids `kind = "` and `cpu_time::` elsewhere.

## Consequences
Adding a metric = one constant + one function + one match arm, all in profile.rs.
Spans stay at call sites (`tracing::info_span!`), since their names are the report rows.
