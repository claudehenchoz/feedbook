# ADR-0001: One quality gate, enforced in CI and in `cargo test`

Status: accepted (2026-11-28)

## Context
`cargo test` ran only when a release tag was pushed. Nothing checked clippy,
dependencies, or architectural rules, so regressions (unused deps, test modules
mid-file detaching doc comments, ~25 clippy warnings) accumulated silently.

## Decision
- `.github/workflows/ci.yml` is the single definition of "green": `cargo clippy
  --all-targets --locked -D warnings` + `cargo test --locked`. It runs on every
  push/PR and the release workflow calls it (`workflow_call`) instead of
  duplicating a test job.
- `rust-version` in Cargo.toml is the MSRV source of truth (matches README) so
  clippy never suggests syntax newer than we support.
- Architectural rules live in `tests/architecture.rs` as plain tests (portable,
  no extra tooling). Each rule references the ADR that motivates it.
- rustfmt is **not** adopted: the codebase is hand-aligned; reformatting is an
  owner decision (task P01).

## Consequences
Every later refactor adds its anti-regression rule to `tests/architecture.rs`
or relies on a clippy lint that is now fatal (e.g. `items_after_test_module`).
