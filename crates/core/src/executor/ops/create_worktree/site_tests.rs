//! US-MCP-019 T003: what the daemon's site reads. Child module of `site`, attached there with
//! `#[cfg(test)] #[path = "site_tests.rs"] mod tests;`. Repos and profile are temporary (NFR-01).

use std::sync::Arc;

use gitraptor_git::RefName;
use gitraptor_policy::team::{Confirmed, ConfirmedFloor};
use gitraptor_testkit::Fixture;
use gitraptor_testkit::fixture::canonical_dir;

use super::*;
use crate::executor::ops::create_worktree::site::{DaemonSite, WorktreeSite};
use crate::profile::{Profile, ProfileDirs};
use crate::timemachine::oplog::Oplog;
use crate::timemachine::protected::{
    DaemonBackend, McpRepos, OperationsWiring, ProtectedBackend, TmRepos,
};

struct Rig {
    fx: Fixture,
    _tmp: tempfile::TempDir,
    dirs: ProfileDirs,
    repo_id: String,
    // Held so the registry the site and backend share outlives the test body.
    _repos: Arc<TmRepos>,
    backend: DaemonBackend,
    site: DaemonSite,
}

impl Rig {
    fn new(bare: bool) -> Self {
        let fx = Fixture::with_commit(&gitraptor_testkit::fixture::git_from_path());
        if bare {
            fx.git_in(&fx.root, &["init", "-q", "--bare", "bare.git"]);
        }
        let tmp = tempfile::tempdir().expect("profile dir");
        let dirs = ProfileDirs::under_root(tmp.path().join("profile"));
        let common = canonical_dir(&fx.repo.join(".git"));
        let mut profile = Profile::open(dirs.clone()).expect("profile").0;
        let (entry, _) = profile.add_repo(&common, None, 1).expect("add repo");
        drop(profile);
        let repo_id = entry.repo_id;
        let (oplog, _) = Oplog::open(&dirs, &repo_id, 1).expect("oplog");
        let repos = Arc::new(TmRepos::new(dirs.clone()));
        repos.insert(&repo_id, &common, oplog);
        let backend = DaemonBackend::new(
            Arc::clone(&repos),
            OperationsWiring::production_from(&|_| None),
            Arc::new(McpRepos::new([repo_id.clone()])),
        );
        let site = DaemonSite::new(dirs.clone(), Arc::clone(&repos));
        Self {
            fx,
            _tmp: tmp,
            dirs,
            repo_id,
            _repos: repos,
            backend,
            site,
        }
    }

    fn handle(&self) -> RepoHandle {
        let mut handle = self
            .backend
            .repo_of(&self.fx.repo)
            .expect("the repo is observed");
        if self.fx.root.join("bare.git").exists() {
            // The same repo id, with the Git directory of a bare repo: no main worktree.
            handle.common_dir = canonical_dir(&self.fx.root.join("bare.git"));
        }
        handle
    }

    fn confirm(&self, base: &str) {
        let profile = Profile::open(self.dirs.clone()).expect("profile").0;
        let (mut store, _) = profile.open_store(&self.repo_id).expect("store");
        store
            .set_confirmed_team_baseline(&Confirmed {
                base_branch: RefName::new(base).expect("ref"),
                floor: ConfirmedFloor::Absent,
            })
            .expect("confirm");
    }
}

#[test]
fn the_base_is_read_fresh_on_every_call_and_an_unreadable_one_is_unconfirmed() {
    let rig = Rig::new(false);
    let repo = rig.handle();
    let base = |rig: &Rig, repo: &RepoHandle| {
        rig.site
            .site(repo)
            .unwrap_or_else(|e| panic!("the site of an observed repo: {e:?}"))
            .base
            .map(|b| b.as_str().to_owned())
    };
    assert_eq!(base(&rig, &repo), None, "nothing confirmed yet");
    rig.confirm("main");
    assert_eq!(
        base(&rig, &repo).as_deref(),
        Some("main"),
        "confirmed: read, not cached"
    );
    rig.confirm("develop");
    assert_eq!(
        base(&rig, &repo).as_deref(),
        Some("develop"),
        "read again on the next call"
    );
    // A repo the store cannot be read for counts as unconfirmed, never as a base.
    let mut unknown = repo.clone();
    unknown.repo_id = "ffffffff-0000-4000-8000-00000000ffff".into();
    assert_eq!(
        base(&rig, &unknown),
        None,
        "an unreadable store is `unconfirmed`"
    );
}

#[test]
fn the_protected_roots_are_the_profile_the_common_dir_and_every_observed_worktree() {
    let rig = Rig::new(false);
    rig.fx.git(&["branch", "extra"]);
    let wt = rig.fx.add_worktree("extra", "extra");
    let _ = &wt;
    let repo = rig.handle();
    let site = rig
        .site
        .site(&repo)
        .unwrap_or_else(|e| panic!("site: {e:?}"));
    let has = |p: &Path| {
        site.protected
            .iter()
            .any(|r| r == p || r.starts_with(p) || p.starts_with(r))
    };
    let common = canonical_dir(&rig.fx.repo.join(".git"));
    assert!(
        has(&rig._tmp.path().join("profile")),
        "the profile is protected: {:?}",
        site.protected
    );
    assert!(
        has(&common),
        "the common dir is protected: {:?}",
        site.protected
    );
    assert!(
        has(&canonical_dir(&rig.fx.repo)),
        "the main worktree is protected"
    );
    assert!(
        has(&canonical_dir(&wt)),
        "every observed worktree is protected, read now: {:?}",
        site.protected
    );
    assert_eq!(
        site.main_root.as_deref(),
        Some(canonical_dir(&rig.fx.repo).as_path())
    );
}

#[test]
fn a_bare_repo_has_no_main_root() {
    let rig = Rig::new(true);
    let repo = rig.handle();
    let site = rig
        .site
        .site(&repo)
        .unwrap_or_else(|e| panic!("site: {e:?}"));
    assert_eq!(
        site.main_root, None,
        "a bare repo has no main worktree: the arm refuses with new-path-refused"
    );
}

#[test]
fn an_unreadable_oplog_or_disk_counts_as_full() {
    let rig = Rig::new(false);
    let repo = rig.handle();
    assert_eq!(
        rig.site.agent_worktrees(&repo).ok(),
        Some(0),
        "a readable oplog with no creations counts zero"
    );
    let mut unknown = repo.clone();
    unknown.repo_id = "ffffffff-0000-4000-8000-00000000ffff".into();
    assert!(
        rig.site.agent_worktrees(&unknown).is_err(),
        "an oplog that cannot be read is an error (the arm treats it as full)"
    );
    assert!(
        !rig.site
            .free_space_ok(&rig.fx.root.join("does-not-exist/deeper")),
        "a failing statvfs counts as below the floor"
    );
    // Outside Unix the volume is not measured yet and an agent never passes the floor (fail
    // closed) until the cross-platform stage (G1). Split with the coordinator's approval
    // (2026-12-03).
    #[cfg(unix)]
    assert!(
        rig.site.free_space_ok(&rig.fx.root),
        "a readable volume with room passes"
    );
    #[cfg(not(unix))]
    assert!(
        !rig.site.free_space_ok(&rig.fx.root),
        "outside Unix the floor fails closed until G1"
    );
}
