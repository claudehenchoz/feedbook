# ADR-0008: All user-facing lines go through `LogSink`

Status: accepted (2026-11-28)

## Context
README promises `feedbook.log` mirrors the run, but per-feed errors were raw
`eprintln!` in main.rs (never reaching the file), as were "No feeds to process." and
the end-of-run summary. main.rs also built the log file by hand, and `LogSink` had a
two-step `new().with_file_opt()` constructor used identically everywhere.

## Decision
- `log::open_log_file()` owns creating `feedbook.log`; `LogSink::new(prefix, file)` is
  the single constructor; `LogSink::eprintln` writes stderr + file.
- Per-feed errors, "No feeds to process." and the summary go through a sink.
  Console text is byte-identical; the log file now also contains those lines.
- `tests/architecture.rs` forbids `println!`/`eprintln!` outside log.rs, main.rs
  (version banner, blank spacer line) and profile.rs (timing table).
