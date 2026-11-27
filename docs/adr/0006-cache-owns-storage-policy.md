# ADR-0006: cache.rs owns SQL, transactions and retention policy

Status: accepted (2026-11-28)

## Context
The 90-day TTL literal `7776000` appeared three times; the 500-article cap was
inline. Global TTL deletes for articles/covers ran once *per feed* while image TTL
ran once at startup. `open_db` hard-coded the cover dimensions (632×840) owned by
cover.rs to purge stale templates. main.rs opened transactions itself.

## Decision
- `TTL_SECS` / `MAX_ARTICLES_PER_FEED` constants; `prune_expired` (all TTL deletes,
  once per run) and `prune_feed` (cap, per feed).
- `store_scraped` hides the transaction; `insert_*` are private.
- Cover dimension validation moves to `cover::CoverTemplate::from_raw`; a stale
  template is treated as a miss and overwritten (`INSERT OR REPLACE`), so the
  startup `DELETE ... WHERE width != 632` is gone.
- A legacy-schema test locks in data compatibility of the migration path.
- `tests/architecture.rs` forbids rusqlite/transactions/execute outside cache.rs.

## Consequences
Schema is unchanged; existing caches keep working. Pruning outcome per run is identical.

## Addendum (2026-11-28)
`FeedHeaders.feed_date` is a typed `DateTime<Utc>`; `encode_date`/`decode_date` in cache.rs are the only
storage encoding (previously run.rs serialized and re-parsed it). Enforced by `stored_date_encoding_only_in_cache`.
