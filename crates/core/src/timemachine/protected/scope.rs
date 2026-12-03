//! Scope of a request (SEC-TMC-07, SEC-TMC-15, NFR-02).
//!
//! Over MCP the repo and the worktree come from the caller's working
//! folder, never from a parameter, and an undo or a restore needs the repo
//! in the MCP allowlist. An id that belongs to another repo answers exactly
//! like an unknown one: each repo has its own oplog, and lookups only ever
//! go through the caller's.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use gitraptor_api::timemachine::RequestChannel;

use gitraptor_api::catalog::{OperationArgs, OperationId, RejectReason};

use super::{PriorSnapshotter, ProtectedStep, StepError};
use crate::executor::{OpPlan, PlanError, RepoFacts, StepPlan};
use crate::timemachine::oplog::{OperationView, Oplog, SnapshotView};

/// Why a scope was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeError {
    /// The caller's working folder cannot be read (MCP).
    NoWorkingFolder,
    /// The folder is in no observed repo.
    NotObserved,
    /// The repo is not in the MCP allowlist.
    NotAllowlisted,
    /// "Unattributed" over MCP may not undo or restore (TQ-7 → a).
    UnattributedOverMcp,
    /// The operation declared a worktree that is not one of its repo's.
    ForeignWorktree,
    /// The repo registers the folder, but its `.git` is not the repo's own (#223 I-03): a
    /// swapped link, an unregistered admin entry or a symlink to outside. On the wire it is
    /// `not-observed`, the frozen code for a folder of no observed repo (ADR-GRP-016).
    Untrusted,
}

impl ScopeError {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoWorkingFolder => "the caller's working folder cannot be read",
            Self::NotObserved => "not in an observed repo",
            Self::NotAllowlisted => "the repo is not in the MCP allowlist",
            Self::UnattributedOverMcp => "an unattributed requester cannot do this over MCP",
            Self::ForeignWorktree => "the operation's scope is outside its repo",
            Self::Untrusted => "the worktree's .git is not the repo's own",
        }
    }
}

/// The repos `raptor-mcp` may act on (DEP-MCP-4). Until its store exists,
/// the production list admits none.
pub trait McpAllowlist: Send + Sync {
    fn allows(&self, repo_id: &str) -> bool;
}

/// The production allowlist until DEP-MCP-4: empty (fail-closed).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoMcpRepos;

impl McpAllowlist for NoMcpRepos {
    fn allows(&self, _repo_id: &str) -> bool {
        false
    }
}

/// The production allowlist (US-MCP-002): the observed repos with the MCP
/// mark, loaded from the profile when the daemon starts and kept by the
/// daemon's loop, its only writer. Shared with the channel.
#[derive(Debug, Default)]
pub struct McpRepos(std::sync::RwLock<std::collections::BTreeSet<String>>);

impl McpRepos {
    pub fn new(repo_ids: impl IntoIterator<Item = String>) -> Self {
        Self(std::sync::RwLock::new(repo_ids.into_iter().collect()))
    }

    /// Puts or takes a repo; the profile was written first.
    pub fn set(&self, repo_id: &str, enabled: bool) {
        let mut ids = self.0.write().unwrap_or_else(|e| e.into_inner());
        if enabled {
            ids.insert(repo_id.to_owned());
        } else {
            ids.remove(repo_id);
        }
    }

    /// The enabled repos, by key.
    pub fn ids(&self) -> Vec<String> {
        let ids = self.0.read().unwrap_or_else(|e| e.into_inner());
        ids.iter().cloned().collect()
    }

    /// Whether `repo_id` is in the MCP allowlist: the MCP half of its protection state.
    pub fn contains(&self, repo_id: &str) -> bool {
        let ids = self.0.read().unwrap_or_else(|e| e.into_inner());
        ids.contains(repo_id)
    }
}

impl McpAllowlist for McpRepos {
    fn allows(&self, repo_id: &str) -> bool {
        self.contains(repo_id)
    }
}

/// One repo, ready for protected operations.
#[derive(Clone)]
pub struct RepoHandle {
    pub repo_id: String,
    /// The worktree the request resolved to.
    pub worktree: PathBuf,
    /// The repo's canonical Git common directory, from the registry and never from a
    /// worktree's `.git`: refs and objects are read from it, and a worktree is opened only
    /// through it (`observe::open_registered_worktree`, #223 I-03).
    pub common_dir: PathBuf,
    pub oplog: Arc<Mutex<Oplog>>,
    pub snapshotter: Arc<dyn PriorSnapshotter>,
}

impl std::fmt::Debug for RepoHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RepoHandle")
            .field("repo_id", &self.repo_id)
            .field("worktree", &self.worktree)
            .finish_non_exhaustive()
    }
}

/// What the daemon needs from the rest of the engine to run catalog
/// operations (ADR-CKP-002): the repo of a worktree, the key of its write
/// lock, its facts, and the operations' own parts (each one's story). The
/// production wiring arrives with the first operation story; tests inject
/// doubles.
pub trait ProtectedBackend: Send + Sync {
    /// The observed repo that contains `folder`.
    fn repo_of(&self, folder: &Path) -> Result<RepoHandle, ScopeError>;
    fn allowlist(&self) -> &dyn McpAllowlist;
    /// Key of the repo's write lock. No default on purpose: it must be the
    /// key the Time Machine applier uses (the path of the repo's store), or a
    /// merge and an undo would stop being serialized (ADR-CKP-002 § 5).
    fn write_lock_key(&self, repo: &RepoHandle) -> String;
    /// The facts of the request's worktree; production reads them with
    /// [`crate::executor::RepoFacts::read`].
    fn facts(&self, repo: &RepoHandle) -> Result<RepoFacts, RejectReason>;
    /// The operation's own part of the plan: its preconditions, expected
    /// values, warnings and affected work. `NotImplemented` until its story.
    fn plan_op(
        &self,
        operation: OperationId,
        args: &OperationArgs,
        repo: &RepoHandle,
        facts: &RepoFacts,
    ) -> Result<OpPlan, PlanError>;
    /// The step that runs a plan whose fingerprint was just checked.
    fn step(&self, plan: &StepPlan<'_>) -> Result<Box<dyn ProtectedStep>, StepError>;
    /// The checks only an agent gets before the plan (layer `mcp` or the `mcp` profile). The
    /// default admits everything; the daemon's backend asks its catalog.
    fn agent_admission(
        &self,
        operation: OperationId,
        args: &OperationArgs,
        repo: &RepoHandle,
    ) -> Result<(), RejectReason> {
        let _ = (operation, args, repo);
        Ok(())
    }
    /// Live sessions of other agents in the request's worktree. The default (nobody) is for
    /// test doubles only; the daemon's backend reads its profile.
    fn live_sessions(&self, repo: &RepoHandle) -> Result<Vec<String>, RejectReason> {
        let _ = repo;
        Ok(Vec::new())
    }
}

/// The repo for a request: over MCP from the caller's working folder and
/// only if allowlisted; otherwise from the folder the client named.
pub fn scope_for(
    backend: &dyn ProtectedBackend,
    channel: RequestChannel,
    named: Option<&Path>,
    caller_cwd: Option<&Path>,
) -> Result<RepoHandle, ScopeError> {
    if channel == RequestChannel::Mcp {
        let cwd = caller_cwd.ok_or(ScopeError::NoWorkingFolder)?;
        let repo = backend.repo_of(cwd)?;
        if !backend.allowlist().allows(&repo.repo_id) {
            return Err(ScopeError::NotAllowlisted);
        }
        return Ok(repo);
    }
    backend.repo_of(named.ok_or(ScopeError::NotObserved)?)
}

/// Over MCP an unattributed requester may not undo or restore, checked
/// before anything is computed (ADR-TMC-005 § 1, TQ-7 → a).
pub fn require_attributed(channel: RequestChannel, is_agent: bool) -> Result<(), ScopeError> {
    if channel == RequestChannel::Mcp && !is_agent {
        return Err(ScopeError::UnattributedOverMcp);
    }
    Ok(())
}

/// A snapshot of the caller's repo, or `None`: an id of another repo is
/// "not found", like an unknown one (SEC-TMC-07).
pub fn snapshot_in(repo: &RepoHandle, snapshot_id: &str) -> Option<SnapshotView> {
    let oplog = repo.oplog.lock().unwrap_or_else(|e| e.into_inner());
    oplog.snapshot(snapshot_id).ok().flatten()
}

/// An operation of the caller's repo, or `None` (SEC-TMC-07).
pub fn operation_in(repo: &RepoHandle, operation_id: &str) -> Option<OperationView> {
    let oplog = repo.oplog.lock().unwrap_or_else(|e| e.into_inner());
    oplog.operation(operation_id).ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::ProfileDirs;
    use crate::timemachine::oplog::{CompleteInfo, NewSnapshot, SnapshotLevel};
    use crate::timemachine::protected::{PriorError, PriorRequest, PriorSnapshot};

    struct NoSnap;
    impl PriorSnapshotter for NoSnap {
        fn prior(&self, _req: &PriorRequest) -> Result<PriorSnapshot, PriorError> {
            Err(PriorError::StoreUnavailable)
        }
    }

    struct Allow(&'static str);
    impl McpAllowlist for Allow {
        fn allows(&self, repo_id: &str) -> bool {
            repo_id == self.0
        }
    }

    struct Backend {
        repos: Vec<RepoHandle>,
        allow: Allow,
    }

    impl ProtectedBackend for Backend {
        fn repo_of(&self, folder: &Path) -> Result<RepoHandle, ScopeError> {
            self.repos
                .iter()
                .find(|r| folder.starts_with(&r.worktree))
                .cloned()
                .ok_or(ScopeError::NotObserved)
        }
        fn write_lock_key(&self, repo: &RepoHandle) -> String {
            repo.repo_id.clone()
        }
        fn facts(&self, _repo: &RepoHandle) -> Result<RepoFacts, RejectReason> {
            Err(RejectReason::RepoIdentityChanged)
        }
        fn plan_op(
            &self,
            _operation: OperationId,
            _args: &OperationArgs,
            _repo: &RepoHandle,
            _facts: &RepoFacts,
        ) -> Result<OpPlan, PlanError> {
            Err(PlanError::NotImplemented)
        }
        fn step(&self, _plan: &StepPlan<'_>) -> Result<Box<dyn ProtectedStep>, StepError> {
            Err(StepError::new("unused"))
        }
        fn allowlist(&self) -> &dyn McpAllowlist {
            &self.allow
        }
    }

    const A: &str = "0a1b2c3d-0000-4000-8000-0000000000aa";
    const B: &str = "0a1b2c3d-0000-4000-8000-0000000000bb";

    fn backend(dirs: &ProfileDirs) -> Backend {
        let handle = |id: &str, wt: &str| RepoHandle {
            repo_id: id.into(),
            worktree: PathBuf::from(wt),
            common_dir: PathBuf::from(wt).join(".git"),
            oplog: Arc::new(Mutex::new(Oplog::open(dirs, id, 1_000).unwrap().0)),
            snapshotter: Arc::new(NoSnap),
        };
        Backend {
            repos: vec![handle(A, "/repos/a"), handle(B, "/repos/b")],
            allow: Allow(A),
        }
    }

    #[test]
    fn mcp_needs_the_callers_folder_and_the_allowlist() {
        let tmp = tempfile::tempdir().unwrap();
        let b = backend(&ProfileDirs::under_root(tmp.path().join("p")));
        let mcp = RequestChannel::Mcp;
        let named = Some(Path::new("/repos/a"));
        // A named folder means nothing over MCP: only the caller's cwd.
        assert_eq!(
            scope_for(&b, mcp, named, None).unwrap_err(),
            ScopeError::NoWorkingFolder
        );
        assert_eq!(
            scope_for(&b, mcp, None, Some(Path::new("/repos/b/src"))).unwrap_err(),
            ScopeError::NotAllowlisted
        );
        assert_eq!(
            scope_for(&b, mcp, None, Some(Path::new("/elsewhere"))).unwrap_err(),
            ScopeError::NotObserved
        );
        let a = scope_for(&b, mcp, None, Some(Path::new("/repos/a/src"))).unwrap();
        assert_eq!(a.repo_id, A);
        // The CLI names its worktree; no allowlist.
        let cli = scope_for(&b, RequestChannel::Cli, Some(Path::new("/repos/b")), None).unwrap();
        assert_eq!(cli.repo_id, B);
        assert!(!NoMcpRepos.allows(A));
        let repos = McpRepos::new([A.to_owned()]);
        assert!(repos.allows(A) && !repos.allows(B));
        repos.set(B, true);
        repos.set(A, false);
        assert_eq!(repos.ids(), [B]);
        assert_eq!(
            require_attributed(mcp, false),
            Err(ScopeError::UnattributedOverMcp)
        );
        assert!(require_attributed(mcp, true).is_ok());
        assert!(require_attributed(RequestChannel::Cli, false).is_ok());
    }

    #[test]
    fn an_id_of_another_repo_is_not_found() {
        let tmp = tempfile::tempdir().unwrap();
        let b = backend(&ProfileDirs::under_root(tmp.path().join("p")));
        let (a, other) = (&b.repos[0], &b.repos[1]);
        let id = {
            let mut log = other.oplog.lock().unwrap();
            let new = NewSnapshot {
                level: SnapshotLevel::Observation,
                worktrees: vec!["/repos/b".into()],
                engine_mark: None,
                cause_operation: None,
                cause_event_seq: None,
            };
            let id = log.begin_snapshot(&new, 1).unwrap();
            log.complete_snapshot(&id, &CompleteInfo::default(), 1)
                .unwrap();
            id
        };
        assert!(snapshot_in(other, &id).is_some());
        assert!(snapshot_in(a, &id).is_none());
        assert!(operation_in(a, &id).is_none());
    }
}
