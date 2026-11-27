//! Architecture rules, checked as part of `cargo test`.
//!
//! Each rule encodes a decision recorded in `docs/adr/`. When a rule fails,
//! fix the code — or, if the decision changed, update the ADR and the rule
//! together.

use std::fs;
use std::path::Path;

fn manifest_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// All `src/**/*.rs` files as `(relative_path, contents)`.
fn sources() -> Vec<(String, String)> {
    fn walk(dir: &Path, out: &mut Vec<(String, String)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let rel = path.strip_prefix(manifest_dir()).unwrap()
                    .to_string_lossy().replace('\\', "/");
                out.push((rel, fs::read_to_string(&path).unwrap().replace("\r\n", "\n")));
            }
        }
    }
    let mut out = Vec::new();
    walk(&manifest_dir().join("src"), &mut out);
    out
}

/// Production code of a source file: the trailing `#[cfg(test)] mod tests`
/// block and `//` comment lines are removed.
fn production_code(src: &str) -> String {
    let code = match src.find("#[cfg(test)]\nmod tests") {
        Some(i) => &src[..i],
        None => src,
    };
    code.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Modules referenced as `crate::<module>` from production code.
fn crate_deps(src: &str) -> std::collections::BTreeSet<String> {
    let code = production_code(src);
    code.match_indices("crate::")
        .map(|(i, _)| {
            code[i + "crate::".len()..]
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect::<String>()
        })
        .collect()
}

/// ADR-0004: the module dependency graph. Every `crate::` edge in production
/// code must be listed here; `main.rs` (the composition root) is exempt.
/// Storage (cache) and output (epub) depend on `model`, never on producers.
const ALLOWED_DEPS: &[(&str, &[&str])] = &[
    ("cache",    &["error", "model"]),
    ("cli",      &[]),
    ("config",   &["cli", "error", "hostname"]),
    ("cover",    &["error", "hostname"]),
    ("epub",     &["error", "images", "model"]),
    ("error",    &[]),
    ("feed",     &["error", "profile"]),
    ("hostname", &[]),
    ("http",     &["hostname", "profile"]),
    ("images",   &["http", "log", "model", "profile"]),
    ("log",      &[]),
    ("model",    &[]),
    ("pipeline", &["config", "feed", "http", "images", "log", "model", "sanitize", "scraper"]),
    ("profile",  &[]),
    ("run",      &["cache", "config", "cover", "epub", "error", "feed", "images", "log", "model", "pipeline"]),
    ("sanitize", &[]),
    ("scraper",  &["feed", "http", "log", "model", "profile", "sanitize"]),
];

#[test]
fn module_dependencies_match_declared_graph() {
    let mut problems = Vec::new();
    for (path, src) in sources() {
        let module = Path::new(&path).file_stem().unwrap().to_string_lossy().to_string();
        if module == "main" {
            continue;
        }
        let Some((_, allowed)) = ALLOWED_DEPS.iter().find(|(m, _)| *m == module) else {
            problems.push(format!("{module}: not declared in ALLOWED_DEPS"));
            continue;
        };
        for dep in crate_deps(&src) {
            if !allowed.contains(&dep.as_str()) {
                problems.push(format!("{module} -> {dep} is not an allowed edge"));
            }
        }
    }
    assert!(problems.is_empty(), "dependency rule violations:\n{}", problems.join("\n"));
}

/// ADR-0001: every declared dependency is used somewhere in `src/`.
#[test]
fn no_unused_dependencies() {
    let manifest = fs::read_to_string(manifest_dir().join("Cargo.toml")).unwrap();
    let all_src: String = sources().into_iter().map(|(_, s)| s).collect();

    let mut in_deps = false;
    let mut unused = Vec::new();
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_deps = line == "[dependencies]";
            continue;
        }
        if !in_deps || line.is_empty() || line.starts_with('#') {
            continue;
        }
        let name = line.split('=').next().unwrap().trim();
        let ident = name.replace('-', "_");
        if !all_src.contains(&format!("{ident}::")) && !all_src.contains(&format!("use {ident}")) {
            unused.push(name.to_string());
        }
    }
    assert!(unused.is_empty(), "dependencies declared but never used in src/: {unused:?}");
}

/// ADR-0002: no grab-bag modules. Shared code lives in a module named for its concept.
#[test]
fn no_grab_bag_modules() {
    let banned = ["util", "utils", "helpers", "common", "misc"];
    let offenders: Vec<String> = sources().into_iter()
        .map(|(path, _)| path)
        .filter(|path| {
            let stem = Path::new(path).file_stem().unwrap().to_string_lossy().to_string();
            banned.contains(&stem.as_str())
        })
        .collect();
    assert!(offenders.is_empty(), "grab-bag modules: {offenders:?}");
}

/// ADR-0002: URL → host parsing goes through `hostname.rs`.
/// cover.rs is allowed because it rebuilds `scheme://host` base URLs for favicon discovery.
#[test]
fn host_parsing_only_in_hostname_module() {
    let allowed = ["src/hostname.rs", "src/cover.rs"];
    let offenders: Vec<String> = sources().into_iter()
        .filter(|(path, src)| !allowed.contains(&path.as_str()) && src.contains(".host_str()"))
        .map(|(path, _)| path)
        .collect();
    assert!(offenders.is_empty(), "use crate::hostname instead of .host_str() in: {offenders:?}");
}

/// ADR-0003: profiling events are emitted only through `profile.rs`'s typed API.
#[test]
fn profiling_events_only_via_profile_module() {
    let offenders: Vec<String> = sources().into_iter()
        .filter(|(path, src)| {
            path != "src/profile.rs" && (src.contains("kind = \"") || src.contains("cpu_time::"))
        })
        .map(|(path, _)| path)
        .collect();
    assert!(offenders.is_empty(), "use crate::profile::{{cpu_timed, record_*}} in: {offenders:?}");
}

/// ADR-0005: image cache keys are derived only via `ImageRef::key` / `url_sha1` in images.rs.
#[test]
fn image_keys_derived_in_images_module() {
    let offenders: Vec<String> = sources().into_iter()
        .filter(|(path, src)| path != "src/images.rs" && production_code(src).contains("url_sha1("))
        .map(|(path, _)| path)
        .collect();
    assert!(offenders.is_empty(), "derive image keys with ImageRef::key() in: {offenders:?}");
}

/// ADR-0006: all SQL and transactions live in cache.rs.
#[test]
fn sqlite_only_in_cache_module() {
    let allowed = ["src/cache.rs", "src/error.rs"];
    let offenders: Vec<String> = sources().into_iter()
        .filter(|(path, src)| {
            let code = production_code(src);
            !allowed.contains(&path.as_str())
                && (code.contains("rusqlite") || code.contains(".transaction()") || code.contains(".execute("))
        })
        .map(|(path, _)| path)
        .collect();
    assert!(offenders.is_empty(), "SQL outside cache.rs in: {offenders:?}");
}

/// ADR-0008: user-facing output goes through `log::LogSink` (mirrored to feedbook.log).
/// main.rs prints the banner before logging exists; profile.rs prints its report table.
#[test]
fn console_output_only_via_log_sink() {
    let allowed = ["src/log.rs", "src/main.rs", "src/profile.rs"];
    let offenders: Vec<String> = sources().into_iter()
        .filter(|(path, src)| {
            let code = production_code(src);
            !allowed.contains(&path.as_str()) && (code.contains("println!") || code.contains("eprint!"))
        })
        .map(|(path, _)| path)
        .collect();
    assert!(offenders.is_empty(), "use LogSink instead of println!/eprintln! in: {offenders:?}");
}

/// ADR-0006: the cache's date encoding (RFC 3339 text) is private to cache.rs.
/// scraper.rs parses dates found in scraped page metadata, which is input, not storage.
#[test]
fn stored_date_encoding_only_in_cache() {
    let allowed = ["src/cache.rs", "src/scraper.rs"];
    let offenders: Vec<String> = sources().into_iter()
        .filter(|(path, src)| {
            let code = production_code(src);
            !allowed.contains(&path.as_str()) && (code.contains("to_rfc3339") || code.contains("parse_from_rfc3339"))
        })
        .map(|(path, _)| path)
        .collect();
    assert!(offenders.is_empty(), "date (de)serialization outside cache.rs in: {offenders:?}");
}
