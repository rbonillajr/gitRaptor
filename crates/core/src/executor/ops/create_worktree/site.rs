//! What the `create-worktree` arm needs from the daemon and `RepoFacts` does not carry (DS-US-MCP-019
//! D3). Signature stub (T003): the daemon's site answers "not implemented" until it is built.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gitraptor_api::worktree_template::PathTemplate;
use gitraptor_git::RefName;

use crate::executor::PlanError;
use crate::profile::ProfileDirs;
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
    /// Where the arm logs: ids and hashes only, never the branch or the path (D19). Signature
    /// stub of the seam `logs_carry_ids_and_hashes_never_branch_or_path` uses; `None`: no log.
    pub log: Option<crate::daemon::Logger>,
}

/// The daemon's side of the arm, mounted once with `OperationCatalog::attach_site`.
pub trait WorktreeSite: Send + Sync {
    /// # Errors
    /// A repo the site cannot read.
    fn site(&self, repo: &RepoHandle) -> Result<Site, PlanError>;

    /// The worktrees of agents the oplog says this repo still has (D18).
    ///
    /// # Errors
    /// An oplog that cannot be read counts as full.
    fn agent_worktrees(&self, repo: &RepoHandle) -> Result<usize, PlanError>;

    /// Whether the volume of `dir` is above the free-space floor.
    fn free_space_ok(&self, dir: &Path) -> bool;
}

/// The site of the real daemon.
pub struct DaemonSite {
    dirs: ProfileDirs,
    repos: Arc<TmRepos>,
}

impl DaemonSite {
    pub fn new(dirs: ProfileDirs, repos: Arc<TmRepos>) -> Self {
        Self { dirs, repos }
    }
}

impl WorktreeSite for DaemonSite {
    fn site(&self, _repo: &RepoHandle) -> Result<Site, PlanError> {
        let _ = (&self.dirs, &self.repos);
        Err(PlanError::NotImplemented)
    }

    fn agent_worktrees(&self, _repo: &RepoHandle) -> Result<usize, PlanError> {
        Err(PlanError::NotImplemented)
    }

    fn free_space_ok(&self, _dir: &Path) -> bool {
        false
    }
}

#[cfg(test)]
#[path = "site_tests.rs"]
mod tests;
