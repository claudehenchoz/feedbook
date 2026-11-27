# ADR-0010: `Http` owns the client configuration and per-host throttle

Status: accepted (2026-11-28)

## Context
`wreq::Client` and a separate `HostTimes` map travelled as a pair through every
scrape and image call; client construction (emulation, timeouts) sat in main.rs.
The throttle checked the last-request time, released the lock, slept, then recorded
the new time, so N concurrent requests to one host all saw "no recent request" and
went out together (the 200 ms gap only held for sequential calls).

## Decision
`src/http.rs`: `Http::build_client()` is the one place the client is configured;
`Http { client, next_slot }` with `get_throttled(url)` reserves the next start slot
for the host under the lock, then sleeps outside it. Concurrent same-host requests
now queue at 200 ms spacing (regression test included). throttle.rs is deleted.

Scope is unchanged: one throttle per feed (created by `ArticlePipeline`). Sharing one
throttle across feeds would be more polite to hosts serving several feeds but slows
such runs — logged as pending decision P04.
