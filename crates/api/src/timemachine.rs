//! Parameters and results of the protected operation and the Time Machine
//! commands (TS-TMC-004, ADR-TMC-004 § 1, ADR-TMC-005 § 1).
//!
//! No parameter type names the requester: the daemon resolves it from the
//! caller's process ancestry, and `deny_unknown_fields` rejects a client
//! that tries to declare one (`actor`, `agent_name`, `human`). Every value
//! is checked for format before anything is touched (BR-TMC-VAL-001).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::catalog::{CommitDone, Layer, OperationOutcome};
use crate::messages::RefusalReason;
use crate::{Untrusted, UntrustedName};

/// Most keys in `operation.prepare` arguments.
pub const MAX_ARGS_KEYS: usize = 32;
/// Most bytes of `operation.prepare` arguments, serialized.
pub const MAX_ARGS_BYTES: usize = 4096;
/// Longest `since` duration: 30 days.
pub const MAX_SINCE_SECS: u64 = 30 * 24 * 3600;
/// Most refs reported back by one operation.
pub const MAX_REPORTED_REFS: usize = 64;
/// Most paths an undo reports as not restored.
pub const MAX_REPORTED_PATHS: usize = 256;

/// Temporary entries of an interrupted application that the sweep after a crash left where they
/// are (DS-TS-TMC-003, Enmienda T2): counts only, never paths. Served in snapshots to a
/// connection with `timemachine.kept-temps`, counting the ones still there at that moment; the
/// `repo.*` events never carry it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeptTempsView {
    pub count: u32,
    /// Not in the store (someone else's content, or one it cannot tell): only there, and
    /// `raptor undo` does not bring it back.
    pub foreign: u32,
    /// The interrupted operation that left them.
    pub operation_id: String,
    /// No later Time Machine operation ran: `raptor undo` takes that one back next (a later raw
    /// Git command may still come first).
    pub undo_next: bool,
}

/// The surface a full connection says it is. A label for the oplog, never a
/// grant: an MCP connection is always `mcp` and cannot send it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Surface {
    Cli,
    Tui,
    Hook,
}

/// Client channel a request arrived through, as recorded in the oplog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RequestChannel {
    Cli,
    Tui,
    Mcp,
    Hook,
}

impl From<Surface> for RequestChannel {
    fn from(s: Surface) -> Self {
        match s {
            Surface::Cli => Self::Cli,
            Surface::Tui => Self::Tui,
            Surface::Hook => Self::Hook,
        }
    }
}

/// How the daemon reached its answer about the requester.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ResolvedVia {
    /// An agent process among the caller's ancestors.
    Ancestry,
    /// A terminal multiplexer shared with an agent session.
    Multiplexer,
    /// The caller was started by a protected operation: it acts for that
    /// operation's requester (DEP-MCP-3).
    Executor,
    /// No agent found: unattributed.
    None,
}

/// `requester.resolve` result for a full connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequesterView {
    /// "Agent X" or "unattributed", nothing else (Q34).
    pub actor: Actor,
    pub channel: RequestChannel,
    pub via: ResolvedVia,
    /// Whether the daemon would issue a confirmation challenge to this
    /// caller (ADR-TMC-005 § 3). UX only: the daemon checks again.
    pub confirmable: bool,
}

/// `requester.resolve` result for an MCP connection (SEC-12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpRequesterView {
    pub actor: Actor,
    pub channel: RequestChannel,
}

/// `requester.resolve` parameters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolveParams {
    #[serde(default)]
    pub surface: Option<Surface>,
}

/// Why the prior snapshot failed: the operation was not run and the repo
/// did not change (BR-TMC-CONS-001, US-TMC-001 scenario 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PriorFailure {
    /// Disk full or quota reached.
    NoSpace,
    /// The store could not be opened or is not trusted.
    StoreUnavailable,
    /// The prior snapshot did not finish within its deadline.
    Timeout,
    /// The daemon is stopping.
    DaemonStopping,
    /// Any other capture error.
    CaptureFailed,
}

/// `data` of a `PRIOR_SNAPSHOT_FAILED` error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PriorFailedData {
    pub reason: PriorFailure,
    /// The aborted operation in the oplog, when it was recorded.
    pub operation_id: Option<String>,
}

/// `operation.run` result for a full connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OperationRunResult {
    pub operation_id: String,
    pub prior_snapshot_id: String,
    /// The prior snapshot reused the last capture (ADR-TMC-006).
    pub fast_path: bool,
    pub requester: RequesterView,
    /// Refs the operation moved (text from the repo).
    pub changed_refs: Vec<Untrusted>,
    /// How the plan ended (ADR-CKP-002 § 2, step 5).
    pub outcome: OperationOutcome,
    /// The layer the daemon fixed for the requester.
    pub layer: Layer,
    /// Git's output, untrusted and capped; only for layer `cockpit` (M-03).
    #[serde(default)]
    pub git_output: Option<Untrusted>,
    /// The commit a `commit` plan made; only with `operation.commit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitDone>,
    /// The worktree a `create-worktree` plan made; only with `operation.create-worktree`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<CreatedWorktree>,
}

/// The worktree an executed `create-worktree` plan made (only with `operation.create-worktree`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreatedWorktree {
    /// The canonical path Git received; a path is not a name, so it is never trimmed.
    pub path: Untrusted,
    /// The short branch name.
    pub branch: UntrustedName,
}

/// `operation.run` result for an MCP connection: structured fields only, no
/// paths and no file content, untrusted text capped (SEC-12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpOperationRunResult {
    pub operation_id: String,
    pub prior_snapshot_id: String,
    pub actor: Actor,
    pub changed_refs: Vec<Untrusted>,
    pub outcome: OperationOutcome,
    /// The commit a `commit` plan made; only with `operation.commit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitDone>,
    /// The worktree a `create-worktree` plan made; only with `operation.create-worktree`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<CreatedWorktree>,
}

impl OperationRunResult {
    pub fn for_mcp(&self) -> McpOperationRunResult {
        McpOperationRunResult {
            operation_id: self.operation_id.clone(),
            prior_snapshot_id: self.prior_snapshot_id.clone(),
            actor: cap_actor(&self.requester.actor),
            changed_refs: self
                .changed_refs
                .iter()
                .take(MAX_REPORTED_REFS)
                .map(|r| r.mcp_name())
                .collect(),
            outcome: self.outcome,
            commit: self.commit.clone(),
            created: self.created.clone(),
        }
    }
}

/// Why a Time Machine command (undo, redo and restore) was
/// rejected: the repo did not change (BR-TMC-VAL-001). Stable codes, the
/// client renders them (NFR-TMC-14).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TmRejectReason {
    /// The worktree has no operation left to undo.
    NothingToUndo,
    /// The last operation is a raw Git event the Time Machine did not
    /// capture (US-TMC-004).
    RawGitNotCovered,
    /// The point to return to is gone, purged or invalid.
    TargetUnavailable,
    /// The work to undo belongs to another actor (ADR-TMC-005 § 2).
    OtherActor,
    /// Undoing an agent's work needs an interactive confirmation
    /// (US-TMC-013).
    ConfirmationRequired,
    GitOperationInProgress,
    /// A Git lock is present; it stays.
    GitBusy,
    /// Another write holds the repo.
    RepoBusy,
    RepoUntrusted,
    WorktreeUnavailable,
    InvalidSnapshot,
    HostileTree,
    /// A ref moved since the point before the undo was taken.
    RefMoved,
    /// A branch the undo would move is checked out in a worktree outside
    /// its scope.
    RefInUse,
    Unsupported,
    /// The daemon found no usable Git.
    GitUnavailable,
    /// The confirmation token was unknown, reused, expired, of another connection or
    /// process, or of another plan (only with `CAP_TM_CONFIRMATION`).
    ChallengeInvalid,
    /// Confirming another actor's work is not offered on this platform yet
    /// (BR-TMC-AUTH-001, MVP).
    ConfirmationUnavailable,
    /// Another actor changed, after the undone change, something the undo would overwrite
    /// (ADR-TMC-005 § 5). Only with `CAP_TM_OVERLAP` does the detail travel.
    Overlap,
    /// Whether another actor changed it afterwards could not be checked (no base point, or the
    /// store could not be read in time): fail closed.
    OverlapUnverified,
    /// An operation of the chosen agent cannot be undone on its own (it spans other worktrees
    /// or lacks its commits).
    NotSelectable,
    /// An undo of an agent's work sits above an operation the undo would take back.
    SelectiveUndoBelow,
    /// The engine's attribution could not be read, so no agent's work can be chosen.
    AttributionUnavailable,
    /// There is no undo to redo: the redo stack is empty.
    NothingToRedo,
    /// A new change after the undo invalidated its redo.
    RedoInvalidated,
}

/// `data` of an `OPERATION_REJECTED` error of a Time Machine command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TmRejectedData {
    pub reason: TmRejectReason,
    /// The rejected request as recorded in the oplog, when it was.
    #[serde(default)]
    pub operation_id: Option<String>,
}

/// The token a client sends back to confirm (`confirmation`). A one-use credential: its `Debug`
/// hides it, so a request logged with `{:?}` never carries it. On the wire it is a plain string.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct ConfirmationToken(String);

impl ConfirmationToken {
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ConfirmationToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ConfirmationToken(<hidden>)")
    }
}

/// Most agents a confirmation lists.
pub const MAX_CONFIRM_OWNERS: usize = 8;

/// A one-use confirmation challenge (ADR-TMC-005 § 3): send `token` back as `confirmation`
/// in the same request, on the same connection, within `expires_in_ms`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TmChallenge {
    /// 32 lowercase hex characters.
    pub token: String,
    pub expires_in_ms: u64,
}

// The token is a one-use credential: it never reaches a log through `{:?}`.
impl std::fmt::Debug for TmChallenge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TmChallenge")
            .field("token", &"<hidden>")
            .field("expires_in_ms", &self.expires_in_ms)
            .finish()
    }
}

/// `data` of an `OPERATION_REJECTED` of `timemachine.undo`/`restore` for a full connection
/// with `CAP_TM_CONFIRMATION`, when the reason is `confirmation-required` or
/// `challenge-invalid`. A superset of [`TmRejectedData`]: any rejection of these methods
/// parses as this type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TmConfirmData {
    pub reason: TmRejectReason,
    #[serde(default)]
    pub operation_id: Option<String>,
    /// Issued only to a caller that passed the daemon's checks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub challenge: Option<TmChallenge>,
    /// Why no challenge: `unsupported`, `no-controlling-terminal`, `agent-ancestry`,
    /// `daemon-descendant`, ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cannot_confirm: Option<RefusalReason>,
    /// Agents whose work needs the confirmation, once each, at most `MAX_CONFIRM_OWNERS`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owners: Vec<Actor>,
    /// Undo only: what it would take back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undone_operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undone_subtype: Option<Untrusted>,
    /// `overlap` only, and only with `CAP_TM_OVERLAP`: what overlaps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap: Option<TmOverlap>,
    /// Undo by period only: how many operations it would take back (`undone_operation_id` is the
    /// oldest). 0 (omitted) otherwise.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub undone_count: u64,
    /// Undo by period only: how many agents own that work, when `owners` is cut at
    /// `MAX_CONFIRM_OWNERS`. 0 (omitted) otherwise.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub owners_total: u64,
}

/// Most conflicts an `overlap` rejection lists; `TmOverlap::total` carries the real count.
pub const MAX_OVERLAP_CONFLICTS: usize = 50;
/// Most kept paths an `UndoResult` lists.
pub const MAX_KEPT_PATHS: usize = 200;

/// Detail of an `overlap` rejection (ADR-TMC-005 § 5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TmOverlap {
    pub undone: OverlapUndone,
    /// At most `MAX_OVERLAP_CONFLICTS`.
    pub conflicts: Vec<OverlapConflict>,
    /// How many conflicts there are in all.
    pub total: u32,
}

/// The change the undo was asked to take back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OverlapUndone {
    /// An operation id or `git-event-<seq>`.
    pub id: String,
    #[serde(default)]
    pub subtype: Option<Untrusted>,
    pub actor: Actor,
    #[serde(default)]
    pub at_utc_ms: Option<i64>,
}

/// One path or branch that both the undone change and a later actor touched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OverlapConflict {
    pub subject: OverlapSubject,
    pub actor: Actor,
    /// The point that first showed the later change.
    pub seen_utc_ms: i64,
}

/// What a conflict is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum OverlapSubject {
    Path {
        worktree: Untrusted,
        path: Untrusted,
    },
    Ref {
        name: Untrusted,
    },
}

/// A path the undo left as it was because another actor changed it afterwards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeptPath {
    pub worktree: Untrusted,
    pub path: Untrusted,
}

impl TmConfirmData {
    /// Only `reason` and `operation_id`: serializes exactly like [`TmRejectedData`].
    pub fn rejected(reason: TmRejectReason, operation_id: Option<String>) -> Self {
        Self {
            reason,
            operation_id,
            challenge: None,
            cannot_confirm: None,
            owners: Vec::new(),
            undone_operation_id: None,
            undone_subtype: None,
            overlap: None,
            undone_count: 0,
            owners_total: 0,
        }
    }
}

/// Why a path does not hold the state the undo returned to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum NotRestoredReason {
    /// Someone wrote there meanwhile: their content was kept.
    Overlap,
    /// The file system has no atomic exchange.
    NotGuaranteed,
    /// A folder on the way is a link, a file or on another device.
    Blocked,
}

/// A path the undo left as it was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotRestored {
    /// Relative to its worktree (text from the repo).
    pub path: Untrusted,
    pub reason: NotRestoredReason,
    /// Where someone else's content was kept, if not in place.
    #[serde(default)]
    pub kept_at: Option<Untrusted>,
}

/// `timemachine.undo` result for a full connection (US-TMC-002).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UndoResult {
    /// The undo itself, as recorded.
    pub operation_id: String,
    /// The point taken right before the undo: what a redo returns to.
    pub prior_snapshot_id: String,
    pub undone_operation_id: String,
    /// Kind of the undone operation (e.g. `commit`), if it has one.
    #[serde(default)]
    pub undone_subtype: Option<Untrusted>,
    /// The state the worktree returned to.
    pub target_snapshot_id: String,
    pub requester: RequesterView,
    pub written: u64,
    pub removed: u64,
    pub not_restored: Vec<NotRestored>,
    /// Applier warnings as stable codes (e.g. `stash-kept`).
    pub warnings: Vec<String>,
    /// Paths left as they were because another actor changed them after the undone change; at
    /// most `MAX_KEPT_PATHS`, only with `CAP_TM_OVERLAP`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<KeptPath>,
    /// How many paths were kept in all, when `kept` is cut at `MAX_KEPT_PATHS`; 0 (omitted)
    /// otherwise. Only with `CAP_TM_OVERLAP`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub kept_total: u64,
    /// Every operation a `since` undo took back, oldest first. Empty (omitted) otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub undone_operation_ids: Vec<String>,
}

/// `timemachine.redo` result for a full connection (US-TMC-003).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RedoResult {
    /// The redo itself, as recorded.
    pub operation_id: String,
    /// The point taken right before the redo.
    pub prior_snapshot_id: String,
    /// The undo this redo took back.
    pub redone_undo_id: String,
    /// The state the worktree returned to: the point taken right before the undo.
    pub target_snapshot_id: String,
    pub requester: RequesterView,
    pub written: u64,
    pub removed: u64,
    pub not_restored: Vec<NotRestored>,
    /// Paths left as they were because another actor changed them after the undo; at most
    /// `MAX_KEPT_PATHS`, only with `CAP_TM_OVERLAP`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<KeptPath>,
    /// How many paths were kept in all, when `kept` is cut at `MAX_KEPT_PATHS`; 0 (omitted)
    /// otherwise. Only with `CAP_TM_OVERLAP`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub kept_total: u64,
    /// Applier warnings as stable codes (e.g. `stash-kept`).
    pub warnings: Vec<String>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// `timemachine.undo` result for an MCP connection: no paths (SEC-12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpUndoResult {
    pub operation_id: String,
    pub prior_snapshot_id: String,
    pub undone_operation_id: String,
    pub actor: Actor,
    /// How many paths were left as they were.
    pub not_restored: u64,
    /// How many paths another actor changed afterwards were kept (never which: SEC-12).
    #[serde(default)]
    pub kept: u64,
    /// How many operations a `since` undo took back; 0 (omitted) otherwise. Never their ids.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub undone_count: u64,
}

impl UndoResult {
    pub fn for_mcp(&self) -> McpUndoResult {
        McpUndoResult {
            operation_id: self.operation_id.clone(),
            prior_snapshot_id: self.prior_snapshot_id.clone(),
            undone_operation_id: self.undone_operation_id.clone(),
            actor: cap_actor(&self.requester.actor),
            not_restored: self.not_restored.len() as u64,
            kept: self.kept_total.max(self.kept.len() as u64),
            undone_count: self.undone_operation_ids.len() as u64,
        }
    }
}

/// `timemachine.redo` result for an `mcp` connection (TS-GRP-010 M-01): counts, never paths
/// (SEC-12), the actor capped as in every MCP view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpRedoResult {
    pub operation_id: String,
    pub prior_snapshot_id: String,
    pub redone_undo_id: String,
    pub actor: Actor,
    /// How many paths were written back.
    pub written: u64,
    /// How many paths were removed.
    pub removed: u64,
    /// How many paths were left as they were.
    pub not_restored: u64,
    /// How many paths another actor changed afterwards were kept (never which: SEC-12).
    #[serde(default)]
    pub kept: u64,
}

impl RedoResult {
    pub fn for_mcp(&self) -> McpRedoResult {
        McpRedoResult {
            operation_id: self.operation_id.clone(),
            prior_snapshot_id: self.prior_snapshot_id.clone(),
            redone_undo_id: self.redone_undo_id.clone(),
            actor: cap_actor(&self.requester.actor),
            written: self.written,
            removed: self.removed,
            not_restored: self.not_restored.len() as u64,
            kept: self.kept_total.max(self.kept.len() as u64),
        }
    }
}

/// `timemachine.restore` result (US-TMC-009). Not offered over MCP.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RestoreResult {
    /// The restore itself, as recorded.
    pub operation_id: String,
    /// The point taken right before the restore: what `raptor undo` returns to.
    pub prior_snapshot_id: String,
    /// The point the worktree returned to.
    pub target_snapshot_id: String,
    pub requester: RequesterView,
    /// Roots of the worktrees brought to the point, the requested one first
    /// (text from the repo).
    pub worktrees: Vec<Untrusted>,
    /// Roots of worktrees the point had and that were recreated, without
    /// checkout.
    pub recreated: Vec<Untrusted>,
    /// Branches brought to the point (full names), at most
    /// [`MAX_REPORTED_REFS`].
    pub refs: Vec<Untrusted>,
    /// Local branches that exist now and not at the point: never deleted,
    /// left where they are. At most [`MAX_REPORTED_REFS`].
    pub kept_branches: Vec<Untrusted>,
    /// Branches of the point that are gone now and were not brought back:
    /// nothing done from this worktree after the point touched them. At
    /// most [`MAX_REPORTED_REFS`].
    pub not_returned_branches: Vec<Untrusted>,
    pub written: u64,
    pub removed: u64,
    /// At most [`MAX_REPORTED_PATHS`].
    pub not_restored: Vec<NotRestored>,
    /// Applier warnings as stable codes (same codes as
    /// [`UndoResult::warnings`]).
    pub warnings: Vec<String>,
}

fn cap_actor(actor: &Actor) -> Actor {
    match actor {
        Actor::Agent { kind, name, origin } => Actor::Agent {
            kind: *kind,
            name: name.as_ref().map(|n| n.mcp_name()),
            origin: *origin,
        },
        Actor::Unattributed => Actor::Unattributed,
    }
}

/// `timemachine.snapshot` parameters (US-TMC-005).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SnapshotParams {
    #[serde(default)]
    pub worktree: Option<String>,
    #[serde(default)]
    pub surface: Option<Surface>,
}

/// The `hook-prior` snapshot `guard.evaluate` took (capability `guard.prior-snapshot`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "kebab-case", deny_unknown_fields)]
pub enum HookPriorSnapshot {
    /// The ref in the store and the `complete` row exist before this answer.
    Complete {
        #[serde(rename = "snapshotId")]
        snapshot_id: String,
        reused: bool,
    },
    /// No point was recorded as `hook-prior` for this request.
    Failed { cause: HookPriorFailure },
}

/// Why no `hook-prior` snapshot was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HookPriorFailure {
    TimeLimit,
    NoSpace,
    QuotaExceeded,
    Discarded,
    NoWorktree,
    Unavailable,
    Internal,
}

/// `timemachine.undo` parameters (US-TMC-002, 010, 011). At most one of
/// `operation_id`, `since` and `agent`; none undoes the last operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UndoParams {
    #[serde(default)]
    pub worktree: Option<String>,
    #[serde(default)]
    pub operation_id: Option<String>,
    /// Duration such as `30m`, `2h` or `1d`.
    #[serde(default)]
    pub since: Option<String>,
    /// Whose work to undo: a session id or an agent name (D-TMC-32). Combines with `since`.
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub surface: Option<Surface>,
    /// The token of a challenge this connection received (`CAP_TM_CONFIRMATION`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<ConfirmationToken>,
}

/// `timemachine.redo` parameters (US-TMC-003).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RedoParams {
    #[serde(default)]
    pub worktree: Option<String>,
    /// The undo to redo; `None`: the last one.
    #[serde(default)]
    pub operation_id: Option<String>,
    #[serde(default)]
    pub surface: Option<Surface>,
    /// The token of a challenge this connection received (`CAP_TM_CONFIRMATION`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<ConfirmationToken>,
}

/// `timemachine.restore` parameters (US-TMC-009).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RestoreParams {
    #[serde(default)]
    pub worktree: Option<String>,
    pub snapshot_id: String,
    #[serde(default)]
    pub surface: Option<Surface>,
    /// The token of a challenge this connection received (`CAP_TM_CONFIRMATION`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<ConfirmationToken>,
}

/// Entries a timeline answers by default.
pub const TIMELINE_DEFAULT_LIMIT: u32 = 50;
/// Most entries one timeline answers: a page of `events.history`.
pub const TIMELINE_MAX_LIMIT: u32 = crate::messages::MAX_HISTORY_PAGE;
/// Most paths one timeline entry lists; the total says how many there are.
pub const TIMELINE_MAX_FILES: usize = 20;

/// `timemachine.timeline` parameters (US-TMC-006). `worktree` names the repo
/// (as in `undo`); the result is the whole repo's unless `only_worktree`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TimelineParams {
    #[serde(default)]
    pub worktree: Option<String>,
    /// Only the entries of this worktree root. Absent, not `null`, when unused: a daemon that
    /// predates the field refuses unknown fields, and the CLI must not send it one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only_worktree: Option<String>,
    /// Duration such as `30m`, `2h` or `1d`.
    #[serde(default)]
    pub since: Option<String>,
    /// An agent identifier, or the reserved word `unattributed`.
    #[serde(default)]
    pub agent: Option<String>,
    /// 1 to [`TIMELINE_MAX_LIMIT`]; [`TIMELINE_DEFAULT_LIMIT`] without it.
    #[serde(default)]
    pub limit: Option<u32>,
    /// Ask for `TimelineEntry::short_id_len`. Absent, not `false`, when unused: a daemon that
    /// predates the field refuses unknown fields.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub short_ids: bool,
}

/// A source the timeline reads that could not be read: never reported as
/// "no activity".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TimelineSource {
    Operations,
    Events,
}

/// `timemachine.timeline` result (US-TMC-006): what changed in the repo,
/// when and who did it. Never commit messages or file contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TimelineResult {
    pub repo_id: String,
    /// The oldest first.
    pub entries: Vec<TimelineEntry>,
    /// Older entries were left out (the limit or a full page of a source).
    pub truncated: bool,
    /// Sources that could not be read.
    pub unavailable: Vec<TimelineSource>,
    /// Whether this system can detect agents at all; `false` is "unknown".
    pub detection_available: bool,
}

/// One row of the timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TimelineEntry {
    /// `operation:<id>` or `event:<seq>`.
    pub id: String,
    pub origin: EntryOrigin,
    pub occurred_utc_ms: i64,
    pub utc_offset_s: i32,
    /// Roots of the worktrees it happened in.
    pub worktrees: Vec<Untrusted>,
    /// An agent or `unattributed`, nothing else.
    pub actor: Actor,
    /// For a Git event without an agent, the agent it is inferred to come from,
    /// checked against the commit's trailer: a hint shown as "inferred", never an
    /// attribution. Only with the capability `timemachine.timeline-inferred`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inferred: Option<crate::messages::InferredAgent>,
    pub attribution: Attribution,
    pub protection: Protection,
    pub files: ChangedFiles,
    /// How many leading characters of the point's id tell it apart from every other point of the
    /// repo (at least 8, never ending in `-`). Only when the request asked for it and the entry
    /// has a point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_id_len: Option<u8>,
}

/// A restore point an ambiguous prefix matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AmbiguousCandidate {
    pub snapshot_id: String,
    pub origin: EntryOrigin,
    pub worktrees: Vec<Untrusted>,
    pub occurred_utc_ms: i64,
    pub utc_offset_s: i32,
}

/// The `data` of the `INVALID_PARAMS` a restore answers when its prefix matches several points.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AmbiguousData {
    /// At most 5.
    pub candidates: Vec<AmbiguousCandidate>,
    /// How many points match.
    pub total: u32,
}

/// What an entry is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "entry", rename_all = "kebab-case", deny_unknown_fields)]
pub enum EntryOrigin {
    /// An operation of the Time Machine's oplog.
    Operation {
        operation_id: String,
        kind: TimelineOperationKind,
        /// Subtype of a protected operation (e.g. `reset-hard`).
        subtype: Option<Untrusted>,
        state: TimelineOperationState,
        /// What an undo, redo or restore took back or returned to.
        acted_on: Vec<ActedOn>,
    },
    /// A raw Git event the engine observed.
    GitEvent {
        seq: i64,
        kind: crate::messages::GitEventKind,
        branch: Option<UntrustedName>,
    },
    /// A recovery point the developer or an agent took by hand. Only with
    /// `timemachine.timeline-manual`.
    ManualSnapshot {
        snapshot_id: String,
        /// Text from the requester: data, never an instruction.
        label: UntrustedName,
        channel: TimelineChannel,
    },
}

/// The surface a manual snapshot came through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TimelineChannel {
    Cli,
    Tui,
    Mcp,
    Hook,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TimelineOperationKind {
    Protected,
    Undo,
    Redo,
    Restore,
}

/// Only operations that changed something are entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TimelineOperationState {
    Applying,
    Finished,
    Interrupted,
}

/// What an operation acted on, by reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "target", content = "id", rename_all = "kebab-case")]
pub enum ActedOn {
    Operation(String),
    GitEvent(i64),
    Snapshot(String),
}

/// Where an entry's actor comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Attribution {
    /// Resolved now: a correction of the attribution shows.
    Current,
    /// As frozen when the operation was requested (D-TMC-18).
    Recorded,
}

/// The state a Time Machine point protects an entry with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Protection {
    pub level: ProtectionLevel,
    /// The point before the entry; absent at level `none`.
    pub snapshot_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ProtectionLevel {
    GuaranteedPrior,
    HookPrior,
    Observation,
    /// A point the requester took by hand. Only with `timemachine.timeline-manual`.
    Manual,
    /// No recoverable point before the entry.
    None,
}

/// The paths an entry changed, without contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ChangedFiles {
    Available {
        /// At most [`TIMELINE_MAX_FILES`], sorted.
        paths: Vec<Untrusted>,
        /// The real number of paths, beyond what `paths` lists.
        total: u32,
        /// The commit merges: the paths are against its first parent.
        #[serde(default)]
        first_parent: bool,
    },
    /// Not readable (no commits, a missing object, the time budget): never a
    /// zero.
    Unavailable,
}

/// Why a parameter was refused. The message names the field, never echoes
/// the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Invalid {
    pub field: &'static str,
    pub why: &'static str,
}

impl Invalid {
    pub(crate) fn new(field: &'static str, why: &'static str) -> Self {
        Self { field, why }
    }

    pub fn message(self) -> String {
        format!("{}: {}", self.field, self.why)
    }
}

/// A duration such as `90s`, `30m`, `2h` or `7d`: digits without a leading
/// zero, one unit, at most [`MAX_SINCE_SECS`]. Returns seconds.
pub fn parse_since(text: &str) -> Result<u64, Invalid> {
    let bad = |why| Invalid::new("since", why);
    let Some(unit) = text.chars().last() else {
        return Err(bad("empty"));
    };
    let digits = &text[..text.len() - unit.len_utf8()];
    if digits.is_empty()
        || digits.len() > 7
        || !digits.bytes().all(|b| b.is_ascii_digit())
        || digits.starts_with('0')
    {
        return Err(bad("expected a duration such as 30m, 2h or 1d"));
    }
    let n: u64 = digits.parse().map_err(|_| bad("out of range"))?;
    let per = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86_400,
        _ => return Err(bad("unit must be s, m, h or d")),
    };
    let secs = n.checked_mul(per).ok_or(bad("out of range"))?;
    if secs > MAX_SINCE_SECS {
        return Err(bad("longer than 30 days"));
    }
    Ok(secs)
}

/// An agent identifier: `[A-Za-z0-9]` then `[A-Za-z0-9._:-]`, 1 to 64.
pub fn check_agent_id(text: &str) -> Result<(), Invalid> {
    let ok = !text.is_empty()
        && text.len() <= 64
        && text.as_bytes()[0].is_ascii_alphanumeric()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(Invalid::new("agent", "invalid agent identifier"))
    }
}

/// An oplog id (snapshot or operation): a lowercase UUID,
/// `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`.
pub fn check_oplog_id(field: &'static str, text: &str) -> Result<(), Invalid> {
    let groups: Vec<&str> = text.split('-').collect();
    let ok = groups.len() == 5
        && groups.iter().zip([8, 4, 4, 4, 12]).all(|(g, n)| {
            g.len() == n && g.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        });
    if ok {
        Ok(())
    } else {
        Err(Invalid::new(field, "invalid identifier"))
    }
}

/// The fewest characters of an id a restore accepts: fewer would let a caller enumerate ids.
pub const MIN_ID_PREFIX: usize = 6;

/// A prefix of an oplog id: [`MIN_ID_PREFIX`] to 36 characters of `[0-9a-f-]`, the dashes only
/// where a UUID has them.
pub fn check_oplog_id_prefix(field: &'static str, text: &str) -> Result<(), Invalid> {
    let ok = (MIN_ID_PREFIX..=36).contains(&text.len())
        && text.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => matches!(b, b'0'..=b'9' | b'a'..=b'f'),
        });
    if ok {
        Ok(())
    } else {
        Err(Invalid::new(field, "invalid identifier"))
    }
}

/// A catalog operation name: `[a-z][a-z0-9-]{0,63}`.
pub fn check_operation_name(text: &str) -> Result<(), Invalid> {
    let ok = !text.is_empty()
        && text.len() <= 64
        && text.as_bytes()[0].is_ascii_lowercase()
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(Invalid::new("operation", "invalid operation name"))
    }
}

/// A confirmation token: exactly 32 ASCII hex digits, either case.
fn check_confirmation(token: Option<&str>) -> Result<(), Invalid> {
    match token {
        Some(t) if t.len() != 32 || !t.bytes().all(|b| b.is_ascii_hexdigit()) => {
            Err(Invalid::new("confirmation", "a 32-character hex token"))
        }
        _ => Ok(()),
    }
}

impl UndoParams {
    pub fn validate(&self) -> Result<(), Invalid> {
        check_confirmation(self.confirmation.as_ref().map(ConfirmationToken::as_str))?;
        // `agent` and `since` combine (an agent's work in a period); `operation_id` names one
        // operation and excludes both.
        if self.operation_id.is_some() && (self.since.is_some() || self.agent.is_some()) {
            return Err(Invalid::new(
                "operation_id",
                "operation_id excludes since and agent",
            ));
        }
        if let Some(id) = &self.operation_id {
            check_oplog_id("operation_id", id)?;
        }
        if let Some(since) = &self.since {
            parse_since(since)?;
        }
        if let Some(agent) = &self.agent {
            check_agent_id(agent)?;
            if agent == "unattributed" {
                return Err(Invalid::new("agent", "unattributed is not an agent"));
            }
        }
        Ok(())
    }
}

impl RedoParams {
    pub fn validate(&self) -> Result<(), Invalid> {
        check_confirmation(self.confirmation.as_ref().map(ConfirmationToken::as_str))?;
        if let Some(id) = &self.operation_id {
            check_oplog_id("operation_id", id)?;
        }
        Ok(())
    }
}

impl RestoreParams {
    pub fn validate(&self) -> Result<(), Invalid> {
        check_oplog_id_prefix("snapshot_id", &self.snapshot_id)?;
        check_confirmation(self.confirmation.as_ref().map(ConfirmationToken::as_str))
    }
}

impl TimelineParams {
    pub fn validate(&self) -> Result<(), Invalid> {
        if let Some(since) = &self.since {
            parse_since(since)?;
        }
        if let Some(agent) = &self.agent {
            check_agent_id(agent)?;
        }
        if self.limit.is_some_and(|l| l == 0 || l > TIMELINE_MAX_LIMIT) {
            return Err(Invalid::new("limit", "out of range"));
        }
        if self
            .only_worktree
            .as_ref()
            .is_some_and(|w| w.is_empty() || w.len() > 4096 || w.contains('\0'))
        {
            return Err(Invalid::new("only_worktree", "invalid path"));
        }
        Ok(())
    }
}

/// `timemachine.notices` parameters. `worktree` names the caller's worktree (as in `undo`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoticesParams {
    #[serde(default)]
    pub worktree: Option<String>,
    #[serde(default)]
    pub surface: Option<Surface>,
}

/// `timemachine.notices` result: what the caller's worktree has not been told yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoticesResult {
    /// The oldest first.
    pub notices: Vec<TmNotice>,
}

/// One notice, delivered once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TmNotice {
    pub notice_id: String,
    pub kind: TmNoticeKind,
    /// The operation the notice is about.
    pub operation_id: Option<String>,
    pub operation_kind: Option<TimelineOperationKind>,
    /// Where `raptor undo` takes the worktree back to.
    pub prior_snapshot_id: Option<String>,
    pub recorded_utc_ms: i64,
}

/// What a notice tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TmNoticeKind {
    /// An operation was cut half-way; `raptor undo` returns to its prior snapshot.
    Interruption,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::{AgentKind, AgentOrigin};
    use crate::mcp_view::MAX_MCP_NAME_CHARS;
    use serde_json::{Map, Value, json};

    const ID: &str = "0f8e2b7a-1c3d-4e5f-8a9b-0c1d2e3f4a5b";

    #[test]
    fn durations() {
        assert_eq!(parse_since("90s"), Ok(90));
        assert_eq!(parse_since("30m"), Ok(1800));
        assert_eq!(parse_since("2h"), Ok(7200));
        assert_eq!(parse_since("30d"), Ok(MAX_SINCE_SECS));
        for bad in [
            "",
            "m",
            "0m",
            "05m",
            "-5m",
            "5",
            "5w",
            "1.5h",
            "31d",
            " 5m",
            "5m ",
            "9999999999d",
            "5mm",
            "５m",
        ] {
            assert!(parse_since(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn agent_ids() {
        for ok in ["claude-1", "a", "claude:4242:1700000000", "codex_2.x"] {
            assert!(check_agent_id(ok).is_ok(), "{ok}");
        }
        let long = "a".repeat(65);
        for bad in [
            "",
            "-x",
            ".x",
            "a b",
            "a/b",
            "a\u{1b}[31m",
            "agente-ñ",
            long.as_str(),
        ] {
            assert!(check_agent_id(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn oplog_ids() {
        assert!(check_oplog_id("snapshot_id", ID).is_ok());
        for bad in [
            "",
            "HEAD",
            "0F8E2B7A-1C3D-4E5F-8A9B-0C1D2E3F4A5B",
            "0f8e2b7a1c3d4e5f8a9b0c1d2e3f4a5b",
            "0f8e2b7a-1c3d-4e5f-8a9b-0c1d2e3f4a5",
            "../../0f8e2b7a-1c3d-4e5f-8a9b-0c1d2e3f",
            "0f8e2b7a-1c3d-4e5f-8a9b-0c1d2e3f4a5g",
        ] {
            assert!(check_oplog_id("snapshot_id", bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn operation_names() {
        assert!(check_operation_name("checkout").is_ok());
        assert!(check_operation_name("rebase-onto-base").is_ok());
        for bad in ["", "Checkout", "-x", "a b", "a;rm", "a_b", &"a".repeat(65)] {
            assert!(check_operation_name(bad).is_err(), "{bad:?}");
        }
    }

    /// No parameter can carry the requester: a client that declares itself
    /// another agent or a human is refused before anything happens.
    #[test]
    fn the_requester_is_never_a_parameter() {
        for extra in [
            r#""actor":{"actor":"unattributed"}"#,
            r#""human":true"#,
            r#""agent_name":"claude-2""#,
            r#""requester":"claude-2""#,
            r#""channel":"cli""#,
        ] {
            let run = format!(r#"{{"operation":"create-worktree","worktree":"/r",{extra}}}"#);
            assert!(
                serde_json::from_str::<crate::catalog::PrepareParams>(&run).is_err(),
                "{extra}"
            );
            let undo = format!(r#"{{"worktree":"/r",{extra}}}"#);
            assert!(
                serde_json::from_str::<UndoParams>(&undo).is_err(),
                "{extra}"
            );
            let resolve = format!(r#"{{{extra}}}"#);
            assert!(
                serde_json::from_str::<ResolveParams>(&resolve).is_err(),
                "{extra}"
            );
        }
        // `agent` in an undo selects whose work, never who asks.
        let p: UndoParams = serde_json::from_str(r#"{"agent":"claude-2"}"#).unwrap();
        assert!(p.validate().is_ok());
    }

    #[test]
    fn param_validation() {
        let undo = |json: &str| serde_json::from_str::<UndoParams>(json).unwrap().validate();
        assert!(undo("{}").is_ok());
        assert!(undo(r#"{"since":"2h"}"#).is_ok());
        assert_eq!(undo(r#"{"since":"2 hours"}"#).unwrap_err().field, "since");
        assert_eq!(undo(r#"{"agent":"x y"}"#).unwrap_err().field, "agent");
        assert_eq!(
            undo(r#"{"operation_id":"latest"}"#).unwrap_err().field,
            "operation_id"
        );
        assert!(undo(r#"{"since":"2h","agent":"claude-1"}"#).is_ok());
        let restore = RestoreParams {
            worktree: None,
            snapshot_id: "../x".into(),
            surface: None,
            confirmation: None,
        };
        assert_eq!(restore.validate().unwrap_err().field, "snapshot_id");
        let mut run = crate::catalog::PrepareParams {
            operation: crate::catalog::OperationId::CreateWorktree,
            worktree: None,
            args: Map::new(),
            surface: None,
            session_env: Vec::new(),
        };
        assert!(run.validate().is_ok());
        for i in 0..=MAX_ARGS_KEYS {
            run.args.insert(format!("k{i}"), Value::Bool(true));
        }
        assert_eq!(run.validate().unwrap_err().field, "args");
        run.args = Map::from_iter([("k".into(), Value::String("x".repeat(MAX_ARGS_BYTES)))]);
        assert_eq!(run.validate().unwrap_err().field, "args");
        let timeline = TimelineParams {
            short_ids: false,
            worktree: None,
            only_worktree: None,
            since: None,
            agent: None,
            limit: Some(0),
        };
        assert!(timeline.validate().is_err());
    }

    /// Names of every property of a JSON schema.
    fn collect_fields(node: &Value, out: &mut Vec<String>) {
        match node {
            Value::Object(map) => {
                if let Some(Value::Object(props)) = map.get("properties") {
                    out.extend(props.keys().map(|k| k.to_lowercase()));
                }
                map.values().for_each(|v| collect_fields(v, out));
            }
            Value::Array(items) => items.iter().for_each(|v| collect_fields(v, out)),
            _ => {}
        }
    }

    fn entry(origin: EntryOrigin, actor: Actor, attribution: Attribution) -> TimelineEntry {
        TimelineEntry {
            short_id_len: None,
            id: "event:7".into(),
            origin,
            occurred_utc_ms: 1,
            utc_offset_s: 0,
            worktrees: vec![Untrusted::new("/r")],
            actor,
            inferred: None,
            attribution,
            protection: Protection {
                level: ProtectionLevel::None,
                snapshot_id: None,
            },
            files: ChangedFiles::Available {
                paths: vec![Untrusted::new("a.rs")],
                total: 1,
                first_parent: false,
            },
        }
    }

    /// ADR-GRP-013 § 6: no "human" anywhere in the schema, and nowhere to put
    /// a commit message or a file's content.
    #[test]
    fn timeline_schema_has_no_human_variant_and_no_message_field() {
        let schema = serde_json::to_value(schemars::schema_for!(TimelineResult)).unwrap();
        let mut fields = Vec::new();
        collect_fields(&schema, &mut fields);
        assert!(fields.contains(&"actor".to_owned()), "{fields:?}");
        for forbidden in ["message", "content", "subject", "author", "email", "body"] {
            assert!(
                !fields.iter().any(|f| f.contains(forbidden)),
                "{forbidden}: {fields:?}"
            );
        }
        let text = schema.to_string().to_lowercase();
        assert!(!text.contains("human"), "{text}");
        assert!(text.contains("unattributed"));
        assert!(serde_json::from_str::<Actor>(r#"{"actor":"human"}"#).is_err());
    }

    #[test]
    fn timeline_wire_form() {
        let git = entry(
            EntryOrigin::GitEvent {
                seq: 7,
                kind: crate::messages::GitEventKind::Commit,
                branch: Some(UntrustedName::new("feat-login")),
            },
            Actor::Unattributed,
            Attribution::Current,
        );
        let v = serde_json::to_value(&git).unwrap();
        assert_eq!(v["origin"]["entry"], "git-event");
        assert_eq!(v["origin"]["kind"], "commit");
        assert_eq!(v["origin"]["branch"]["untrusted"], "feat-login");
        assert_eq!(v["actor"]["actor"], "unattributed");
        assert_eq!(v["attribution"], "current");
        assert_eq!(v["protection"]["level"], "none");
        assert!(v["protection"]["snapshot_id"].is_null());
        assert_eq!(v["worktrees"][0]["untrusted"], "/r");
        assert_eq!(v["files"]["state"], "available");
        assert_eq!(v["files"]["paths"][0]["untrusted"], "a.rs");
        assert_eq!(v["files"]["first_parent"], false);
        let op = entry(
            EntryOrigin::Operation {
                operation_id: ID.into(),
                kind: TimelineOperationKind::Undo,
                subtype: None,
                state: TimelineOperationState::Finished,
                acted_on: vec![ActedOn::GitEvent(3), ActedOn::Snapshot(ID.into())],
            },
            Actor::Unattributed,
            Attribution::Recorded,
        );
        let v = serde_json::to_value(&op).unwrap();
        assert_eq!(v["origin"]["entry"], "operation");
        assert_eq!(v["origin"]["kind"], "undo");
        assert_eq!(v["origin"]["state"], "finished");
        assert_eq!(
            v["origin"]["acted_on"][0],
            json!({"target": "git-event", "id": 3})
        );
        assert_eq!(v["origin"]["acted_on"][1]["target"], "snapshot");
        assert_eq!(v["attribution"], "recorded");
        let back: TimelineEntry = serde_json::from_value(v).unwrap();
        assert_eq!(back, op);
        let none = serde_json::to_value(ChangedFiles::Unavailable).unwrap();
        assert_eq!(none, json!({"state": "unavailable"}));
        for (level, text) in [
            (ProtectionLevel::GuaranteedPrior, "guaranteed-prior"),
            (ProtectionLevel::HookPrior, "hook-prior"),
            (ProtectionLevel::Observation, "observation"),
            (ProtectionLevel::None, "none"),
        ] {
            assert_eq!(serde_json::to_value(level).unwrap(), text);
        }
    }

    #[test]
    fn timeline_params_validation() {
        let p = |json: &str| {
            serde_json::from_str::<TimelineParams>(json)
                .unwrap()
                .validate()
        };
        assert!(p(r#"{"agent":"unattributed"}"#).is_ok());
        assert!(p(r#"{"limit":200,"only_worktree":"/r"}"#).is_ok());
        assert!(p(r#"{"limit":201}"#).is_err());
        assert_eq!(
            p(r#"{"only_worktree":""}"#).unwrap_err().field,
            "only_worktree"
        );
        assert!(serde_json::from_str::<TimelineParams>(r#"{"human":true}"#).is_err());
    }

    /// A daemon that predates `only_worktree` refuses unknown fields: without the filter the
    /// field is not sent at all, not even as `null`.
    #[test]
    fn only_worktree_is_absent_from_the_wire_when_unused() {
        let none = TimelineParams {
            short_ids: false,
            worktree: Some("/r".into()),
            only_worktree: None,
            since: None,
            agent: None,
            limit: None,
        };
        let wire = serde_json::to_value(&none).unwrap();
        assert!(wire.get("only_worktree").is_none(), "{wire}");
        let some = TimelineParams {
            short_ids: false,
            only_worktree: Some("/r/wt".into()),
            ..none
        };
        assert_eq!(
            serde_json::to_value(&some).unwrap()["only_worktree"],
            "/r/wt"
        );
    }

    /// SEC-12: a branch with escapes travels marked, prints clean and is
    /// capped for MCP; the MCP projection has no paths.
    #[test]
    fn output_is_marked_and_bounded() {
        let evil = format!("feat/\u{1b}]52;c;cm0gLXJmIH4=\u{7}x{}", "y".repeat(400));
        let result = OperationRunResult {
            operation_id: ID.into(),
            prior_snapshot_id: ID.into(),
            fast_path: true,
            requester: RequesterView {
                actor: Actor::Agent {
                    kind: AgentKind::ClaudeCode,
                    name: None,
                    origin: AgentOrigin::Detected,
                },
                channel: RequestChannel::Mcp,
                via: ResolvedVia::Ancestry,
                confirmable: false,
            },
            changed_refs: vec![Untrusted::new(evil)],
            outcome: OperationOutcome::Done,
            layer: Layer::Mcp,
            git_output: Some(Untrusted::new("hook said hi")),
            commit: None,
            created: None,
        };
        let shown = result.changed_refs[0].sanitized();
        assert!(!shown.contains('\u{1b}') && !shown.contains('\u{7}'));
        let mcp = serde_json::to_value(result.for_mcp()).unwrap();
        let mut keys: Vec<_> = mcp.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "actor",
                "changed_refs",
                "operation_id",
                "outcome",
                "prior_snapshot_id"
            ]
        );
        // M-03 and SEC-12: never Git's output over MCP.
        assert!(!mcp.to_string().contains("hook said hi"));
        let r = &mcp["changed_refs"][0];
        assert!(r["untrusted"].as_str().unwrap().chars().count() <= MAX_MCP_NAME_CHARS);
        assert_eq!(r["truncated"], true);
    }

    /// A restore result travels and comes back intact; a field the client
    /// does not know is refused.
    #[test]
    fn restore_result_round_trip() {
        let result = RestoreResult {
            operation_id: ID.into(),
            prior_snapshot_id: ID.into(),
            target_snapshot_id: ID.into(),
            requester: RequesterView {
                actor: Actor::Unattributed,
                channel: RequestChannel::Cli,
                via: ResolvedVia::None,
                confirmable: false,
            },
            worktrees: vec![Untrusted::new("/r/feat-login")],
            recreated: vec![Untrusted::new("/r/feat-x")],
            refs: vec![Untrusted::new("refs/heads/feat-login")],
            kept_branches: vec![Untrusted::new("refs/heads/later")],
            not_returned_branches: vec![Untrusted::new("refs/heads/gone")],
            written: 3,
            removed: 1,
            not_restored: vec![NotRestored {
                path: Untrusted::new("a.rs"),
                reason: NotRestoredReason::Overlap,
                kept_at: None,
            }],
            warnings: vec!["stash-kept".into()],
        };
        let mut v = serde_json::to_value(&result).unwrap();
        assert_eq!(v["kept_branches"][0]["untrusted"], "refs/heads/later");
        assert_eq!(
            v["not_returned_branches"][0]["untrusted"],
            "refs/heads/gone"
        );
        let back: RestoreResult = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(back, result);
        v.as_object_mut()
            .unwrap()
            .insert("extra".into(), json!(true));
        assert!(serde_json::from_value::<RestoreResult>(v).is_err());
    }
}

#[cfg(test)]
mod confirmation_token_tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn the_params_debug_never_shows_the_token() {
        let undo: UndoParams =
            serde_json::from_value(serde_json::json!({ "confirmation": TOKEN })).unwrap();
        let restore: RestoreParams = serde_json::from_value(serde_json::json!({
            "snapshot_id": "00000000-0000-0000-0000-000000000001",
            "confirmation": TOKEN,
        }))
        .unwrap();
        for shown in [format!("{undo:?}"), format!("{restore:?}")] {
            assert!(!shown.contains(TOKEN), "{shown}");
            assert!(shown.contains("<hidden>"), "{shown}");
        }
        // The wire format is the plain string.
        assert_eq!(
            serde_json::to_value(&undo).unwrap()["confirmation"],
            serde_json::json!(TOKEN)
        );
    }
}

#[cfg(test)]
mod hook_prior_wire_tests {
    use super::*;

    #[test]
    fn hook_prior_snapshot_wire_shape() {
        let done = HookPriorSnapshot::Complete {
            snapshot_id: "s1".into(),
            reused: false,
        };
        let json = serde_json::to_value(&done).expect("serialize");
        assert_eq!(
            json,
            serde_json::json!({"outcome": "complete", "snapshotId": "s1", "reused": false})
        );
        let failed = HookPriorSnapshot::Failed {
            cause: HookPriorFailure::QuotaExceeded,
        };
        let json = serde_json::to_value(&failed).expect("serialize");
        assert_eq!(
            json,
            serde_json::json!({"outcome": "failed", "cause": "quota-exceeded"})
        );
        let back: HookPriorSnapshot = serde_json::from_value(json).expect("round trip");
        assert_eq!(back, failed);
    }
}
