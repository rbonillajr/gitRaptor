//! The user-operation executor of the daemon (ADR-CKP-002, TS-CKP-002).
//!
//! The only way the TUI and the MCP write to a repo: an operation of the catalog
//! ([`gitraptor_api::catalog`]) in two phases.
//!
//! - **Prepare** ([`Executor::prepare`]) has no effects and writes no oplog entry. It checks the
//!   requester and its [`Layer`], the arguments, the common preconditions ([`facts`]) and the
//!   operation's own ones (its story, through [`ProtectedBackend::plan_op`]), the base permission
//!   rule, and builds the plan: a random `plan_id` bound to the connection and the requester,
//!   a SHA-256 fingerprint that includes the requester, the layer and the catalog version, the
//!   warnings, a preview of the Guardrails decision and, when the plan touches another actor's
//!   work, a one-use confirmation challenge bound to the fingerprint.
//! - **Run** ([`Executor::run`]) takes the plan (it is consumed by any attempt), checks the
//!   warnings and the challenge, waits in the repo's write-lock queue ([`crate::repo_lock`],
//!   shared with the Time Machine applier), resolves the requester again, rebuilds the plan and
//!   compares identity and fingerprint, takes the decision that counts, and only then enters the
//!   protected operation (intent, guaranteed prior snapshot, step, record).
//!
//! A caller that descends from a child of the executor is refused before any lock (H-01). The
//! executor launches `git` only through [`git::run_git`], which is the only user of the
//! invocation of user operations of `crates/git`.

pub mod facts;
pub mod gate;
pub mod git;
pub mod new_path;
pub mod ops;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use gitraptor_api::Actor;
use gitraptor_api::Untrusted;
use gitraptor_api::catalog::{
    CATALOG_VERSION, DecisionView, Diagnostic, Layer, MAX_PLANS_PER_CONNECTION,
    MAX_QUEUED_PER_REPO, MCP_TIME_LIMIT_MS, OperationArgs, OperationEventData, OperationId,
    OperationOutcome, PLAN_TTL_MS, PrepareParams, RejectReason, RunParams, WarningCode, entry,
};
use gitraptor_api::messages::RefusalReason;
use gitraptor_api::timemachine::{RequestChannel, ResolvedVia};
use gitraptor_git::user_ops::{SessionEnv, validate_session_env};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub use facts::{RepoFacts, check_common};
pub use gate::{
    GateDecision, GateRequest, GuardrailsGate, NoGuardrails, PlanBinding, PlanClose, Verdict,
};
pub use git::{CancelToken, GitRun, Interrupt, TimeLimit, run_git, run_git_with};
pub use new_path::{NewPathError, check_new_worktree_path};

use crate::channel::marks::ExecutorMarks;
use crate::channel::peer::ProcSource;
use crate::channel::requester::{Resolution, Who};
use crate::repo_lock::{self, QueueError};
use crate::timemachine::manual::{ManualAsk, ManualCaptured, ManualError};
use crate::timemachine::oplog::Channel;
use crate::timemachine::protected::{
    Binding, ChallengeBook, ChallengeError, ProtectedBackend, ProtectedError, ProtectedOperation,
    ProtectedOutcome, ProtectedRequest, ProtectedStep, RepoHandle, ScopeError, StepCtx, StepError,
    StepFailure, StepOutput, StepScope,
};

/// Times the guaranteed prior is taken again when the intent's mark did not hold at its validity
/// point, before the operation is refused as `git-busy`.
const PRIOR_TRIES: u32 = 3;

/// Whose work an operation affects (ADR-CKP-002 § 3), from the engine's events. Without a clear
/// attribution it counts as another actor's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Affected {
    /// Nobody's work (e.g. a new worktree).
    Nobody,
    /// Only unattributed work.
    Unattributed,
    /// Only the work of this agent session.
    Agent { session_id: String },
    /// Another agent, mixed or unclear.
    Other,
}

/// The operation's own part of a plan, from its story.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OpPlan {
    /// Expected values (oids, heads) that enter the fingerprint and go to Git where it admits
    /// them.
    pub expected: serde_json::Value,
    pub warnings: Vec<WarningCode>,
    pub affected: Affected,
    /// Another agent session is present in the worktree (Q-MCP-21).
    pub other_session: bool,
    /// What a governed operation does, as Guardrails evaluates it; `None` for the others.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub governed: Option<gitraptor_policy::guard::plan::PlanShape>,
}

/// Why the operation's story refused or could not plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanError {
    /// The story is not built yet.
    NotImplemented,
    Rejected(RejectReason),
}

/// What a step receives to run a plan.
pub struct StepPlan<'a> {
    pub operation: OperationId,
    pub args: &'a OperationArgs,
    pub repo: &'a RepoHandle,
    pub facts: &'a RepoFacts,
    pub op_plan: &'a OpPlan,
    pub layer: Layer,
    /// The validated session variables for the hooks (M-01).
    pub session_env: &'a SessionEnv,
    pub cancel: CancelToken,
}

/// The caller as the channel knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caller {
    pub connection: u64,
    pub pid: u32,
    pub start_us: u64,
    /// An MCP connection (its schema for `create-worktree` has no path).
    pub mcp: bool,
}

/// Why the executor did not do what was asked.
#[derive(Debug, PartialEq, Eq)]
pub enum ExecError {
    Rejected(RejectReason),
    /// The operation's story is not built yet: `implemented_by`.
    NotImplemented(&'static str),
    Invalid(String),
    /// Too many live plans on this connection.
    TooManyPlans,
    /// The step declared a scope outside its repo.
    Scope(ScopeError),
    Protected(ProtectedError),
    /// A manual snapshot was not taken (it leaves no point, and deletes none).
    Capture(ManualError),
    /// Guardrails denied the plan (`guardrails-denied`), with the decision when an engine took
    /// one: the channel shows it only to a connection with `operation.guardrails`.
    GuardrailsDenied(Option<Box<gitraptor_api::catalog::GuardrailsDenial>>),
}

/// The contract's view of a denial: the decision that counted, shared with its log entry.
fn denial_of(d: &gitraptor_api::guard::Decision) -> gitraptor_api::catalog::GuardrailsDenial {
    gitraptor_api::catalog::GuardrailsDenial {
        decision_id: d.decision_id.clone(),
        effect: d.effect,
        applied_effect: d.applied_effect,
        reasons: d.reasons.clone(),
    }
}

impl From<RejectReason> for ExecError {
    fn from(r: RejectReason) -> Self {
        Self::Rejected(r)
    }
}

/// Whether BR-CKP-AUTH-003 offers confirming another actor's work on this platform: Unix only.
///
/// On Windows a process may choose its parent, so the confirmation checks cannot prove the
/// developer (ADR-TMC-005 § 3, M-01/M-04): the operation is refused with its reason (TQ-14,
/// ADR-CKP-002 § 3). One rule with undo and restore (US-TMC-013): it is
/// [`crate::timemachine::confirm::FOREIGN_WORK_CONFIRMABLE`].
pub const FOREIGN_WORK_CONFIRMABLE: bool = crate::timemachine::confirm::FOREIGN_WORK_CONFIRMABLE;

/// The layer the daemon fixes for a requester (ADR-CKP-002 § 4, M-03): `cockpit` only for an
/// unattributed caller that passes the reserved checks 1 to 3 (`confirmable`), never for a
/// descendant of the executor; `mcp` for everyone else.
pub fn layer_for(r: &Resolution) -> Layer {
    if r.via != ResolvedVia::Executor && !r.who.is_agent() && r.confirmable {
        Layer::Cockpit
    } else {
        Layer::Mcp
    }
}

/// Whether `who` with `layer` may ask for `op` at all (§ 1 and § 3).
pub fn admit(op: OperationId, layer: Layer, who: &Who) -> Result<(), RejectReason> {
    if layer == Layer::Mcp && !who.is_agent() {
        return Err(RejectReason::UnattributedWithoutCockpit);
    }
    if !entry(op).offered_to(layer) {
        return Err(RejectReason::NotAvailableForLayer);
    }
    Ok(())
}

/// The base permission rule (ADR-TMC-005 § 2, extended in ADR-CKP-002 § 3): `Ok(true)` when it
/// needs the confirmation bound to the plan.
pub fn permission(who: &Who, layer: Layer, affected: &Affected) -> Result<bool, RejectReason> {
    match (&who.requester, affected) {
        (_, Affected::Nobody) => Ok(false),
        (
            crate::timemachine::oplog::Requester::Agent { session_id, .. },
            Affected::Agent { session_id: owner },
        ) if session_id == owner => Ok(false),
        (crate::timemachine::oplog::Requester::Agent { .. }, _) => Err(RejectReason::ForeignWork),
        (crate::timemachine::oplog::Requester::Unattributed, Affected::Unattributed) => Ok(false),
        (crate::timemachine::oplog::Requester::Unattributed, _) if layer == Layer::Cockpit => {
            Ok(true)
        }
        (crate::timemachine::oplog::Requester::Unattributed, _) => Err(RejectReason::ForeignWork),
    }
}

#[derive(Serialize)]
struct FingerprintView<'a> {
    catalog_version: u32,
    operation: OperationId,
    args: serde_json::Value,
    layer: Layer,
    actor: &'a Actor,
    requester: String,
    repo_id: &'a str,
    worktree: &'a PathBuf,
    facts: &'a RepoFacts,
    op_plan: &'a OpPlan,
    session_env: Vec<&'a str>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[allow(clippy::too_many_arguments)]
fn fingerprint(
    op: OperationId,
    args: &OperationArgs,
    layer: Layer,
    who: &Who,
    repo: &RepoHandle,
    facts: &RepoFacts,
    op_plan: &OpPlan,
    session_env: &SessionEnv,
) -> [u8; 32] {
    let view = FingerprintView {
        catalog_version: CATALOG_VERSION,
        operation: op,
        args: args.fingerprint_view(),
        layer,
        actor: &who.actor,
        requester: format!("{:?}", who.requester),
        repo_id: &repo.repo_id,
        worktree: &repo.worktree,
        facts,
        op_plan,
        session_env: session_env.names(),
    };
    let bytes = serde_json::to_vec(&view).unwrap_or_default();
    Sha256::digest(&bytes).into()
}

struct StoredPlan {
    caller: Caller,
    who: Who,
    layer: Layer,
    channel: RequestChannel,
    operation: OperationId,
    args: OperationArgs,
    repo: RepoHandle,
    facts: RepoFacts,
    fingerprint: [u8; 32],
    warnings: Vec<WarningCode>,
    challenge: bool,
    session_env: SessionEnv,
    created: Instant,
    plan_id: String,
    /// What the plan does as Guardrails evaluates it; part of the fingerprint, so the plan made
    /// again under the lock has the same one when the fingerprint matches.
    shape: Option<gitraptor_policy::guard::plan::PlanShape>,
}

impl StoredPlan {
    fn gate_request(&self) -> Option<GateRequest> {
        entry(self.operation).governed.map(|op| GateRequest {
            repo_id: self.repo.repo_id.clone(),
            operation: op,
            layer: self.layer,
            actor: self.who.actor.clone(),
            fingerprint: hex(&self.fingerprint),
            plan_id: self.plan_id.clone(),
            common_dir: self.repo.common_dir.clone(),
            worktree: self.repo.worktree.clone(),
            branch: self.facts.head_branch.clone(),
            shape: self.shape.clone(),
        })
    }
}

/// A prepared plan, as the channel returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    pub plan_id: String,
    pub fingerprint: String,
    pub layer: Layer,
    pub warnings: Vec<WarningCode>,
    pub decision: DecisionView,
    pub challenge: Option<String>,
    pub expires_in_ms: u64,
    pub diagnostics: Vec<Diagnostic>,
    /// Why Guardrails denied the plan, when an engine decided.
    pub denial: Option<gitraptor_api::catalog::GuardrailsDenial>,
}

/// What prepare needs from the channel.
pub struct PrepareInput<'a> {
    pub caller: Caller,
    pub resolution: &'a Resolution,
    pub layer: Layer,
    pub channel: RequestChannel,
    pub params: &'a PrepareParams,
    pub repo: RepoHandle,
    /// The confirmation checks run now (ADR-TMC-005 § 3): `None` if the caller may confirm.
    pub confirm_refusal: Option<RefusalReason>,
}

/// The daemon's view while running: who publishes events, the marks and the process table.
pub struct RunEnv<'a> {
    pub marks: &'a Arc<ExecutorMarks>,
    pub procs: &'a dyn ProcSource,
    pub stopping: &'a AtomicBool,
    pub prior_deadline: Duration,
    /// The engine mark of the operation's repo once its worktrees are calm
    /// (US-TMC-004); `None`: a `git` the engine has not persisted yet is
    /// still in the way.
    pub engine_mark: &'a (dyn Fn(&str, &[std::path::PathBuf]) -> Option<i64> + Sync),
    /// The engine, to confirm at the guaranteed prior's validity point that the intent's mark still
    /// holds; `None` (doubles): the prior is not guarded.
    pub engine: Option<std::sync::Arc<dyn crate::timemachine::engine::EngineLink>>,
    /// After the step ran: takes the anchor of the state it left, with the
    /// operation as cause (US-TMC-004).
    pub after_step: &'a (dyn Fn(&str, &[std::path::PathBuf], &str) + Sync),
    pub publish: &'a (dyn Fn(&str, OperationEventData) + Sync),
    /// Takes a manual snapshot (no repo write lock, no protected operation).
    pub capture: &'a (dyn Fn(&ManualAsk) -> Result<ManualCaptured, ManualError> + Sync),
}

/// What run needs from the channel.
pub struct RunInput<'a> {
    pub caller: Caller,
    /// The requester when the request arrived (for the descendant check before any lock).
    pub resolution: &'a Resolution,
    pub params: &'a RunParams,
    /// Resolves the requester and its layer again, under the lock; with the confirmation
    /// checks run now.
    pub resolve_again:
        &'a dyn Fn() -> Result<(Resolution, Layer, Option<RefusalReason>), ExecError>,
    /// Scope by cwd again, with the double identity check and the allowlist.
    pub rescope: &'a dyn Fn(&RepoHandle) -> Result<(), ExecError>,
}

/// What an operation that is not protected did: a manual snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Captured {
    pub snapshot: ManualCaptured,
    pub label: String,
    pub who: Who,
    pub layer: Layer,
    pub channel: RequestChannel,
}

/// How a run ended: the protected operation, or a capture outside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunDone {
    Protected(Executed),
    Captured(Captured),
}

/// An executed plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Executed {
    pub outcome: ProtectedOutcome,
    pub result: OperationOutcome,
    pub who: Who,
    pub layer: Layer,
    pub channel: RequestChannel,
    /// Git's output, only for layer `cockpit` (M-03); untrusted, capped.
    pub git_output: Option<String>,
}

#[derive(Debug, Clone)]
struct RunningOp {
    cancel: CancelToken,
    /// The agent session of a write of layer `mcp` (S-11); `None` for the others.
    session_id: Option<String>,
    repo_id: String,
}

/// A write of layer `mcp` in flight from before the queue to its end: a second one of the same
/// agent in the same repo is refused while it is held (S-11).
struct InFlight {
    running: Arc<Mutex<HashMap<String, RunningOp>>>,
    key: String,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        lock(&self.running).remove(&self.key);
    }
}

/// The executor of the daemon: plans, running operations and the confirmation challenges.
pub struct Executor {
    gate: Arc<dyn GuardrailsGate>,
    plans: Mutex<HashMap<String, StoredPlan>>,
    running: Arc<Mutex<HashMap<String, RunningOp>>>,
    challenges: Arc<ChallengeBook>,
    plan_ttl: Duration,
    mcp_time_limit: Duration,
    /// [`FOREIGN_WORK_CONFIRMABLE`] in production.
    foreign_work_confirmable: bool,
}

impl std::fmt::Debug for Executor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Executor")
            .field("plan_ttl", &self.plan_ttl)
            .field("mcp_time_limit", &self.mcp_time_limit)
            .finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Executor {
    /// The daemon's challenges, shared with the Time Machine's commands: one live challenge per
    /// connection holds across both.
    pub fn challenges(&self) -> Arc<ChallengeBook> {
        Arc::clone(&self.challenges)
    }

    pub fn new(gate: Arc<dyn GuardrailsGate>) -> Self {
        Self {
            gate,
            plans: Mutex::new(HashMap::new()),
            running: Arc::new(Mutex::new(HashMap::new())),
            challenges: Arc::new(ChallengeBook::default()),
            plan_ttl: Duration::from_millis(PLAN_TTL_MS),
            mcp_time_limit: Duration::from_millis(MCP_TIME_LIMIT_MS),
            foreign_work_confirmable: FOREIGN_WORK_CONFIRMABLE,
        }
    }

    /// Overrides [`FOREIGN_WORK_CONFIRMABLE`]: production never calls it; tests do, so both
    /// branches of the rule run on every OS.
    #[doc(hidden)]
    #[must_use]
    pub fn with_foreign_work_confirmable(mut self, confirmable: bool) -> Self {
        self.foreign_work_confirmable = confirmable;
        self
    }

    /// Shorter lifetimes, for tests.
    pub fn with_limits(mut self, plan_ttl: Duration, mcp_time_limit: Duration) -> Self {
        self.plan_ttl = plan_ttl;
        self.mcp_time_limit = mcp_time_limit;
        self
    }

    fn close(&self, plan: &StoredPlan, close: PlanClose) {
        if let Some(req) = plan.gate_request() {
            self.gate.record_close(&req, close);
        }
    }

    /// Drops expired plans, each with its record.
    fn purge(&self) {
        let now = Instant::now();
        let expired: Vec<StoredPlan> = {
            let mut plans = lock(&self.plans);
            let ids: Vec<String> = plans
                .iter()
                .filter(|(_, p)| now.duration_since(p.created) >= self.plan_ttl)
                .map(|(id, _)| id.clone())
                .collect();
            ids.iter().filter_map(|id| plans.remove(id)).collect()
        };
        for p in &expired {
            self.close(p, PlanClose::Dropped);
        }
    }

    /// The connection closed: its plans go, each with its record.
    pub fn drop_connection(&self, connection: u64) {
        let dropped: Vec<StoredPlan> = {
            let mut plans = lock(&self.plans);
            let ids: Vec<String> = plans
                .iter()
                .filter(|(_, p)| p.caller.connection == connection)
                .map(|(id, _)| id.clone())
                .collect();
            ids.iter().filter_map(|id| plans.remove(id)).collect()
        };
        for p in &dropped {
            self.close(p, PlanClose::Dropped);
        }
    }

    /// Live plans (for tests and diagnostics).
    pub fn live_plans(&self) -> usize {
        self.purge();
        lock(&self.plans).len()
    }

    /// Builds the plan of `op` once: the common preconditions, the operation's own part, the
    /// permission rule and the fingerprint.
    #[allow(clippy::too_many_arguments)]
    fn plan(
        &self,
        backend: &dyn ProtectedBackend,
        op: OperationId,
        args: &OperationArgs,
        repo: &RepoHandle,
        who: &Who,
        layer: Layer,
        caller_mcp: bool,
        session_env: &SessionEnv,
    ) -> Result<(RepoFacts, OpPlan, bool, [u8; 32]), ExecError> {
        // A connection with the `mcp` profile creates a worktree only for an attributed agent;
        // `admit` is left as it is, so `commit` and `snapshot` keep their rule.
        if op == OperationId::CreateWorktree && caller_mcp && !who.is_agent() {
            return Err(RejectReason::UnattributedWithoutCockpit.into());
        }
        let facts = backend.facts(repo)?;
        check_common(op, &facts)?;
        // The checks only an agent gets, before the operation's own plan.
        if layer == Layer::Mcp || caller_mcp {
            backend.agent_admission(op, args, repo)?;
        }
        let own_session = match &who.requester {
            crate::timemachine::oplog::Requester::Agent { session_id, .. } => Some(session_id),
            crate::timemachine::oplog::Requester::Unattributed => None,
        };
        // "Everything staged" takes what others staged too: with another live agent session in
        // the worktree, or a presence that cannot be read, the paths must be named.
        if op == OperationId::Commit
            && layer == Layer::Mcp
            && matches!(args, OperationArgs::Commit(a) if a.paths.is_none())
        {
            let shared = match backend.live_sessions(repo) {
                Ok(sessions) => sessions.iter().any(|s| Some(s) != own_session),
                Err(_) => true,
            };
            if shared {
                return Err(RejectReason::SharedWorktreeNeedsPaths.into());
            }
        }
        let mut op_plan = match backend.plan_op(op, args, repo, &facts) {
            Ok(p) => p,
            Err(PlanError::NotImplemented) => {
                return Err(ExecError::NotImplemented(entry(op).owner));
            }
            Err(PlanError::Rejected(r)) => return Err(r.into()),
        };
        // The work a commit takes is the requester's own, in its worktree.
        if op == OperationId::Commit
            && let Some(session_id) = own_session
        {
            op_plan.affected = Affected::Agent {
                session_id: session_id.clone(),
            };
        }
        if op_plan.other_session && layer == Layer::Mcp && op == OperationId::RebaseOntoBase {
            return Err(RejectReason::OtherSessionPresent.into());
        }
        let confirm = permission(who, layer, &op_plan.affected)?;
        // BR-CKP-AUTH-003: where the platform cannot confirm, another actor's work is refused
        // before any challenge (fail-closed, at prepare and again under the lock at run).
        if confirm && !self.foreign_work_confirmable {
            return Err(RejectReason::ConfirmationUnavailable.into());
        }
        let fp = fingerprint(op, args, layer, who, repo, &facts, &op_plan, session_env);
        Ok((facts, op_plan, confirm, fp))
    }

    /// The first phase: no effects, no oplog entry.
    pub fn prepare(
        &self,
        backend: &dyn ProtectedBackend,
        input: PrepareInput<'_>,
    ) -> Result<Prepared, ExecError> {
        let r = input.resolution;
        if r.via == ResolvedVia::Executor {
            return Err(RejectReason::ExecutorDescendant.into());
        }
        let op = input.params.operation;
        admit(op, input.layer, &r.who)?;
        // Before parsing, so the `mcp` profile gets this reason and not the narrow schema's
        // `invalid-params`.
        cockpit_only_args(op, &input.params.args, input.layer, input.caller.mcp)?;
        // A snapshot is the one operation an agent takes outside the repo write lock, so the
        // allowlist follows the requester, not the channel it declared: a direct client running
        // under an agent is held to it too.
        if op == OperationId::Snapshot
            && (input.caller.mcp || r.who.is_agent())
            && !backend.allowlist().allows(&input.repo.repo_id)
        {
            return Err(ExecError::Scope(ScopeError::NotAllowlisted));
        }
        let args = OperationArgs::parse(op, &input.params.args, input.caller.mcp)
            .map_err(|e| ExecError::Invalid(e.message()))?;
        let declared: Vec<(String, String)> = input
            .params
            .session_env
            .iter()
            .map(|v| (v.name.name().to_owned(), v.value.clone()))
            .collect();
        // Excluded from PATH: the repo's Git directory and its worktree (M-01).
        let excluded = backend
            .facts(&input.repo)
            .map(|f| vec![f.common_dir, f.root])
            .unwrap_or_default();
        let (session_env, diags) = validate_session_env(&declared, &excluded);

        let (facts, op_plan, confirm, fp) = self.plan(
            backend,
            op,
            &args,
            &input.repo,
            &r.who,
            input.layer,
            input.caller.mcp,
            &session_env,
        )?;
        let mut warnings = op_plan.warnings.clone();
        // `commit` never carries a warning: a shared worktree is the rule of named paths.
        if op_plan.other_session
            && op != OperationId::Commit
            && !warnings.contains(&WarningCode::ActiveSession)
        {
            warnings.push(WarningCode::ActiveSession);
        }
        if confirm && !warnings.contains(&WarningCode::OtherActorsWork) {
            warnings.push(WarningCode::OtherActorsWork);
        }
        warnings.sort();

        self.purge();
        let open = lock(&self.plans)
            .values()
            .filter(|p| p.caller.connection == input.caller.connection)
            .count();
        if open >= MAX_PLANS_PER_CONNECTION {
            return Err(ExecError::TooManyPlans);
        }

        let challenge = if confirm {
            let binding = Binding {
                connection: input.caller.connection,
                pid: input.caller.pid,
                start_us: input.caller.start_us,
                plan_hash: fp,
            };
            match self
                .challenges
                .issue(binding, input.confirm_refusal, Instant::now())
            {
                Ok(token) => Some(token),
                Err(ChallengeError::NotEligible(_)) => {
                    return Err(RejectReason::ForeignWork.into());
                }
                Err(_) => return Err(RejectReason::ChallengeInvalid.into()),
            }
        } else {
            None
        };

        let mut id = [0u8; 16];
        getrandom::fill(&mut id).map_err(|_| ExecError::Invalid("no randomness".into()))?;
        let plan_id = hex(&id);
        let stored = StoredPlan {
            caller: input.caller,
            who: r.who.clone(),
            layer: input.layer,
            channel: input.channel,
            operation: op,
            args,
            repo: input.repo,
            facts,
            fingerprint: fp,
            warnings: warnings.clone(),
            challenge: challenge.is_some(),
            session_env,
            created: Instant::now(),
            plan_id: plan_id.clone(),
            shape: op_plan.governed,
        };
        // The preview: no binding is kept, the decision that counts is taken again at run.
        let (decision, denial) = match stored.gate_request() {
            None => (DecisionView::NotGoverned, None),
            Some(req) => {
                let verdict = self.gate.evaluate_detailed(&req);
                let denial = verdict
                    .decision
                    .as_ref()
                    .filter(|_| verdict.view == GateDecision::Deny)
                    .map(denial_of);
                let view = match verdict.view {
                    GateDecision::Allow => DecisionView::Allow,
                    // Applied as deny until the queue exists: the preview shows what runs.
                    GateDecision::Ask | GateDecision::Deny => DecisionView::Deny,
                    GateDecision::NotEvaluated => DecisionView::NotEvaluated,
                };
                (view, denial)
            }
        };
        lock(&self.plans).insert(plan_id.clone(), stored);
        Ok(Prepared {
            plan_id,
            fingerprint: hex(&fp),
            layer: input.layer,
            warnings,
            decision,
            challenge,
            expires_in_ms: u64::try_from(self.plan_ttl.as_millis()).unwrap_or(u64::MAX),
            diagnostics: diags
                .into_iter()
                .map(|d| Diagnostic {
                    code: d.code.to_owned(),
                    subject: Untrusted::new(d.var),
                })
                .collect(),
            denial,
        })
    }

    /// Takes the plan for a run: consumed by any attempt of its own connection.
    fn take(&self, caller: Caller, plan_id: &str) -> Result<StoredPlan, ExecError> {
        self.purge();
        let mut plans = lock(&self.plans);
        match plans.get(plan_id) {
            Some(p) if p.caller.connection == caller.connection => {}
            _ => return Err(RejectReason::PlanUnknown.into()),
        }
        plans
            .remove(plan_id)
            .ok_or(ExecError::Rejected(RejectReason::PlanUnknown))
    }

    /// The operation a plan of this connection is for, without consuming it.
    fn operation_of(&self, caller: Caller, plan_id: &str) -> Result<OperationId, ExecError> {
        self.purge();
        match lock(&self.plans).get(plan_id) {
            Some(p) if p.caller.connection == caller.connection => Ok(p.operation),
            _ => Err(RejectReason::PlanUnknown.into()),
        }
    }

    /// The second phase for any operation of the catalog: the protected ones through
    /// [`Executor::run`], the others (`snapshot`) outside the repo write lock and outside the
    /// protected operation, so a later undo never takes them for its own.
    pub fn run_any(
        &self,
        backend: &dyn ProtectedBackend,
        input: RunInput<'_>,
        env: &RunEnv<'_>,
    ) -> Result<RunDone, ExecError> {
        if input.resolution.via == ResolvedVia::Executor {
            return Err(RejectReason::ExecutorDescendant.into());
        }
        let operation = self.operation_of(input.caller, &input.params.plan_id)?;
        if entry(operation).protected {
            return self.run(backend, input, env).map(RunDone::Protected);
        }
        // Used once: taken atomically before anything is captured.
        let plan = self.take(input.caller, &input.params.plan_id)?;
        let refuse = |plan: &StoredPlan, r: RejectReason| {
            self.close(plan, PlanClose::Rejected);
            Err(ExecError::Rejected(r))
        };
        if env.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return refuse(&plan, RejectReason::DaemonStopping);
        }
        let mut accepted = input.params.accepted_warnings.clone();
        accepted.sort();
        accepted.dedup();
        if accepted != plan.warnings {
            return refuse(&plan, RejectReason::WarningsMismatch);
        }
        // The allowlist mark, read again: a repo disabled since `prepare` records nothing.
        if (plan.caller.mcp || plan.who.is_agent())
            && !backend.allowlist().allows(&plan.repo.repo_id)
        {
            self.close(&plan, PlanClose::Rejected);
            return Err(ExecError::Scope(ScopeError::NotAllowlisted));
        }
        if let Err(e) = (input.rescope)(&plan.repo) {
            self.close(&plan, PlanClose::Rejected);
            return Err(e);
        }
        let (again, layer_now, _) = match (input.resolve_again)() {
            Ok(r) => r,
            Err(e) => {
                self.close(&plan, PlanClose::Rejected);
                return Err(e);
            }
        };
        if again.via == ResolvedVia::Executor {
            return refuse(&plan, RejectReason::ExecutorDescendant);
        }
        if again.who != plan.who || layer_now != plan.layer {
            return refuse(&plan, RejectReason::StateChanged);
        }
        let now_facts = match backend.facts(&plan.repo) {
            Ok(f) => f,
            Err(r) => return refuse(&plan, r),
        };
        // Includes the `(dev, inode)` of the worktree root.
        if !plan.facts.same_identity(&now_facts) {
            return refuse(&plan, RejectReason::RepoIdentityChanged);
        }
        let fp = match self.plan(
            backend,
            plan.operation,
            &plan.args,
            &plan.repo,
            &plan.who,
            plan.layer,
            plan.caller.mcp,
            &plan.session_env,
        ) {
            Ok((_, _, _, fp)) => fp,
            Err(ExecError::Rejected(RejectReason::OperationInProgress)) => {
                return refuse(&plan, RejectReason::OperationInProgress);
            }
            Err(ExecError::Rejected(_)) => return refuse(&plan, RejectReason::StateChanged),
            Err(e) => {
                self.close(&plan, PlanClose::Rejected);
                return Err(e);
            }
        };
        if fp != plan.fingerprint {
            return refuse(&plan, RejectReason::StateChanged);
        }
        let label = match &plan.args {
            OperationArgs::Snapshot(a) => a.label.clone(),
            _ => return refuse(&plan, RejectReason::StateChanged),
        };
        let ask = ManualAsk {
            repo_id: plan.repo.repo_id.clone(),
            worktree: now_facts.root.clone(),
            common_dir: plan.repo.common_dir.clone(),
            label: label.clone(),
            requester: plan.who.requester.clone(),
            channel: oplog_channel(plan.channel),
        };
        // The identity verified above is the one the capture must find under its lock.
        let taken =
            crate::timemachine::manual::expecting_root(now_facts.root_id, || (env.capture)(&ask));
        self.close(&plan, PlanClose::Ran(OperationOutcome::Done));
        let snapshot = taken.map_err(ExecError::Capture)?;
        Ok(RunDone::Captured(Captured {
            snapshot,
            label,
            who: plan.who,
            layer: plan.layer,
            channel: plan.channel,
        }))
    }

    /// The second phase.
    pub fn run(
        &self,
        backend: &dyn ProtectedBackend,
        input: RunInput<'_>,
        env: &RunEnv<'_>,
    ) -> Result<Executed, ExecError> {
        // H-01: a descendant of the executor never waits for the lock its own plan holds.
        if input.resolution.via == ResolvedVia::Executor {
            return Err(RejectReason::ExecutorDescendant.into());
        }
        let plan = self.take(input.caller, &input.params.plan_id)?;
        let refuse = |plan: &StoredPlan, r: RejectReason| {
            self.close(plan, PlanClose::Rejected);
            Err(ExecError::Rejected(r))
        };
        let mut accepted = input.params.accepted_warnings.clone();
        accepted.sort();
        accepted.dedup();
        if accepted != plan.warnings {
            return refuse(&plan, RejectReason::WarningsMismatch);
        }
        if plan.challenge {
            let Some(token) = input.params.confirmation.as_deref() else {
                return refuse(&plan, RejectReason::ConfirmationRequired);
            };
            let refusal = match (input.resolve_again)() {
                Ok((_, _, refusal)) => refusal,
                Err(_) => Some(RefusalReason::IdentityUnverified),
            };
            let binding = Binding {
                connection: plan.caller.connection,
                pid: input.caller.pid,
                start_us: input.caller.start_us,
                plan_hash: plan.fingerprint,
            };
            if self
                .challenges
                .redeem(binding, token, refusal, Instant::now())
                .is_err()
            {
                return refuse(&plan, RejectReason::ChallengeInvalid);
            }
        }

        // S-11: before the queue, so a retry never waits for the first and commits twice.
        let _in_flight = match (plan.layer, plan.who.requester.session_id()) {
            (Layer::Mcp, Some(session)) => {
                let mut running = lock(&self.running);
                if running.values().any(|r| {
                    r.session_id.as_deref() == Some(session) && r.repo_id == plan.repo.repo_id
                }) {
                    drop(running);
                    return refuse(&plan, RejectReason::WriteInProgress);
                }
                let key = format!("plan:{}", plan.plan_id);
                running.insert(
                    key.clone(),
                    RunningOp {
                        cancel: CancelToken::default(),
                        session_id: Some(session.to_owned()),
                        repo_id: plan.repo.repo_id.clone(),
                    },
                );
                Some(InFlight {
                    running: Arc::clone(&self.running),
                    key,
                })
            }
            _ => None,
        };

        // The repo's write lock, in arrival order (Q-CKP-19).
        let event =
            |position: Option<u32>, operation_id: Option<String>, outcome| OperationEventData {
                repo_id: plan.repo.repo_id.clone(),
                operation: plan.operation,
                layer: plan.layer,
                operation_id,
                position,
                outcome,
            };
        let key = backend.write_lock_key(&plan.repo);
        let stopping = || env.stopping.load(std::sync::atomic::Ordering::SeqCst);
        // Layer `mcp` waits a bounded time: past it the request is `queue-full`, without effects.
        let entered = Instant::now();
        let give_up = || {
            stopping()
                || (plan.layer == Layer::Mcp
                    && entered.elapsed() >= gitraptor_api::mcp_view::MCP_QUEUE_WAIT)
        };
        let guard = match repo_lock::lock_queued(&key, MAX_QUEUED_PER_REPO, &give_up, |ahead| {
            (env.publish)(
                gitraptor_api::event::OPERATION_QUEUED,
                event(Some(ahead), None, None),
            );
        }) {
            Ok(g) => g,
            Err(QueueError::Full) => return refuse(&plan, RejectReason::QueueFull),
            Err(QueueError::Cancelled) if stopping() => {
                return refuse(&plan, RejectReason::DaemonStopping);
            }
            Err(QueueError::Cancelled) => return refuse(&plan, RejectReason::QueueFull),
        };

        // Under the lock: the requester again, the plan again, identity and fingerprint.
        let (again, layer_now, _) = match (input.resolve_again)() {
            Ok(r) => r,
            Err(e) => {
                self.close(&plan, PlanClose::Rejected);
                return Err(e);
            }
        };
        if again.via == ResolvedVia::Executor {
            return refuse(&plan, RejectReason::ExecutorDescendant);
        }
        if again.who != plan.who || layer_now != plan.layer {
            return refuse(&plan, RejectReason::StateChanged);
        }
        let now_facts = match backend.facts(&plan.repo) {
            Ok(f) => f,
            Err(r) => return refuse(&plan, r),
        };
        if !plan.facts.same_identity(&now_facts) {
            return refuse(&plan, RejectReason::RepoIdentityChanged);
        }
        let (facts, op_plan, _, fp) = match self.plan(
            backend,
            plan.operation,
            &plan.args,
            &plan.repo,
            &plan.who,
            plan.layer,
            plan.caller.mcp,
            &plan.session_env,
        ) {
            Ok(p) => p,
            Err(ExecError::Rejected(r)) => {
                // A precondition that fails now means the state changed (BR-CKP-CONS-004).
                let _ = r;
                return refuse(&plan, RejectReason::StateChanged);
            }
            Err(e) => {
                self.close(&plan, PlanClose::Rejected);
                return Err(e);
            }
        };
        if fp != plan.fingerprint {
            return refuse(&plan, RejectReason::StateChanged);
        }

        // The decision that counts, before any effect (BR-CKP-WF-002). Its binding is what the
        // children of the step inherit.
        let binding = match plan.gate_request() {
            None => None,
            Some(req) => {
                let verdict = self.gate.evaluate_detailed(&req);
                match verdict.view {
                    GateDecision::Allow => verdict.binding,
                    GateDecision::Ask => {
                        self.close(&plan, PlanClose::AskedWithoutQueue);
                        return Err(RejectReason::GuardrailsConfirmationRequired.into());
                    }
                    GateDecision::Deny | GateDecision::NotEvaluated => {
                        self.close(&plan, PlanClose::Denied);
                        return Err(ExecError::GuardrailsDenied(
                            verdict.decision.as_ref().map(|d| Box::new(denial_of(d))),
                        ));
                    }
                }
            }
        };

        let cancel = CancelToken::default();
        let step_plan = StepPlan {
            operation: plan.operation,
            args: &plan.args,
            repo: &plan.repo,
            facts: &facts,
            op_plan: &op_plan,
            layer: plan.layer,
            session_env: &plan.session_env,
            cancel: cancel.clone(),
        };
        let inner = match backend.step(&step_plan) {
            Ok(s) => s,
            Err(e) => {
                self.close(&plan, PlanClose::Rejected);
                return Err(ExecError::Invalid(e.message));
            }
        };
        let mut step = ExecStep {
            inner,
            cancel: cancel.clone(),
            running: Arc::clone(&self.running),
            time_limit: (plan.layer == Layer::Mcp).then_some(self.mcp_time_limit),
            started: &|operation_id: &str| {
                (env.publish)(
                    gitraptor_api::event::OPERATION_STARTED,
                    event(None, Some(operation_id.to_owned()), None),
                );
            },
        };
        // The scope the step declares, every worktree checked to be one of
        // the repo's (US-TMC-001); refused before the intent is recorded.
        let mut req = match ProtectedRequest::for_step(
            &plan.repo,
            &step,
            plan.who.clone(),
            oplog_channel(plan.channel),
            0,
        ) {
            Ok(req) => req,
            Err(e) => {
                self.close(&plan, PlanClose::Rejected);
                return Err(ExecError::Scope(e));
            }
        };
        // The intent's mark, with every `git` that already ended in the
        // scope persisted by the engine: a raw `git` just before is never
        // taken for this operation's echo (US-TMC-004).
        req.confirmed = plan.challenge;
        req.binding = binding.clone();
        req.warnings = plan.warnings.iter().map(|w| format!("{w:?}")).collect();
        // The prior confirms that mark at its validity point: an event the engine persisted, or
        // a `git` it has not persisted yet, in between discards it. The mark is then taken again,
        // up to `PRIOR_TRIES` times, and past them the step does not run (`git-busy`).
        let mut tries = 0;
        let ran = loop {
            req.engine_mark = match (env.engine_mark)(&plan.repo.repo_id, &req.worktree_paths) {
                Some(mark) => mark,
                None => return refuse(&plan, RejectReason::GitBusy),
            };
            let protected = ProtectedOperation {
                oplog: &plan.repo.oplog,
                snapshotter: Arc::clone(&plan.repo.snapshotter),
                marks: env.marks,
                procs: env.procs,
                stopping: env.stopping,
                deadline: env.prior_deadline,
                prior_valid: env.engine.as_ref().map(|engine| {
                    crate::timemachine::engine::confirm_mark(
                        Arc::clone(engine),
                        &plan.repo.repo_id,
                        &req.worktree_paths,
                        req.engine_mark,
                    )
                }),
            };
            let ran = protected.run(&req, &mut step);
            match &ran {
                Err(e) if e.prior_discarded() => {
                    tries += 1;
                    if tries >= PRIOR_TRIES {
                        return refuse(&plan, RejectReason::GitBusy);
                    }
                }
                _ => break ran,
            }
        };
        // The state the step left, while the repo is still held.
        if let Ok(o) = &ran {
            (env.after_step)(&plan.repo.repo_id, &req.worktree_paths, &o.operation_id);
        } else if let Err(ProtectedError::Step { operation_id, .. }) = &ran {
            (env.after_step)(&plan.repo.repo_id, &req.worktree_paths, operation_id);
        }
        drop(guard);
        let (outcome, close) = match &ran {
            Ok(o) => {
                let r = match cancel.reason() {
                    Some(Interrupt::Cancelled) => OperationOutcome::Cancelled,
                    _ => o.output.outcome.unwrap_or(OperationOutcome::Done),
                };
                (Some(o.operation_id.clone()), r)
            }
            Err(ProtectedError::Prior { operation_id, .. }) => {
                (operation_id.clone(), OperationOutcome::Aborted)
            }
            Err(ProtectedError::Step {
                operation_id,
                failure,
                ..
            }) => (
                Some(operation_id.clone()),
                match (cancel.reason(), failure) {
                    (Some(Interrupt::Cancelled), _) => OperationOutcome::Cancelled,
                    (_, StepFailure::Unchanged | StepFailure::TimeLimit) => {
                        OperationOutcome::FailedUnchanged
                    }
                    (_, StepFailure::Changed) => OperationOutcome::FailedChanged,
                },
            ),
            Err(ProtectedError::Oplog(_)) => (None, OperationOutcome::FailedUnchanged),
        };
        (env.publish)(
            gitraptor_api::event::OPERATION_FINISHED,
            event(None, outcome, Some(close)),
        );
        // D6: a direct child that left the registered transitions and was denied. The plan's
        // entry carries that decision, and so does the answer when the run failed.
        let late = binding.as_ref().and_then(|b| {
            b.late
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
                .filter(|d| d.applied_effect != gitraptor_api::guard::Effect::Allow)
        });
        // Closed while the binding is still held: a live plan is never evicted as dropped.
        self.close(&plan, PlanClose::Ran(close));
        drop(binding);
        drop(req);
        if ran.is_err()
            && let Some(late) = late
        {
            return Err(ExecError::GuardrailsDenied(Some(Box::new(denial_of(
                &late,
            )))));
        }
        let done = ran.map_err(ExecError::Protected)?;
        let git_output = if plan.layer == Layer::Cockpit {
            done.output.git_output.clone()
        } else {
            None
        };
        Ok(Executed {
            outcome: done,
            result: close,
            who: plan.who,
            layer: plan.layer,
            channel: plan.channel,
            git_output,
        })
    }

    /// Cancel (BR-CKP-WF-008): only layer `cockpit`, never a descendant of the executor; only an
    /// operation this executor runs. `Ok(false)` if it is not running.
    pub fn cancel(
        &self,
        resolution: &Resolution,
        layer: Layer,
        operation_id: &str,
    ) -> Result<bool, ExecError> {
        if resolution.via == ResolvedVia::Executor {
            return Err(RejectReason::ExecutorDescendant.into());
        }
        if layer != Layer::Cockpit {
            return Err(RejectReason::NotAvailableForLayer.into());
        }
        match lock(&self.running).get(operation_id) {
            Some(op) => {
                op.cancel.cancel(Interrupt::Cancelled);
                Ok(true)
            }
            None => Ok(false),
        }
    }
}

pub(crate) fn oplog_channel(c: RequestChannel) -> Channel {
    match c {
        RequestChannel::Cli => Channel::Cli,
        RequestChannel::Tui => Channel::Tui,
        RequestChannel::Mcp => Channel::Mcp,
        RequestChannel::Hook => Channel::Hook,
    }
}

/// The backend's step, registered as running (for Cancel) and under the time limit of layer
/// `mcp`.
struct ExecStep<'a> {
    inner: Box<dyn ProtectedStep>,
    cancel: CancelToken,
    running: Arc<Mutex<HashMap<String, RunningOp>>>,
    time_limit: Option<Duration>,
    started: &'a (dyn Fn(&str) + Sync),
}

impl ProtectedStep for ExecStep<'_> {
    fn subtype(&self) -> &str {
        self.inner.subtype()
    }

    fn scope(&self) -> StepScope {
        self.inner.scope()
    }

    fn run(&mut self, ctx: &mut StepCtx<'_>) -> Result<StepOutput, StepError> {
        let id = ctx.operation_id().to_owned();
        lock(&self.running).insert(
            id.clone(),
            RunningOp {
                cancel: self.cancel.clone(),
                session_id: None,
                repo_id: String::new(),
            },
        );
        (self.started)(&id);
        let _limit = self
            .time_limit
            .map(|limit| TimeLimit::start(&self.cancel, limit));
        let out = self.inner.run(ctx);
        lock(&self.running).remove(&id);
        out
    }
}

/// The arguments of `create-worktree` only the cockpit layer, outside the `mcp` profile, may
/// send: any of them present, whatever its value, from another layer or from a connection with
/// the `mcp` profile is `not-available-for-layer`.
fn cockpit_only_args(
    op: OperationId,
    args: &serde_json::Map<String, serde_json::Value>,
    layer: Layer,
    mcp: bool,
) -> Result<(), RejectReason> {
    let present = || {
        gitraptor_api::catalog::COCKPIT_ONLY_CREATE_ARGS
            .iter()
            .any(|key| args.contains_key(*key))
    };
    if op == OperationId::CreateWorktree && (layer != Layer::Cockpit || mcp) && present() {
        return Err(RejectReason::NotAvailableForLayer);
    }
    Ok(())
}

#[cfg(test)]
#[path = "prior_mark_tests.rs"]
mod prior_mark_tests;

#[cfg(test)]
#[path = "cockpit_args_tests.rs"]
mod cockpit_args_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timemachine::oplog::{Requester, RequesterOrigin};
    use gitraptor_api::{AgentKind, AgentOrigin};

    fn agent(session: &str) -> Who {
        Who {
            actor: Actor::Agent {
                kind: AgentKind::ClaudeCode,
                name: None,
                origin: AgentOrigin::Detected,
            },
            requester: Requester::Agent {
                name: "claude-code".into(),
                origin: RequesterOrigin::Detected,
                session_id: session.into(),
            },
        }
    }

    fn resolution(who: Who, via: ResolvedVia, confirmable: bool) -> Resolution {
        Resolution {
            who,
            via,
            executor_operation: None,
            confirmable,
        }
    }

    /// M-03 (Validación 21): the daemon fixes the layer; an agent never gets `cockpit`, nor a
    /// descendant of the executor.
    #[test]
    fn the_layer_comes_from_the_requester() {
        let human = resolution(Who::unattributed(), ResolvedVia::None, true);
        assert_eq!(layer_for(&human), Layer::Cockpit);
        let blind = resolution(Who::unattributed(), ResolvedVia::None, false);
        assert_eq!(layer_for(&blind), Layer::Mcp);
        let claude = resolution(agent("1:1"), ResolvedVia::Ancestry, true);
        assert_eq!(layer_for(&claude), Layer::Mcp);
        let child = resolution(Who::unattributed(), ResolvedVia::Executor, true);
        assert_eq!(layer_for(&child), Layer::Mcp);
    }

    /// M-03: an agent from the TUI or from raw JSON-RPC gets layer `mcp`: no merge, no discard;
    /// an unattributed caller without `cockpit` gets nothing.
    #[test]
    fn what_each_layer_may_ask() {
        let claude = agent("1:1");
        assert_eq!(
            admit(OperationId::MergeIntoBase, Layer::Mcp, &claude),
            Err(RejectReason::NotAvailableForLayer)
        );
        assert_eq!(
            admit(OperationId::DiscardWorktree, Layer::Mcp, &claude),
            Err(RejectReason::NotAvailableForLayer)
        );
        assert_eq!(admit(OperationId::Commit, Layer::Mcp, &claude), Ok(()));
        assert_eq!(
            admit(OperationId::Commit, Layer::Mcp, &Who::unattributed()),
            Err(RejectReason::UnattributedWithoutCockpit)
        );
        assert_eq!(
            admit(OperationId::Commit, Layer::Cockpit, &Who::unattributed()),
            Err(RejectReason::NotAvailableForLayer)
        );
        assert_eq!(
            admit(
                OperationId::MergeIntoBase,
                Layer::Cockpit,
                &Who::unattributed()
            ),
            Ok(())
        );
    }

    /// ADR-TMC-005 § 2 extended (ADR-CKP-002 § 3).
    #[test]
    fn the_base_permission_rule() {
        let me = agent("1:1");
        assert_eq!(permission(&me, Layer::Mcp, &Affected::Nobody), Ok(false));
        assert_eq!(
            permission(
                &me,
                Layer::Mcp,
                &Affected::Agent {
                    session_id: "1:1".into()
                }
            ),
            Ok(false)
        );
        assert_eq!(
            permission(
                &me,
                Layer::Mcp,
                &Affected::Agent {
                    session_id: "2:2".into()
                }
            ),
            Err(RejectReason::ForeignWork)
        );
        assert_eq!(
            permission(&me, Layer::Mcp, &Affected::Unattributed),
            Err(RejectReason::ForeignWork)
        );
        let human = Who::unattributed();
        assert_eq!(
            permission(&human, Layer::Cockpit, &Affected::Unattributed),
            Ok(false)
        );
        assert_eq!(
            permission(&human, Layer::Cockpit, &Affected::Other),
            Ok(true)
        );
        assert_eq!(
            permission(&human, Layer::Mcp, &Affected::Other),
            Err(RejectReason::ForeignWork)
        );
    }

    /// BR-CKP-AUTH-003: no confirmation of another actor's work on Windows (TQ-14).
    #[test]
    fn foreign_work_is_confirmable_on_unix_only() {
        assert_eq!(FOREIGN_WORK_CONFIRMABLE, cfg!(unix));
        #[cfg(windows)]
        const {
            assert!(!FOREIGN_WORK_CONFIRMABLE)
        };
    }

    #[test]
    fn no_guardrails_never_allows() {
        let req = GateRequest {
            repo_id: "r".into(),
            operation: gitraptor_api::catalog::GovernedAs::Merge,
            layer: Layer::Cockpit,
            actor: Actor::Unattributed,
            fingerprint: String::new(),
            plan_id: String::new(),
            common_dir: std::path::PathBuf::new(),
            worktree: std::path::PathBuf::new(),
            branch: None,
            shape: None,
        };
        assert_eq!(NoGuardrails.evaluate(&req), GateDecision::NotEvaluated);
    }
}
