//! TS-CKP-007 T002 (CKP007-003): the branches of a repo over Git, with their tracking and
//! ahead/behind, filtered and capped. Temporary repositories only (NFR-01).

mod common;

use std::io::Write;
use std::process::Stdio;
use std::time::{Duration, Instant};

use common::Fixture;
use gitraptor_git::branches::{GitBranch, GitBranchList, GitRefKind, TrackingState};
use gitraptor_git::{Count, ReaderOptions, RepoReader};

fn reader(f: &Fixture) -> RepoReader {
    RepoReader::open(&f.repo, &ReaderOptions::default()).unwrap()
}

fn list(f: &Fixture, filter: Option<&str>, max: usize) -> GitBranchList {
    reader(f)
        .branch_list(
            filter,
            max,
            Instant::now() + Duration::from_secs(60),
            &|| false,
        )
        .expect("branch_list must list the branches")
}

fn names(l: &GitBranchList) -> Vec<&str> {
    l.branches.iter().map(|b| b.name.as_str()).collect()
}

fn rev(f: &Fixture, spec: &str) -> String {
    f.git(&["rev-parse", spec]).trim().to_owned()
}

fn find<'a>(l: &'a GitBranchList, name: &str) -> &'a GitBranch {
    l.branches
        .iter()
        .find(|b| b.name == name)
        .unwrap_or_else(|| panic!("{name} is not in the list: {:?}", names(l)))
}

/// `main` (1 commit), loose branches, `origin/*` remote-tracking refs and tracking config.
fn repo() -> Fixture {
    let f = Fixture::with_commit();
    let base = rev(&f, "HEAD");
    for b in ["feat-pagos-v2", "feat-pagos", "zeta", "alpha"] {
        f.git(&["branch", b]);
    }
    // `feat` is 2 ahead of and 1 behind `origin/feat`.
    f.git(&["checkout", "-q", "-b", "remote-side"]);
    f.git(&["commit", "-q", "--allow-empty", "-m", "remote only"]);
    let remote_tip = rev(&f, "HEAD");
    f.git(&["checkout", "-q", "main"]);
    f.git(&["checkout", "-q", "-b", "feat"]);
    f.git(&["commit", "-q", "--allow-empty", "-m", "local 1"]);
    f.git(&["commit", "-q", "--allow-empty", "-m", "local 2"]);
    f.git(&["checkout", "-q", "main"]);
    f.git(&["branch", "-q", "-D", "remote-side"]);
    f.git(&["update-ref", "refs/remotes/origin/feat", &remote_tip]);
    f.git(&["update-ref", "refs/remotes/origin/main", &base]);
    f.git(&["update-ref", "refs/remotes/upstream/alpha", &base]);
    f.git(&["config", "branch.feat.remote", "origin"]);
    f.git(&["config", "branch.feat.merge", "refs/heads/feat"]);
    // Tracking a remote branch that does not exist.
    f.git(&["config", "branch.zeta.remote", "origin"]);
    f.git(&["config", "branch.zeta.merge", "refs/heads/zeta"]);
    f
}

#[test]
fn ckp007_003_lists_locals_before_remotes_each_by_name_with_full_names() {
    let f = repo();
    let l = list(&f, None, 500);
    assert_eq!(
        names(&l),
        [
            "refs/heads/alpha",
            "refs/heads/feat",
            "refs/heads/feat-pagos",
            "refs/heads/feat-pagos-v2",
            "refs/heads/main",
            "refs/heads/zeta",
            "refs/remotes/origin/feat",
            "refs/remotes/origin/main",
            "refs/remotes/upstream/alpha",
        ],
        "locals first then remotes, each group by byte order of the full name"
    );
    assert_eq!(l.total, 9);
    let feat = find(&l, "refs/heads/feat");
    assert_eq!(feat.short, "feat");
    assert_eq!(feat.kind, GitRefKind::Local);
    assert_eq!(feat.tip, rev(&f, "refs/heads/feat"), "tip is the full oid");
    let remote = find(&l, "refs/remotes/origin/main");
    assert_eq!(remote.short, "origin/main");
    assert_eq!(remote.kind, GitRefKind::Remote);
    assert!(remote.tracking.is_none(), "only locals carry tracking");
}

#[test]
fn ckp007_003_a_local_with_an_upstream_carries_ahead_and_behind() {
    let f = repo();
    let l = list(&f, None, 500);
    let (upstream, state) = find(&l, "refs/heads/feat")
        .tracking
        .clone()
        .expect("feat tracks origin/feat");
    assert_eq!(upstream, "origin/feat", "the upstream is the short name");
    assert_eq!(
        state,
        TrackingState::Counted {
            ahead: Count::Exact(2),
            behind: Count::Exact(1)
        },
        "feat has 2 commits origin/feat lacks and lacks 1 it has"
    );
    let (upstream, state) = find(&l, "refs/heads/zeta").tracking.clone().unwrap();
    assert_eq!(upstream, "origin/zeta");
    assert_eq!(
        state,
        TrackingState::UpstreamMissing,
        "an upstream whose remote ref does not exist is upstream-missing"
    );
    assert!(
        find(&l, "refs/heads/alpha").tracking.is_none(),
        "no branch.<x>.remote/merge: no tracking"
    );
}

#[test]
fn ckp007_003_name_filter_is_literal_and_ignores_case() {
    let f = repo();
    for filter in ["pagos", "PAGOS"] {
        let l = list(&f, Some(filter), 500);
        assert_eq!(
            names(&l),
            ["refs/heads/feat-pagos", "refs/heads/feat-pagos-v2"],
            "the filter {filter:?} must bring feat-pagos and feat-pagos-v2"
        );
        assert_eq!(l.total, 2);
    }
    assert_eq!(
        list(&f, Some("origin/"), 500).total,
        2,
        "filters the short name"
    );
    assert_eq!(
        list(&f, Some("refs/heads"), 500).total,
        0,
        "the filter looks at the short name, not at the full one"
    );
    assert_eq!(list(&f, Some(".*"), 500).total, 0, "never a pattern");
}

#[test]
fn ckp007_003_501_branches_give_500_with_the_real_total() {
    let f = Fixture::with_commit();
    let head = rev(&f, "HEAD");
    let mut input = String::new();
    for i in 0..500 {
        input.push_str(&format!("create refs/heads/b{i:03} {head}\n"));
    }
    let mut child = f
        .git_command(&f.repo, &["update-ref", "--stdin"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success(), "update-ref --stdin failed");
    // 500 created + main = 501 branches.
    let l = list(&f, None, 500);
    assert_eq!(l.branches.len(), 500, "at most 500 branches are returned");
    assert_eq!(
        l.total, 501,
        "total counts every branch that passes the filter"
    );
    assert_eq!(
        l.branches[0].name, "refs/heads/b000",
        "the cut keeps the first ones in order"
    );
}

#[test]
fn ckp007_003_past_deadline_branches_are_not_counted() {
    let f = repo();
    let deadline = Instant::now();
    let l = reader(&f)
        .branch_list(None, 500, deadline, &|| false)
        .expect("a past deadline still lists the branches");
    assert_eq!(l.branches.len(), 9, "every branch still arrives");
    let (_, state) = find(&l, "refs/heads/feat").tracking.clone().unwrap();
    assert_eq!(
        state,
        TrackingState::NotCounted,
        "with the deadline past the count is not done"
    );
    assert!(
        l.branches
            .iter()
            .all(|b| !matches!(b.tracking, Some((_, TrackingState::Counted { .. })))),
        "no branch may be Counted after the deadline"
    );
}
