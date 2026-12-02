//! CKP007-FIT (DS-TS-CKP-007 D19): a static fitness check of the modules of `refs.list` and
//! `log.page`. Their production code must never launch a process, parse a revspec, compute a
//! merge-base, read the author's email or use a regex: everything is read on raw gix data with
//! literal filters (ADR-GRP-009 § 1, D7, D9, D10).
//!
//! Test code is skipped: `tests/` folders, `tests.rs`, `*_tests.rs` and `#[cfg(test)]` items, as
//! in GRP007-WRITERS. Comments are skipped too: a doc that names a forbidden token is not code.

use std::path::{Path, PathBuf};

/// The files and directories of the new modules, relative to the workspace root.
const ROOTS: &[&str] = &[
    "crates/git/src/history.rs",
    "crates/git/src/branches.rs",
    "crates/core/src/channel/history.rs",
    "crates/core/src/channel/history",
    "crates/core/src/channel/refs.rs",
];

/// Tokens the production code of those modules must not contain (D19).
const FORBIDDEN: &[&str] = &[
    "Command",
    "std::process",
    "rev_parse",
    "revision::Spec",
    "merge_bases",
    "commit_identity",
    "email",
    "Regex",
    "regex",
];

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/core lives two levels below the workspace root")
        .to_path_buf()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if name != "tests" && name != "target" {
                rust_files(&path, out);
            }
        } else if name.ends_with(".rs") && name != "tests.rs" && !name.ends_with("_tests.rs") {
            out.push(path);
        }
    }
}

/// The code of `path` without its `#[cfg(test)]` / `#[cfg(all(test, ...))]` items and without
/// comments.
fn production_source(path: &Path) -> String {
    let text = std::fs::read_to_string(path).unwrap();
    let mut out = String::new();
    let mut skipping = false;
    let (mut depth, mut opened) = (0i32, false);
    for line in text.lines() {
        let trimmed = line.trim_start();
        if !skipping
            && (trimmed.starts_with("#[cfg(test)]") || trimmed.starts_with("#[cfg(all(test"))
        {
            skipping = true;
            (depth, opened) = (0, false);
            continue;
        }
        let code = trimmed.split("//").next().unwrap_or("");
        if skipping {
            if trimmed.starts_with("#[") && depth == 0 && !opened {
                continue;
            }
            for c in code.chars() {
                match c {
                    '{' => {
                        depth += 1;
                        opened = true;
                    }
                    '}' => depth -= 1,
                    _ => {}
                }
            }
            if (opened && depth <= 0) || (!opened && code.trim_end().ends_with(';')) {
                skipping = false;
            }
            continue;
        }
        out.push_str(code);
        out.push('\n');
    }
    out
}

fn relative(path: &Path) -> String {
    path.strip_prefix(workspace())
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/")
}

fn files_of(root: &str) -> Vec<PathBuf> {
    let path = workspace().join(root);
    let mut files = Vec::new();
    if path.is_file() {
        files.push(path);
    } else {
        rust_files(&path, &mut files);
    }
    files.sort();
    files
}

#[test]
fn ckp007_fit_new_modules_never_spawn_parse_revspecs_nor_read_email() {
    let mut found = Vec::new();
    for root in ROOTS {
        for file in files_of(root) {
            let code = production_source(&file);
            for (n, line) in code.lines().enumerate() {
                for token in FORBIDDEN {
                    if line.contains(token) {
                        found.push(format!("{}:{} {token}", relative(&file), n + 1));
                    }
                }
            }
        }
    }
    assert!(
        found.is_empty(),
        "the modules of TS-CKP-007 use a forbidden token (D19): {found:#?}"
    );
}

#[test]
fn ckp007_fit_the_checked_files_exist_and_hold_code() {
    for root in ROOTS {
        let files = files_of(root);
        assert!(
            !files.is_empty(),
            "{root} is missing or empty: CKP007-FIT would pass on nothing"
        );
        assert!(
            files
                .iter()
                .any(|f| !production_source(f).trim().is_empty()),
            "{root} has no production code"
        );
    }
}

#[test]
fn ckp007_fit_the_reader_is_implemented_not_a_stub() {
    // The stubs of T001 answer `not implemented`; the fitness card must not bless them.
    for root in ["crates/git/src/history.rs", "crates/git/src/branches.rs"] {
        let code = production_source(&workspace().join(root));
        assert!(
            !code.contains("\"not implemented\""),
            "{root} is still a signature stub (CKP007-FIT is meant for the implemented modules)"
        );
    }
}
