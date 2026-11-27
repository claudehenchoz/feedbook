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
                out.push((rel, fs::read_to_string(&path).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(&manifest_dir().join("src"), &mut out);
    out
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
