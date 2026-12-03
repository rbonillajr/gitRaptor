//! The production arm of `create-worktree`: a new branch at the confirmed base's oid, with its
//! worktree at the path the developer's template gives. Nothing is ever reused (branch, case
//! variant, folder prefix or folder), the path is checked when the plan is made, again under the
//! repo's lock and once more in the step right before `git`, and verified after it. A failed
//! step never deletes content: only an empty folder the step itself made is removed.

pub mod site;

use std::path::{Path, PathBuf};

use gitraptor_api::catalog::{
    CreateWorktreeArgs, OperationArgs, OperationId, RejectReason, check_agent_branch,
    sanitized_branch, worktree_path_from_template,
};
use gitraptor_api::untrusted::MAX_UNTRUSTED_NAME_BYTES;
use gitraptor_api::worktree_template::TemplateInput;
// Aliased: the only process this arm builds is the closed `UserOp` of the Git layer.
use gitraptor_git::user_ops::{
    RepoTarget, SessionEnv, UserGitCommand as UserGit, UserOp, rejecting_editor,
};
use gitraptor_git::{Oid, ReaderOptions, RefName, RepoReader};
use gitraptor_policy::guard::plan::PlanShape;
use sha2::{Digest, Sha256};

use self::site::{Site, WorktreeSite};
use super::CommitEnv;
use crate::daemon::{Field, Logger};
use crate::executor::git::run_git;
use crate::executor::new_path::{NewPathError, check_new_worktree_path};
use crate::executor::{Affected, CancelToken, OpPlan, PlanError, RepoFacts, StepPlan};
use crate::timemachine::protected::{
    ProtectedStep, RepoHandle, StepCtx, StepError, StepFailure, StepOutput, StepScope,
};

/// A test's action in the window before `create_dir`.
#[cfg(test)]
pub(crate) type MkdirHook = Box<dyn Fn(&Path)>;

#[cfg(test)]
std::thread_local! {
    /// Called by the step with its path right before `create_dir`, in the thread that runs it:
    /// the window an ancestor swap would use.
    pub(crate) static BEFORE_MKDIR: std::cell::RefCell<Option<MkdirHook>> =
        const { std::cell::RefCell::new(None) };
}

/// The log event of every line of this arm.
const LOG_EVENT: &str = "create-worktree";

/// The first 12 hex of the SHA-256 of `text`: correlates a branch or a path without publishing
/// it.
fn sha12(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The wire name of a reason, for the log's closed vocabulary.
fn reason_word(reason: RejectReason) -> Field {
    let name = serde_json::to_value(reason)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    Field::word(&name)
}

/// A refused plan: the reason and the branch hash only (no operation exists yet).
fn log_refusal(log: Option<&Logger>, branch: &str, reason: RejectReason) {
    if let Some(log) = log {
        log.info(
            LOG_EVENT,
            &[
                ("reason", reason_word(reason)),
                ("branch_sha", Field::id(&sha12(branch))),
            ],
        );
    }
}

fn refused(log: Option<&Logger>, branch: &str, reason: RejectReason) -> PlanError {
    log_refusal(log, branch, reason);
    PlanError::Rejected(reason)
}

fn create_args(args: &OperationArgs) -> Result<&CreateWorktreeArgs, PlanError> {
    match args {
        OperationArgs::CreateWorktree(a) => Ok(a),
        _ => Err(PlanError::NotImplemented),
    }
}

/// Whether `existing` and `wanted` clash as branch names: equal, equal but for ASCII case, or
/// one is a folder prefix of the other (case folded too).
fn clashes(existing: &str, wanted: &str) -> bool {
    let (a, b) = (existing.to_ascii_lowercase(), wanted.to_ascii_lowercase());
    a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
}

/// The path of the new worktree from the site's template, or why it cannot have one.
fn new_path(site: &Site, branch: &str) -> Result<PathBuf, RejectReason> {
    let main_root = site
        .main_root
        .as_deref()
        .ok_or(RejectReason::NewPathRefused)?;
    let (Some(parent), Some(repo)) = (main_root.parent(), main_root.file_name()) else {
        return Err(RejectReason::NewPathRefused);
    };
    let repo = repo.to_str().ok_or(RejectReason::NewPathRefused)?;
    let sanitized = sanitized_branch(branch).map_err(|_| RejectReason::NewPathRefused)?;
    let path = worktree_path_from_template(
        site.template.as_ref(),
        &TemplateInput {
            home: site.home.as_deref(),
            parent,
            repo,
            branch: &sanitized,
        },
    )
    .map_err(|_| RejectReason::NewPathRefused)?;
    // The answer carries the whole path: past the bound it would be cut, so it is refused.
    if path.as_os_str().len() > MAX_UNTRUSTED_NAME_BYTES {
        return Err(RejectReason::NewPathRefused);
    }
    Ok(path)
}

fn path_reason(e: NewPathError) -> RejectReason {
    match e {
        NewPathError::Exists => RejectReason::NewPathExists,
        other => other.reason(),
    }
}

/// The checks only an agent gets, before the plan: the branch rule, the free-space floor and
/// the repo ceiling, each one fail closed.
pub(super) fn agent_admission(
    args: &OperationArgs,
    repo: &RepoHandle,
    site: &dyn WorktreeSite,
) -> Result<(), RejectReason> {
    let Ok(a) = create_args(args) else {
        return Ok(());
    };
    // The branch rule needs nothing from the site, so it holds even when the site cannot be read.
    if check_agent_branch(&a.branch).is_err() {
        let log = site.site(repo).ok().and_then(|s| s.log);
        log_refusal(log.as_ref(), &a.branch, RejectReason::InvalidBranch);
        return Err(RejectReason::InvalidBranch);
    }
    // Without the site neither the floor nor the ceiling can be checked: refused (fail closed).
    let Ok(read) = site.site(repo) else {
        return Err(RejectReason::NewPathRefused);
    };
    let log = read.log.as_ref();
    let refuse = |reason| {
        log_refusal(log, &a.branch, reason);
        Err(reason)
    };
    let path = match new_path(&read, &a.branch) {
        Ok(path) => path,
        Err(reason) => return refuse(reason),
    };
    let Some(existing) = path.ancestors().skip(1).find(|p| p.is_dir()) else {
        return refuse(RejectReason::NewPathRefused);
    };
    if !site.free_space_ok(existing) {
        return refuse(RejectReason::NoFreeSpace);
    }
    match site.agent_worktrees(repo) {
        Ok(count) if count < read.agent_repo_limit => Ok(()),
        _ => refuse(RejectReason::RepoWorktreeLimit),
    }
}

/// The plan: the confirmed base resolved locally, the branch free, and the template's path
/// checked; the canonical path and the base's oid enter the fingerprint.
pub(super) fn plan_op(
    args: &OperationArgs,
    repo: &RepoHandle,
    _facts: &RepoFacts,
    site: &dyn WorktreeSite,
) -> Result<OpPlan, PlanError> {
    let a = create_args(args)?;
    // The explicit path and the cockpit's reuse and seed copy are other stories' behaviour.
    if a.path.is_some() || a.reuse_branch || a.seed_copy {
        return Err(PlanError::NotImplemented);
    }
    let read = site.site(repo)?;
    let log = read.log.as_ref();
    // Outside Unix the step cannot verify the folder it made yet (pending the cross-platform
    // stage): refused before anything, like `commit`.
    if cfg!(not(unix)) {
        return Err(refused(log, &a.branch, RejectReason::GitUnavailable));
    }
    let Some(base) = read.base.as_ref() else {
        return Err(refused(log, &a.branch, RejectReason::BaseUnconfirmed));
    };
    let reader = RepoReader::open(&repo.common_dir, &ReaderOptions::default())
        .map_err(|_| refused(log, &a.branch, RejectReason::RepoIdentityChanged))?;
    // Only the local branch: never a remote-tracking one, never a fetch.
    let base_ref = RefName::new(&format!("refs/heads/{}", base.as_str()))
        .map_err(|_| refused(log, &a.branch, RejectReason::BaseMissing))?;
    let base_oid = match reader.resolve_ref(&base_ref) {
        Ok(Some(oid)) => oid,
        Ok(None) => return Err(refused(log, &a.branch, RejectReason::BaseMissing)),
        Err(_) => return Err(refused(log, &a.branch, RejectReason::RepoIdentityChanged)),
    };
    let branches = reader
        .local_branches()
        .map_err(|_| refused(log, &a.branch, RejectReason::RepoIdentityChanged))?;
    if branches.iter().any(|b| clashes(&b.name, &a.branch)) {
        return Err(refused(log, &a.branch, RejectReason::BranchExists));
    }
    let path = new_path(&read, &a.branch).map_err(|r| refused(log, &a.branch, r))?;
    let canonical = check_new_worktree_path(&path, &read.protected)
        .map_err(|e| refused(log, &a.branch, path_reason(e)))?;
    let canonical_text = canonical
        .to_str()
        .ok_or_else(|| refused(log, &a.branch, RejectReason::NewPathRefused))?
        .to_owned();
    Ok(OpPlan {
        expected: serde_json::json!({ "path": canonical_text, "base_oid": base_oid }),
        warnings: Vec::new(),
        affected: Affected::Nobody,
        other_session: false,
        governed: Some(PlanShape::CreateWorktree {
            branch: format!("refs/heads/{}", a.branch),
            at: base_oid,
        }),
    })
}

/// The step of a checked plan: its path and base come from the plan the executor just checked.
pub(super) fn step(
    env: Option<&CommitEnv>,
    site: Option<&dyn WorktreeSite>,
    plan: &StepPlan<'_>,
) -> Result<Box<dyn ProtectedStep>, StepError> {
    let env = env.ok_or_else(|| StepError::unchanged(StepFailure::Unchanged))?;
    let a = create_args(plan.args).map_err(|_| StepError::unchanged(StepFailure::Unchanged))?;
    let expected = &plan.op_plan.expected;
    let text = |k: &str| expected.get(k).and_then(|v| v.as_str()).map(str::to_owned);
    let (Some(path), Some(base_oid)) = (text("path"), text("base_oid")) else {
        return Err(StepError::unchanged(StepFailure::Unchanged));
    };
    // Without the protected roots the last check cannot be made: nothing runs (fail closed).
    let read = site
        .and_then(|s| s.site(plan.repo).ok())
        .ok_or_else(|| StepError::unchanged(StepFailure::Unchanged))?;
    Ok(Box::new(CreateWorktreeStep {
        env: env.clone(),
        branch: a.branch.clone(),
        path: PathBuf::from(path),
        base_oid,
        common_dir: plan.repo.common_dir.clone(),
        protected: read.protected,
        log: read.log,
        session: plan.session_env.clone(),
        cancel: plan.cancel.clone(),
    }))
}

struct CreateWorktreeStep {
    env: CommitEnv,
    branch: String,
    path: PathBuf,
    base_oid: String,
    common_dir: PathBuf,
    protected: Vec<PathBuf>,
    log: Option<Logger>,
    session: SessionEnv,
    cancel: CancelToken,
}

/// `(dev, inode)` of what is at `path`, never followed.
#[cfg(unix)]
fn identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .ok()
        .filter(std::fs::Metadata::is_dir)
        .map(|m| (m.dev(), m.ino()))
}

/// No identity outside Unix yet: the plan never reaches the step there.
#[cfg(not(unix))]
fn identity(_path: &Path) -> Option<(u64, u64)> {
    None
}

impl CreateWorktreeStep {
    fn log(&self, ctx: &StepCtx<'_>, reason: &'static str) {
        if let Some(log) = &self.log {
            log.info(
                LOG_EVENT,
                &[
                    ("operation_id", Field::id(ctx.operation_id())),
                    ("reason", Field::Text(reason)),
                    ("branch_sha", Field::id(&sha12(&self.branch))),
                    ("path_sha", Field::id(&sha12(&self.path.to_string_lossy()))),
                ],
            );
        }
    }

    fn fail(&self, ctx: &StepCtx<'_>, reason: &'static str, error: StepError) -> StepError {
        self.log(ctx, reason);
        error
    }

    /// The new folder is the one the step made, and its `.git` points into the repo's
    /// worktrees.
    fn verified(&self, made: (u64, u64)) -> bool {
        if !self.resolves_to_plan() || identity(&self.path) != Some(made) {
            return false;
        }
        let dot_git = self.path.join(".git");
        let regular = std::fs::symlink_metadata(&dot_git).is_ok_and(|m| m.file_type().is_file());
        if !regular {
            return false;
        }
        let worktrees = self.common_dir.join("worktrees");
        std::fs::read_to_string(&dot_git).is_ok_and(|text| {
            text.lines()
                .find_map(|l| l.strip_prefix("gitdir: "))
                .map(|p| PathBuf::from(p.trim()))
                .is_some_and(|p| {
                    let p = std::fs::canonicalize(&p).unwrap_or(p);
                    p.starts_with(&worktrees)
                })
        })
    }

    /// The planned path resolves to itself and stays out of every protected root. `lstat` does
    /// not follow the last component but does resolve its parents, so an ancestor swapped for a
    /// link after the last check is only seen here.
    fn resolves_to_plan(&self) -> bool {
        let Ok(canonical) = std::fs::canonicalize(&self.path) else {
            return false;
        };
        canonical == self.path
            && !self.protected.iter().any(|root| {
                let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
                canonical.starts_with(&root)
            })
    }

    /// Whether the branch exists now.
    fn branch_exists(&self) -> bool {
        let Ok(reader) = RepoReader::open(&self.common_dir, &ReaderOptions::default()) else {
            return true;
        };
        RefName::new(&format!("refs/heads/{}", self.branch))
            .ok()
            .is_none_or(|name| !matches!(reader.resolve_ref(&name), Ok(None)))
    }
}

impl ProtectedStep for CreateWorktreeStep {
    fn subtype(&self) -> &str {
        OperationId::CreateWorktree.as_str()
    }

    /// The new worktree does not exist yet, so only the new ref is declared.
    fn scope(&self) -> StepScope {
        StepScope {
            worktrees: Vec::new(),
            refs: vec![format!("refs/heads/{}", self.branch)],
        }
    }

    fn run(&mut self, ctx: &mut StepCtx<'_>) -> Result<StepOutput, StepError> {
        let unchanged = || StepError::unchanged(StepFailure::Unchanged);
        // The last check, right before `git`: whatever appeared since the plan stops it here.
        match check_new_worktree_path(&self.path, &self.protected) {
            Ok(canonical) if canonical == self.path => {}
            _ => return Err(self.fail(ctx, "path-refused", unchanged())),
        }
        let branch = RefName::new(&self.branch).map_err(|_| unchanged())?;
        let start = Oid::from_hex(&self.base_oid).ok_or_else(unchanged)?;
        let op = UserOp::WorktreeAdd {
            branch,
            path: self.path.clone(),
            start,
        };
        let target = RepoTarget {
            git_dir: self.common_dir.clone(),
            work_tree: None,
        };
        let cmd = UserGit::new(
            &self.env.git,
            &target,
            &op,
            None,
            &self.session,
            &rejecting_editor(None),
            self.env.home.as_deref(),
        )
        .map_err(|_| unchanged())?;
        #[cfg(test)]
        BEFORE_MKDIR.with(|hook| {
            if let Some(hook) = hook.borrow().as_ref() {
                hook(&self.path);
            }
        });
        // Not recursive, fails on anything there (a link too) and never follows one.
        if std::fs::create_dir(&self.path).is_err() {
            return Err(self.fail(ctx, "mkdir-failed", unchanged()));
        }
        let Some(made) = identity(&self.path) else {
            return Err(self.fail(ctx, "mkdir-failed", StepError::new("the new folder moved")));
        };
        // The folder made must be the planned one: an ancestor swapped for a link since the last
        // check would put it (and Git's worktree) somewhere else. Only that empty folder goes.
        if !self.resolves_to_plan() {
            if identity(&self.path) == Some(made) {
                let _ = std::fs::remove_dir(&self.path);
            }
            let error = if identity(&self.path).is_none() {
                unchanged()
            } else {
                StepError::new("the new folder is not at the planned path")
            };
            return Err(self.fail(ctx, "post-check-failed", error));
        }
        let ran = run_git(ctx, cmd, &self.cancel.clone());
        let ok = matches!(&ran, Ok(r) if r.status.success());
        if !ok {
            // Only the empty folder this step made goes; content never does.
            if identity(&self.path) == Some(made) {
                let _ = std::fs::remove_dir(&self.path);
            }
            let clean = std::fs::symlink_metadata(&self.path).is_err() && !self.branch_exists();
            let forced = matches!(&ran, Ok(r) if r.forced);
            let error = if clean && !forced {
                unchanged()
            } else {
                StepError::new("git worktree add failed")
            };
            return Err(self.fail(ctx, "git-failed", error));
        }
        if !self.verified(made) {
            return Err(self.fail(
                ctx,
                "post-check-failed",
                StepError::new("the new worktree is not the folder the step made"),
            ));
        }
        self.log(ctx, "created");
        Ok(StepOutput {
            changed_refs: vec![format!("refs/heads/{}", self.branch)],
            created_worktree: Some(self.path.clone()),
            ..StepOutput::default()
        })
    }
}
