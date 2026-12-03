//! What the `create-worktree` arm needs from the daemon and `RepoFacts` does not carry: the
//! confirmed base, the effective path template, the roots a new worktree must stay out of, and
//! the two limits of an agent (free space and the repo ceiling). Read fresh at every call:
//! nothing here is cached.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gitraptor_api::worktree_template::PathTemplate;
use gitraptor_git::{ReaderOptions, RefName, RepoReader};
use gitraptor_policy::settings::{DEFAULT_AGENT_REPO_LIMIT, Settings};

use crate::executor::PlanError;
use crate::profile::{Profile, ProfileDirs};
use crate::timemachine::oplog::{OperationFilter, OperationKind, OperationState, Requester};
use crate::timemachine::protected::{RepoHandle, TmRepos};

/// What the daemon reads, fresh, at each call.
#[derive(Clone)]
pub struct Site {
    /// The confirmed base branch of the repo, short name; `None`: not confirmed.
    pub base: Option<RefName>,
    /// `cockpit.worktreePathTemplate`, local over profile.
    pub template: Option<PathTemplate>,
    /// Folders a new worktree can never be inside: the profile, every common directory and every
    /// observed worktree.
    pub protected: Vec<PathBuf>,
    /// The main worktree's root; `None` in a bare repo.
    pub main_root: Option<PathBuf>,
    /// The home the profile resolves from.
    pub home: Option<PathBuf>,
    /// `worktree.agentRepoLimit`, effective.
    pub agent_repo_limit: usize,
    /// Where the arm logs: ids and hashes only, never the branch or the path. `None`: no log.
    pub log: Option<crate::daemon::Logger>,
}

/// The daemon's side of the arm, mounted once with `OperationCatalog::attach_site`.
pub trait WorktreeSite: Send + Sync {
    /// # Errors
    /// A repo the site cannot read.
    fn site(&self, repo: &RepoHandle) -> Result<Site, PlanError>;

    /// The worktrees of agents the oplog says this repo still has.
    ///
    /// # Errors
    /// An oplog that cannot be read counts as full.
    fn agent_worktrees(&self, repo: &RepoHandle) -> Result<usize, PlanError>;

    /// Whether the volume of `dir` is above the free-space floor; `false` when it cannot be
    /// measured (fail closed).
    fn free_space_ok(&self, dir: &Path) -> bool;
}

/// The site of the real daemon.
pub struct DaemonSite {
    dirs: ProfileDirs,
    repos: Arc<TmRepos>,
    home: Option<PathBuf>,
    log: Option<crate::daemon::Logger>,
}

impl DaemonSite {
    pub fn new(dirs: ProfileDirs, repos: Arc<TmRepos>) -> Self {
        Self {
            dirs,
            repos,
            home: None,
            log: None,
        }
    }

    /// The home `~/` of a template expands to: the daemon's own.
    #[must_use]
    pub fn with_home(mut self, home: Option<PathBuf>) -> Self {
        self.home = home;
        self
    }

    /// The daemon's log, for the arm's lines.
    #[must_use]
    pub fn with_log(mut self, log: crate::daemon::Logger) -> Self {
        self.log = Some(log);
        self
    }

    /// The confirmed base of `repo_id`; any failure to read it counts as not confirmed.
    fn base(&self, repo_id: &str) -> Option<RefName> {
        let (profile, _) = Profile::open(self.dirs.clone()).ok()?;
        let (store, _) = profile.open_store(repo_id).ok()?;
        store
            .confirmed_team_baseline()
            .ok()
            .flatten()
            .map(|c| c.base_branch)
    }

    /// The local level over the profile, key by key.
    fn setting<T>(&self, repo_id: &str, read: impl Fn(&Settings) -> Option<T>) -> Option<T> {
        let local = crate::profile::settings::local_settings(&self.dirs, repo_id);
        let profile = crate::profile::settings::profile_settings(&self.dirs);
        local
            .applicable()
            .and_then(&read)
            .or_else(|| profile.applicable().and_then(&read))
    }
}

/// The parent of a common directory that ends in `.git`; `None` for a bare repo.
fn main_root_of(common: &Path) -> Option<PathBuf> {
    let reader = RepoReader::open(common, &ReaderOptions::default()).ok()?;
    if reader.is_bare() {
        return None;
    }
    if common.file_name().is_some_and(|n| n == ".git") {
        return common.parent().map(Path::to_path_buf);
    }
    None
}

impl WorktreeSite for DaemonSite {
    fn site(&self, repo: &RepoHandle) -> Result<Site, PlanError> {
        let mut protected: Vec<PathBuf> = vec![
            self.dirs.data.clone(),
            self.dirs.config.clone(),
            self.dirs.state.clone(),
        ];
        protected.extend(self.dirs.runtime.clone());
        protected.extend(self.dirs.owned_dirs().iter().cloned());
        for common in self.repos.common_dirs() {
            if let Ok(worktrees) = crate::observe::registered_worktrees(&common) {
                protected.extend(worktrees.into_iter().map(|(root, _)| root));
            }
            protected.push(common);
        }
        let template = self
            .setting(&repo.repo_id, |s| {
                s.cockpit.as_ref()?.worktree_path_template.clone()
            })
            .and_then(|t| PathTemplate::parse(&t).ok());
        let limit = self
            .setting(&repo.repo_id, |s| s.worktree.as_ref()?.agent_repo_limit)
            .unwrap_or(DEFAULT_AGENT_REPO_LIMIT);
        Ok(Site {
            base: self.base(&repo.repo_id),
            template,
            protected,
            main_root: main_root_of(&repo.common_dir),
            home: self.home.clone(),
            agent_repo_limit: usize::try_from(limit).unwrap_or(usize::MAX),
            log: self.log.clone(),
        })
    }

    fn agent_worktrees(&self, repo: &RepoHandle) -> Result<usize, PlanError> {
        let full = || PlanError::Rejected(gitraptor_api::catalog::RejectReason::RepoWorktreeLimit);
        let oplog = self.repos.oplog(&repo.repo_id).ok_or_else(full)?;
        let operations = oplog
            .lock()
            .map_err(|_| full())?
            .operations(&OperationFilter {
                kind: Some(OperationKind::Protected),
                ..OperationFilter::default()
            })
            .map_err(|_| full())?;
        // The branches checked out now in any worktree of the repo.
        let reader =
            RepoReader::open(&repo.common_dir, &ReaderOptions::default()).map_err(|_| full())?;
        let registered = crate::observe::registered_in(&reader).map_err(|_| full())?;
        let mut checked_out = Vec::new();
        for (root, _) in registered {
            if let Ok(wt) = RepoReader::open(&root, &ReaderOptions::default())
                && let Ok(head) = wt.head()
                && let Some(branch) = head.branch
            {
                checked_out.push(format!("refs/heads/{branch}"));
            }
        }
        Ok(operations
            .iter()
            .filter(|o| {
                o.state == OperationState::Finished
                    && o.record.subtype.as_deref() == Some("create-worktree")
                    && matches!(o.record.requester, Requester::Agent { .. })
                    && o.record.scope.refs.iter().any(|r| checked_out.contains(r))
            })
            .count())
    }

    fn free_space_ok(&self, dir: &Path) -> bool {
        free_space_ok(
            dir,
            crate::timemachine::continuous::FreeSpaceFloor::default(),
        )
    }
}

#[cfg(unix)]
fn free_space_ok(dir: &Path, floor: crate::timemachine::continuous::FreeSpaceFloor) -> bool {
    let Ok(st) = rustix::fs::statvfs(dir) else {
        return false;
    };
    let frsize = st.f_frsize.max(1);
    let free = st.f_bavail.saturating_mul(frsize);
    let total = st.f_blocks.saturating_mul(frsize);
    let pct = total / 100 * u64::from(floor.percent);
    free >= floor.bytes.max(pct)
}

/// Outside Unix the volume is not measured yet, so an agent never passes the floor (fail
/// closed; pending the cross-platform validation stage).
#[cfg(not(unix))]
fn free_space_ok(_dir: &Path, _floor: crate::timemachine::continuous::FreeSpaceFloor) -> bool {
    false
}

#[cfg(test)]
#[path = "site_tests.rs"]
mod tests;
