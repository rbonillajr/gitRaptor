//! The protected operation: the only way GitRaptor modifies a repo
//! (ADR-TMC-004 § 1, BR-TMC-CONS-001, TS-TMC-004).
//!
//! (1) intent in the oplog with the requester frozen, (2) guaranteed prior
//! snapshot of the scope within a deadline, (3) `prior-snapshot` and
//! `ready`, (4) the step, (5) `finished` or `interrupted`. Without a valid
//! prior snapshot the step never runs and the repo does not change.
//!
//! The step is a [`ProtectedStep`]: the user-operation executor of
//! F-001-02/05 and the applier of TS-TMC-003 implement it. Neither is built
//! here. A step cannot write the oplog: it only annotates its own progress
//! and the children it starts through [`StepCtx`].

pub mod backend;
pub mod challenge;
pub mod scope;

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gitraptor_api::timemachine::PriorFailure;

use crate::channel::marks::ExecutorMarks;
use crate::channel::peer::ProcSource;
use crate::channel::requester::Who;
use crate::detect::daemon_writes::{DaemonWrites, WriteWindow};
use crate::executor::PlanBinding;
use crate::profile::ProfileDirs;
use crate::timemachine::chaos;
use crate::timemachine::oplog::{
    Channel, NewOperation, OperationKind, OperationTransition, Oplog, Scope, Target,
};
use crate::timemachine::store::{
    CaptureError, CaptureRequest, SnapshotStore, ValidityGuard, WorktreeScope,
};
use gitraptor_policy::guard::plan::Expected;

pub use backend::{
    DaemonBackend, OperationCatalog, OperationsWiring, SnapshotterLayer, TimeMachineBackend,
    TmRepos,
};
pub use challenge::{Binding, CHALLENGE_TTL, ChallengeBook, ChallengeError, plan_hash};
pub use scope::{McpAllowlist, McpRepos, NoMcpRepos, ProtectedBackend, RepoHandle, ScopeError};

/// Default deadline of the prior snapshot.
pub const DEFAULT_PRIOR_DEADLINE: Duration = Duration::from_secs(10);

/// What the prior snapshot must cover.
#[derive(Debug, Clone)]
pub struct PriorRequest {
    pub operation_id: String,
    /// Any worktree of the repo.
    pub repo: PathBuf,
    /// Every worktree of the operation's scope.
    pub worktrees: Vec<PathBuf>,
    pub engine_mark: Option<i64>,
    /// Checked at the capture's validity point with the rest of its guard: the intent's mark
    /// still holds. `None`: no engine to confirm it with (doubles).
    pub still_valid: Option<PriorGuard>,
}

/// The guard of a prior, so a request that carries one can still be printed.
#[derive(Clone)]
pub struct PriorGuard(pub ValidityGuard);

impl std::fmt::Debug for PriorGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PriorGuard")
    }
}

/// Detail of a prior aborted because the intent's mark did not hold at its validity point.
const PRIOR_DISCARDED: &str = "the intent's mark moved before the prior was read";

/// A completed prior snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriorSnapshot {
    pub snapshot_id: String,
    pub fast_path: bool,
}

/// Why the prior snapshot did not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PriorError {
    NoSpace,
    StoreUnavailable,
    /// The intent's mark did not hold at the validity point: nothing was kept.
    Discarded,
    Failed(String),
}

/// Takes the guaranteed prior snapshot.
pub trait PriorSnapshotter: Send + Sync {
    fn prior(&self, req: &PriorRequest) -> Result<PriorSnapshot, PriorError>;
}

/// `ENOSPC` and `EDQUOT`.
pub(crate) fn is_no_space(e: &std::io::Error) -> bool {
    #[cfg(target_os = "macos")]
    const CODES: &[i32] = &[28, 69];
    #[cfg(target_os = "linux")]
    const CODES: &[i32] = &[28, 122];
    #[cfg(windows)]
    const CODES: &[i32] = &[39, 112]; // ERROR_HANDLE_DISK_FULL, ERROR_DISK_FULL
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    const CODES: &[i32] = &[28];
    e.raw_os_error().is_some_and(|c| CODES.contains(&c))
}

impl From<CaptureError> for PriorError {
    fn from(e: CaptureError) -> Self {
        use gitraptor_git::tm_write::store::StoreError;
        match e {
            CaptureError::Io(io) | CaptureError::Store(StoreError::Io(io)) if is_no_space(&io) => {
                Self::NoSpace
            }
            CaptureError::Store(StoreError::Untrusted(_) | StoreError::Corrupt(_)) => {
                Self::StoreUnavailable
            }
            CaptureError::Discarded => Self::Discarded,
            other => Self::Failed(other.to_string()),
        }
    }
}

/// The production snapshotter: the repo's store, at level
/// `guaranteed-prior` (ADR-TMC-004 § 1), with the profile's credentials
/// option read on every prior (BR-TMC-CONS-002).
pub struct StoreSnapshotter {
    pub store: Arc<SnapshotStore>,
    pub oplog: Arc<Mutex<Oplog>>,
    pub profile: ProfileDirs,
    /// The repo's canonical common directory, from the registry: the capture reads refs from it
    /// and opens a worktree only if the repo registers and owns it (#223 I-03).
    pub common_dir: PathBuf,
}

impl PriorSnapshotter for StoreSnapshotter {
    fn prior(&self, req: &PriorRequest) -> Result<PriorSnapshot, PriorError> {
        let registered = registered_worktrees(&self.common_dir).unwrap_or_default();
        let worktrees = req
            .worktrees
            .iter()
            .enumerate()
            .map(|(i, path)| WorktreeScope {
                key: worktree_key(&registered, path, i),
                path: path.clone(),
                hint: None,
            })
            .collect();
        let capture = CaptureRequest {
            level: crate::timemachine::oplog::SnapshotLevel::GuaranteedPrior,
            common_dir: self.common_dir.clone(),
            worktrees,
            engine_mark: req.engine_mark,
            cause_operation: Some(req.operation_id.clone()),
            cause_event_seq: None,
            include_credentials: crate::profile::settings::include_credential_files(&self.profile),
            echo_settled: None,
            still_valid: req.still_valid.as_ref().map(|g| g.0.clone()),
            give_way: None,
        };
        let out = self.store.capture(&self.oplog, &capture)?;
        Ok(PriorSnapshot {
            snapshot_id: out.snapshot_id,
            fast_path: out.fast_path,
        })
    }
}

/// Every worktree of the repo whose common directory is `common_dir`: canonical root and, for a
/// linked one, its name under `.git/worktrees/`. Read from the common directory only, never
/// from a worktree's `.git` ([`crate::observe::registered_worktrees`], #223 I-03).
pub(crate) fn registered_worktrees(
    common_dir: &Path,
) -> Result<Vec<(PathBuf, Option<String>)>, gitraptor_git::ReadError> {
    crate::observe::registered_worktrees(common_dir)
}

pub(crate) fn canonical(path: &Path) -> PathBuf {
    // Drive form on Windows, as the observed roots are kept and the applier requires.
    gitraptor_git::paths::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// A key under `wt/` that stays the same for the same worktree from one
/// snapshot to the next, so its incremental state and the fast path are kept
/// (ADR-TMC-006 § 5): `main`, or `wt-<name>` for a linked worktree. Falls
/// back to the position when the name is not a valid key.
pub(crate) fn worktree_key(
    registered: &[(PathBuf, Option<String>)],
    path: &Path,
    i: usize,
) -> String {
    let path = canonical(path);
    let key = match registered.iter().find(|(p, _)| *p == path) {
        Some((_, None)) => Some("main".to_owned()),
        Some((_, Some(id))) => Some(format!("wt-{id}")),
        None => None,
    };
    key.filter(|k| {
        k.len() <= 64
            && k.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    })
    .unwrap_or_else(|| format!("wt{i}"))
}

/// What a step reports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepOutput {
    /// Refs the step moved (names from the repo: untrusted).
    pub changed_refs: Vec<String>,
    /// How the operation ended when it is not plainly done (e.g. `stopped`
    /// with an operation in progress); `None` is `done`.
    pub outcome: Option<gitraptor_api::catalog::OperationOutcome>,
    /// Git's output, sanitized by the client; only layer `cockpit` gets it.
    pub git_output: Option<String>,
    /// The commit the step made, read under the repo's lock (`commit` only).
    pub new_commit: Option<NewCommit>,
    /// The canonical path of the worktree the step made (`create-worktree` only).
    pub created_worktree: Option<std::path::PathBuf>,
}

/// The commit a step made, read under the repo's lock. Paths are repo text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCommit {
    /// Full hex of the new commit.
    pub oid: String,
    /// Its paths against its parent (or the empty tree), at most the reported maximum.
    pub paths: Vec<String>,
    /// Every path of the commit, before the cut.
    pub total: usize,
}

/// How a failed step left the repo.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StepFailure {
    /// It may have changed something: the prior undoes it.
    #[default]
    Changed,
    /// Nothing changed (the branch tip did not move and the index is as it was).
    Unchanged,
    /// The time limit interrupted it before anything changed.
    TimeLimit,
}

/// Why a step failed or refused to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepError {
    pub message: String,
    pub failure: StepFailure,
}

impl StepError {
    /// A failure that may have changed the repo.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            failure: StepFailure::Changed,
        }
    }

    /// A failure that left the repo as it was: `stop` is `Unchanged` or `TimeLimit`.
    pub fn unchanged(stop: StepFailure) -> Self {
        let message = match stop {
            StepFailure::TimeLimit => "the time limit stopped it before it changed anything",
            _ => "it did not change anything",
        };
        Self {
            message: message.to_owned(),
            failure: stop,
        }
    }
}

/// What an operation touches besides the worktree it was asked for
/// (ADR-TMC-002 § 5, ADR-TMC-007 § 2): a merge with its base checked out in
/// another worktree, for example. The prior snapshot covers every worktree
/// here; the refs are recorded in the oplog (the snapshot always holds every
/// branch).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepScope {
    /// Roots of other worktrees of the same repo.
    pub worktrees: Vec<PathBuf>,
    /// Full ref names the operation moves or deletes.
    pub refs: Vec<String>,
}

/// The execution of a protected operation: a catalog operation of the
/// user-operation executor or the Time Machine applier.
pub trait ProtectedStep: Send {
    /// Subtype recorded in the oplog (e.g. `checkout`).
    fn subtype(&self) -> &str;
    /// The scope the operation declares beyond the requested worktree. No
    /// default: every operation must say what it touches (NFR-01).
    fn scope(&self) -> StepScope;
    fn run(&mut self, ctx: &mut StepCtx<'_>) -> Result<StepOutput, StepError>;
    /// The Time Machine applier annotates its own steps and its close from
    /// `ready` (ADR-TMC-002 § 3, TS-TMC-003): the protected operation then
    /// neither annotates `applying` before it nor closes after it, unless
    /// the step left the operation open. Every other step keeps the default.
    fn self_annotated(&self) -> bool {
        false
    }
}

/// A child process the step started, marked for the channel (DEP-MCP-3).
#[derive(Debug)]
pub struct MarkedChild {
    pub child: Child,
    pub pid: u32,
    /// The daemon's write window over the child's folder (ADR-GRP-012, amendment 2026-11-09):
    /// open from before the launch until this is waited for or dropped.
    _write_window: Option<WriteWindow>,
}

/// What a step may do besides its own work.
pub struct StepCtx<'a> {
    operation_id: &'a str,
    /// The transitions of the plan every child is registered with.
    registered: Arc<[Expected]>,
    prior_snapshot_id: &'a str,
    who: &'a Who,
    channel: Channel,
    stopping: &'a AtomicBool,
    oplog: &'a Mutex<Oplog>,
    marks: &'a ExecutorMarks,
    procs: &'a dyn ProcSource,
    step: u32,
}

impl StepCtx<'_> {
    pub fn operation_id(&self) -> &str {
        self.operation_id
    }

    pub fn prior_snapshot_id(&self) -> &str {
        self.prior_snapshot_id
    }

    pub fn requester(&self) -> &Who {
        self.who
    }

    pub fn channel(&self) -> Channel {
        self.channel
    }

    /// The oplog, for the Time Machine applier only (it annotates its own
    /// steps, locks and close).
    pub(crate) fn oplog(&self) -> &Mutex<Oplog> {
        self.oplog
    }

    /// The daemon is stopping: finish the current step and return.
    pub fn should_stop(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    /// Annotates the next step before running it (ADR-TMC-002 § 3).
    pub fn applying(&mut self) -> Result<u32, StepError> {
        self.step += 1;
        lock(self.oplog)
            .advance_operation(
                self.operation_id,
                OperationTransition::Applying { step: self.step },
                now_ms(),
            )
            .map_err(|e| StepError::new(format!("oplog: {e}")))?;
        Ok(self.step)
    }

    /// Starts a child in its own process group, marked as started by this
    /// operation and annotated in the journal. If its identity cannot be
    /// read it is killed: an unmarked child must not run (fail-closed). A
    /// child that already ended is not running: it is annotated without an
    /// identity and its status stands.
    pub fn spawn(&mut self, cmd: &mut Command) -> std::io::Result<MarkedChild> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        // A child without its own folder runs in the daemon's.
        let cwd = cmd
            .get_current_dir()
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok());
        let transitions = Arc::clone(&self.registered);
        self.spawn_registered(|| cmd.spawn(), transitions, cwd.as_deref())
    }

    /// Like [`Self::spawn`] for a launch the caller builds (the opaque user
    /// operations of `crates/git`, which set their own process group). The
    /// start barrier is open while `launch` runs and until the child is
    /// marked (I-02). `cwd` is the folder the child runs in, for the daemon's write window.
    pub fn spawn_with(
        &mut self,
        launch: impl FnOnce() -> std::io::Result<Child>,
        cwd: &Path,
    ) -> std::io::Result<MarkedChild> {
        let transitions = Arc::clone(&self.registered);
        self.spawn_registered(launch, transitions, Some(cwd))
    }

    /// [`Self::spawn_with`] for a child that makes its own transitions besides the plan's (the
    /// abort of an atomic rebase moves the branch back): it inherits the plan's decision for
    /// those too.
    pub fn spawn_with_transitions(
        &mut self,
        launch: impl FnOnce() -> std::io::Result<Child>,
        transitions: &[Expected],
        cwd: &Path,
    ) -> std::io::Result<MarkedChild> {
        let all: Vec<Expected> = self.registered.iter().chain(transitions).cloned().collect();
        self.spawn_registered(launch, Arc::from(all), Some(cwd))
    }

    /// The child is marked with its identity and its transitions in one critical section, before
    /// the start barrier drops: a hook that waited for it finds both.
    ///
    /// Every child of a step may move a ref or `HEAD`: a write window of the daemon over `cwd`
    /// opens before the launch and lives in the [`MarkedChild`] (ADR-GRP-012, amendment
    /// 2026-11-09). Without a known folder there is no repo to cover.
    fn spawn_registered(
        &mut self,
        launch: impl FnOnce() -> std::io::Result<Child>,
        transitions: Arc<[Expected]>,
        cwd: Option<&Path>,
    ) -> std::io::Result<MarkedChild> {
        let write_window = cwd.map(|c| DaemonWrites::global().begin(c));
        let pending = self.marks.begin_spawn();
        let mut child = launch()?;
        let pid = child.id();
        let start_us = match self.procs.read(pid) {
            Ok(info) => {
                self.marks.add_child(
                    self.operation_id,
                    pid,
                    info.start_us,
                    info.pgid,
                    transitions,
                );
                Some(info.start_us)
            }
            // A fast child (a `git reset` in a small repo) can end before it is read when the
            // daemon is slow to get the CPU back: an ended process has no identity to read
            // (a zombie on macOS), and it was failed as `changed` after it had done its work
            // (CI, run 40998734487). A mark only tells a running process apart (a hook's
            // ancestor), so an ended child needs none: `try_wait` keeps its status for `wait`.
            Err(_) if matches!(child.try_wait(), Ok(Some(_))) => None,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(std::io::Error::other("child identity unreadable"));
            }
        };
        drop(pending);
        let _ = lock(self.oplog).record_child_started(self.operation_id, pid, start_us, now_ms());
        Ok(MarkedChild {
            child,
            pid,
            _write_window: write_window,
        })
    }

    /// Annotates the end of a marked child the caller waited for itself.
    pub fn child_ended(&mut self, pid: u32) {
        let _ = lock(self.oplog).record_child_ended(self.operation_id, pid, now_ms());
    }

    /// Waits for a marked child and annotates its end.
    pub fn wait(&mut self, mut marked: MarkedChild) -> std::io::Result<std::process::ExitStatus> {
        let status = marked.child.wait()?;
        let _ = lock(self.oplog).record_child_ended(self.operation_id, marked.pid, now_ms());
        Ok(status)
    }
}

fn lock(oplog: &Mutex<Oplog>) -> std::sync::MutexGuard<'_, Oplog> {
    oplog.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> i64 {
    crate::daemon::now_ms()
}

/// A protected operation to run.
#[derive(Debug, Clone)]
pub struct ProtectedRequest {
    pub kind: OperationKind,
    pub scope: Scope,
    /// Root of each worktree in the scope, for the prior snapshot.
    pub worktree_paths: Vec<PathBuf>,
    pub who: Who,
    pub channel: Channel,
    pub confirmed: bool,
    pub target: Target,
    pub warnings: Vec<String>,
    pub engine_mark: i64,
    /// The allowed plan of a governed operation: its children inherit its decision while they
    /// make its registered transitions.
    pub binding: Option<Arc<PlanBinding>>,
}

impl ProtectedRequest {
    /// A protected operation of kind `Protected` for `step` on `repo`: the
    /// requested worktree plus the scope the step declares (ADR-TMC-001
    /// § 1). Every declared worktree must be a registered worktree of the
    /// same repo; otherwise nothing is recorded and nothing runs.
    pub fn for_step(
        repo: &RepoHandle,
        step: &dyn ProtectedStep,
        who: Who,
        channel: Channel,
        engine_mark: i64,
    ) -> Result<Self, ScopeError> {
        let declared = step.scope();
        let mut worktree_paths = vec![repo.worktree.clone()];
        if !declared.worktrees.is_empty() {
            let registered =
                registered_worktrees(&repo.common_dir).map_err(|_| ScopeError::ForeignWorktree)?;
            for wt in declared.worktrees {
                let wt = canonical(&wt);
                if !registered.iter().any(|(p, _)| *p == wt) {
                    return Err(ScopeError::ForeignWorktree);
                }
                if !worktree_paths.contains(&wt) {
                    worktree_paths.push(wt);
                }
            }
        }
        Ok(Self {
            kind: OperationKind::Protected,
            scope: Scope {
                worktrees: worktree_paths
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect(),
                refs: declared.refs,
            },
            worktree_paths,
            who,
            channel,
            confirmed: false,
            target: Target::None,
            warnings: Vec::new(),
            engine_mark,
            binding: None,
        })
    }
}

/// A finished protected operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectedOutcome {
    pub operation_id: String,
    pub prior: PriorSnapshot,
    pub output: StepOutput,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtectedError {
    /// The prior snapshot failed: the step did not run, the repo did not
    /// change. `operation_id` is the aborted record, when one was written.
    Prior {
        reason: PriorFailure,
        operation_id: Option<String>,
        detail: Option<String>,
        /// The intent's mark did not hold at the prior's validity point: worth taking the mark
        /// again, the repo was not touched.
        discarded: bool,
    },
    /// The oplog could not record the intent: nothing ran.
    Oplog(String),
    /// The step ran and failed: the operation is `interrupted` and its
    /// prior snapshot can undo it.
    Step {
        operation_id: String,
        message: String,
        /// How the step left the repo.
        failure: StepFailure,
    },
}

impl ProtectedError {
    /// Whether the prior was discarded because the intent's mark did not hold: worth taking the
    /// mark again, the repo was not touched.
    pub fn prior_discarded(&self) -> bool {
        matches!(
            self,
            Self::Prior {
                discarded: true,
                ..
            }
        )
    }
}

/// Runs protected operations on one repo.
pub struct ProtectedOperation<'a> {
    pub oplog: &'a Arc<Mutex<Oplog>>,
    pub snapshotter: Arc<dyn PriorSnapshotter>,
    pub marks: &'a Arc<ExecutorMarks>,
    pub procs: &'a dyn ProcSource,
    /// Set when the daemon starts stopping.
    pub stopping: &'a AtomicBool,
    pub deadline: Duration,
    /// The intent's mark confirmed at the prior's validity point; `None` when there is no engine.
    pub prior_valid: Option<ValidityGuard>,
}

impl ProtectedOperation<'_> {
    pub fn run(
        &self,
        req: &ProtectedRequest,
        step: &mut dyn ProtectedStep,
    ) -> Result<ProtectedOutcome, ProtectedError> {
        // An undo records a subtype only when it is selective (an undo by agent): the stack
        // reads its barrier from it.
        let subtype = match req.kind {
            OperationKind::Protected => Some(step.subtype().to_owned()),
            OperationKind::Undo if step.subtype() == super::oplog::SELECTIVE_UNDO_SUBTYPE => {
                Some(step.subtype().to_owned())
            }
            _ => None,
        };
        let new = NewOperation {
            kind: req.kind,
            subtype,
            scope: req.scope.clone(),
            requester: req.who.requester.clone(),
            channel: req.channel,
            confirmed: req.confirmed,
            target: req.target.clone(),
            warnings: req.warnings.clone(),
            engine_mark: req.engine_mark,
        };
        // (1) Intent: every request is recorded, even one the daemon is
        // stopping for.
        let operation_id = lock(self.oplog)
            .record_operation(&new, now_ms())
            .map_err(|e| ProtectedError::Oplog(e.to_string()))?;
        chaos::crash_point(chaos::OPERATION_INTENT);
        let abort_as = |reason: PriorFailure, detail: Option<String>, discarded: bool| {
            let text = match &detail {
                Some(d) => format!("{}: {d}", failure_text(reason)),
                None => failure_text(reason).to_owned(),
            };
            let _ = lock(self.oplog).advance_operation(
                &operation_id,
                OperationTransition::Aborted { reason: &text },
                now_ms(),
            );
            ProtectedError::Prior {
                reason,
                operation_id: Some(operation_id.clone()),
                detail,
                discarded,
            }
        };
        let abort = |reason: PriorFailure, detail: Option<String>| abort_as(reason, detail, false);
        if self.stopping.load(Ordering::SeqCst) {
            return Err(abort(PriorFailure::DaemonStopping, None));
        }

        // (2) Prior snapshot within the deadline. A late capture stays as a
        // point of the timeline, never as this operation's prior.
        let prior_req = PriorRequest {
            operation_id: operation_id.clone(),
            repo: req.worktree_paths.first().cloned().unwrap_or_default(),
            worktrees: req.worktree_paths.clone(),
            engine_mark: Some(req.engine_mark),
            still_valid: self.prior_valid.clone().map(PriorGuard),
        };
        let (tx, rx) = mpsc::sync_channel(1);
        let snapshotter = Arc::clone(&self.snapshotter);
        // The user waits for the prior: UserInitiated, set explicitly rather than inherited.
        let spawned = crate::work_class::spawn_unpooled(
            crate::work_class::WorkClass::UserInitiated,
            "raptor-prior",
            move || {
                let _ = tx.send(snapshotter.prior(&prior_req));
            },
        );
        if spawned.is_err() {
            return Err(abort(PriorFailure::CaptureFailed, Some("no thread".into())));
        }
        let prior = match rx.recv_timeout(self.deadline) {
            Ok(Ok(prior)) => prior,
            Ok(Err(PriorError::NoSpace)) => return Err(abort(PriorFailure::NoSpace, None)),
            Ok(Err(PriorError::StoreUnavailable)) => {
                return Err(abort(PriorFailure::StoreUnavailable, None));
            }
            Ok(Err(PriorError::Discarded)) => {
                return Err(abort_as(
                    PriorFailure::CaptureFailed,
                    Some(PRIOR_DISCARDED.to_owned()),
                    true,
                ));
            }
            Ok(Err(PriorError::Failed(d))) => {
                return Err(abort(PriorFailure::CaptureFailed, Some(d)));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err(abort(PriorFailure::Timeout, None));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(abort(
                    PriorFailure::CaptureFailed,
                    Some("snapshot worker died".into()),
                ));
            }
        };

        // (3) The prior snapshot is recorded; then ready, unless stopping.
        let advanced = lock(self.oplog).advance_operation(
            &operation_id,
            OperationTransition::PriorSnapshot {
                snapshot_id: &prior.snapshot_id,
            },
            now_ms(),
        );
        if let Err(e) = advanced {
            return Err(abort(PriorFailure::CaptureFailed, Some(e.to_string())));
        }
        chaos::crash_point(chaos::OPERATION_PRIOR);
        if self.stopping.load(Ordering::SeqCst) {
            return Err(abort(PriorFailure::DaemonStopping, None));
        }
        lock(self.oplog)
            .advance_operation(&operation_id, OperationTransition::Ready, now_ms())
            .map_err(|e| abort(PriorFailure::CaptureFailed, Some(e.to_string())))?;
        chaos::crash_point(chaos::OPERATION_READY);

        // (4) The step, with its children marked until the operation closes. The opening is on
        // the clock of the start times the marks compare it with.
        let _marks = self.marks.open(
            &operation_id,
            &req.who,
            crate::channel::peer::proc_clock_us(),
            req.binding.clone(),
        );
        let registered: Arc<[Expected]> = req
            .binding
            .as_ref()
            .map_or_else(|| Arc::from(Vec::new()), |b| Arc::clone(&b.registered));
        let mut ctx = StepCtx {
            operation_id: &operation_id,
            registered,
            prior_snapshot_id: &prior.snapshot_id,
            who: &req.who,
            channel: req.channel,
            stopping: self.stopping,
            oplog: self.oplog,
            marks: self.marks,
            procs: self.procs,
            step: 0,
        };
        let result = if step.self_annotated() {
            step.run(&mut ctx)
        } else {
            ctx.applying().and_then(|_| step.run(&mut ctx))
        };

        // (5) Record the end, unless the step already closed it.
        let end = if result.is_ok() {
            OperationTransition::Finished
        } else {
            OperationTransition::Interrupted
        };
        let closed = {
            let mut log = lock(self.oplog);
            let open = !step.self_annotated()
                || log
                    .operation(&operation_id)
                    .ok()
                    .flatten()
                    .is_none_or(|op| !op.state.is_terminal());
            if open {
                log.advance_operation(&operation_id, end, now_ms())
            } else {
                Ok(())
            }
        };
        match (result, closed) {
            (Ok(output), Ok(())) => Ok(ProtectedOutcome {
                operation_id,
                prior,
                output,
            }),
            (Ok(_), Err(e)) => Err(ProtectedError::Step {
                operation_id,
                message: format!("oplog: {e}"),
                failure: StepFailure::Changed,
            }),
            (Err(e), _) => Err(ProtectedError::Step {
                operation_id,
                message: e.message,
                failure: e.failure,
            }),
        }
    }
}

pub fn failure_text(reason: PriorFailure) -> &'static str {
    match reason {
        PriorFailure::NoSpace => "no space for the prior snapshot",
        PriorFailure::StoreUnavailable => "snapshot store unavailable",
        PriorFailure::Timeout => "prior snapshot timed out",
        PriorFailure::DaemonStopping => "the daemon is stopping",
        PriorFailure::CaptureFailed => "prior snapshot failed",
    }
}

#[cfg(test)]
mod tests;
