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
