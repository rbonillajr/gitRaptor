//! Bench of the branch listing and the history page on the history of NFR-05 (TS-CKP-007 T006,
//! INF-GRP-002).
//!
//! Generates the 100K-commit repo (profile `H`) with the deterministic generator of
//! `gitraptor_testkit::repogen`, adds 500 local branches with an upstream (the bench creates them)
//! and measures the reader calls behind `refs.list` and `log.page`:
//!
//! - `branch_list` with 500 branches, p95 <= 1,000 ms;
//! - `log_page`, first page of 50 without a filter, p95 <= 300 ms;
//! - `log_page`, page at 90,000 commits from the tip (resumed), p95 <= 1,500 ms;
//! - `log_page`, a search with no result, ends by `examined` or `time` in <= 2,100 ms.
//!
//! It prints p50 and p95 of each and says whether the budget of § Valores numéricos holds; the
//! gate is read by a person on a release build, so it never fails the run.
//!
//! ```sh
//! cargo bench -p gitraptor-core --bench log_page                     # profile H
//! cargo bench -p gitraptor-core --bench log_page -- --profile S --iters 5
//! LOG_BENCH_ROOT=/scratch cargo bench -p gitraptor-core --bench log_page
//! ```
//!
//! Everything lives under a root outside any Git repo (NFR-01): `LOG_BENCH_ROOT` or a temporary
//! folder. The generated repo is kept there and reused by later runs.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use gitraptor_api::diff::DIFF_DEADLINE_MS;
use gitraptor_git::diff::Lookup;
use gitraptor_git::history::{
    GitLogFilter, GitLogLimits, GitLogOutcome, GitLogPage, GitLogResume, GitLogStart, GitRev,
};
use gitraptor_git::{ReaderOptions, RepoReader};
use gitraptor_testkit::repogen;

/// Branches the bench adds on top of the generated repo.
const BRANCHES: usize = 500;
/// Depth of the deep page, in commits from the tip.
const DEEP: usize = 90_000;
const PAGE: usize = 50;
const MAX_EXAMINED: usize = 10_000;

struct Opts {
    profile: String,
    iters: usize,
    root: Option<PathBuf>,
}

fn opts() -> Opts {
    let mut o = Opts {
        profile: "H".into(),
        iters: 20,
        root: std::env::var_os("LOG_BENCH_ROOT").map(PathBuf::from),
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let next = args.get(i + 1).cloned().unwrap_or_default();
        match args[i].as_str() {
            "--profile" => o.profile = next,
            "--iters" => o.iters = next.parse().expect("--iters N"),
            "--root" => o.root = Some(PathBuf::from(next)),
            // `cargo bench` passes `--bench`; anything else unknown is ignored too.
            _ => {
                i += 1;
                continue;
            }
        }
        i += 2;
    }
    o
}

fn git_bin() -> PathBuf {
    gitraptor_testkit::fixture::git_from_path()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = repogen::git_command(&git_bin(), dir)
        .args(args)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// `refs/heads/b<i>` at `main~(10 i)` and `refs/remotes/origin/b<i>` five commits further back, so
/// every branch is ahead of its upstream; the tracking goes into the config so `branch_list`
/// counts each one.
fn add_branches(repo: &Path) {
    let mut refs = String::new();
    let mut config = String::from(
        "[remote \"origin\"]\n\turl = https://example.invalid/bench.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n",
    );
    for i in 0..BRANCHES {
        let local = git(repo, &["rev-parse", &format!("main~{}", 10 * i)]);
        let remote = git(repo, &["rev-parse", &format!("main~{}", 10 * i + 5)]);
        refs.push_str(&format!(
            "create refs/heads/b{i} {local}\ncreate refs/remotes/origin/b{i} {remote}\n"
        ));
        config.push_str(&format!(
            "[branch \"b{i}\"]\n\tremote = origin\n\tmerge = refs/heads/b{i}\n"
        ));
    }
    let mut child = repogen::git_command(&git_bin(), repo)
        .args(["update-ref", "--stdin"])
        .stdin(Stdio::piped())
        .spawn()
        .expect("git update-ref");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(refs.as_bytes())
        .expect("write refs");
    assert!(child.wait().expect("wait").success(), "update-ref failed");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(repo.join(".git").join("config"))
        .expect("open config");
    file.write_all(config.as_bytes()).expect("write config");
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// Runs `run` `iters` times; prints p50 and p95 and whether p95 holds `budget_ms`.
fn measure(name: &str, iters: usize, budget_ms: f64, mut run: impl FnMut()) {
    let mut samples: Vec<f64> = (0..iters)
        .map(|_| {
            let start = Instant::now();
            run();
            start.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    samples.sort_by(f64::total_cmp);
    let (p50, p95) = (percentile(&samples, 50.0), percentile(&samples, 95.0));
    let verdict = if p95 <= budget_ms {
        "ok"
    } else {
        "SOBRE EL PRESUPUESTO"
    };
    println!(
        "{name}: p50 {p50:.1} ms · p95 {p95:.1} ms (presupuesto p95 <= {budget_ms:.0} ms: {verdict})"
    );
}

fn limits(limit: usize) -> GitLogLimits {
    GitLogLimits {
        limit,
        max_examined: MAX_EXAMINED,
        max_summary_bytes: 256,
        max_author_bytes: 256,
        max_parents: 16,
        deadline: Instant::now() + Duration::from_millis(DIFF_DEADLINE_MS),
    }
}

fn page_of(
    reader: &RepoReader,
    start: &GitLogStart,
    resume: Option<&GitLogResume>,
    filter: &GitLogFilter,
    limits: &GitLogLimits,
) -> GitLogPage {
    match reader.log_page(start, resume, filter, limits, &|| false) {
        Ok(Lookup::Found(GitLogOutcome::Page(page))) => page,
        other => panic!("expected a page, got {other:?}"),
    }
}

fn main() {
    let o = opts();
    let profile = repogen::profile(&o.profile).expect("profile S|P50|M|L|H");
    let tmp;
    let root = match &o.root {
        Some(r) => {
            std::fs::create_dir_all(r).unwrap();
            r.canonicalize().unwrap()
        }
        None => {
            tmp = tempfile::tempdir().unwrap();
            tmp.path().canonicalize().unwrap()
        }
    };
    // NFR-01: never inside a Git repository (this one included).
    let inside = std::process::Command::new(git_bin())
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(&root)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    assert!(!inside, "{} is inside a Git repository", root.display());

    let repo = root.join(format!("repo-{}", profile.name));
    let marker = root.join(format!("repo-{}.generated", profile.name));
    let branches_marker = root.join(format!("repo-{}.branches", profile.name));
    if !marker.exists() {
        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_file(&branches_marker);
        println!(
            "generando el perfil {} en {} …",
            profile.name,
            repo.display()
        );
        let g = repogen::generate(&git_bin(), &profile, &repo, 42).unwrap();
        std::fs::write(
            &marker,
            format!("{} HEAD={} commits={}", profile.name, g.head, g.commits),
        )
        .unwrap();
    }
    if !branches_marker.exists() {
        add_branches(&repo);
        std::fs::write(&branches_marker, format!("{BRANCHES} branches")).unwrap();
    }
    let reader = RepoReader::open(&repo, &ReaderOptions::default()).expect("open the repo");
    let start = GitLogStart {
        rev: GitRev::Ref("refs/heads/main".into()),
        base: None,
    };
    let none = GitLogFilter::default();

    measure(
        &format!("refs.list con {BRANCHES} ramas"),
        o.iters,
        1_000.0,
        || {
            let deadline = Instant::now() + Duration::from_millis(DIFF_DEADLINE_MS);
            let list = reader
                .branch_list(None, BRANCHES, deadline, &|| false)
                .expect("branch_list");
            assert!(list.branches.len() <= BRANCHES);
        },
    );

    measure(
        &format!("log.page primera página de {PAGE} sin filtro"),
        o.iters,
        300.0,
        || {
            let page = page_of(&reader, &start, None, &none, &limits(PAGE));
            assert!(page.commits.len() <= PAGE);
        },
    );

    // Position of the deep page: one long, unmeasured walk finds the commit before it, so the
    // measured request resumes exactly as a client holding a cursor would.
    let mut setup = limits(DEEP);
    setup.max_examined = DEEP;
    setup.deadline = Instant::now() + Duration::from_secs(600);
    let warm = page_of(&reader, &start, None, &none, &setup);
    if warm.position < DEEP as u64 {
        println!(
            "log.page a {DEEP} commits: el repo tiene {} commits alcanzables, caso omitido",
            warm.position
        );
    } else {
        let resume = GitLogResume {
            tip: warm.tip.clone(),
            hidden: None,
            position: warm.position,
            last: warm.last.clone(),
        };
        measure(
            &format!("log.page página a {DEEP} commits de la punta"),
            o.iters,
            1_500.0,
            || {
                let page = page_of(&reader, &start, Some(&resume), &none, &limits(PAGE));
                assert!(
                    page.commits.len() == PAGE || page.cut.is_some(),
                    "the deep page must fill or say why not"
                );
            },
        );
    }

    // A search nothing matches: it must stop by `examined` or `time` and say so.
    let nothing = GitLogFilter {
        text: Some("zzz-no-commit-says-this".into()),
        author: None,
    };
    measure(
        "log.page búsqueda sin resultados",
        o.iters,
        DIFF_DEADLINE_MS as f64 + 100.0,
        || {
            let page = page_of(&reader, &start, None, &nothing, &limits(PAGE));
            assert!(page.commits.is_empty(), "nothing must match");
            assert!(
                page.cut.is_some() || !page.has_more,
                "a cut search says why it stopped"
            );
        },
    );
}
