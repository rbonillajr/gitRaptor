//! Types of `refs.list`: every local and remote-tracking branch of a repo (TS-CKP-007).
//!
//! Branch names and worktree paths are untrusted text (SEC-12). Nothing here is persisted.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Actor;
use crate::messages::CommitCountView;
use crate::untrusted::{Untrusted, UntrustedName};

/// Branches per response; the rest are counted in `total` and `cut` says so.
pub const MAX_REFS_PAGE: u32 = 500;
/// Bytes of the `name_contains` filter.
pub const MAX_REFS_FILTER_BYTES: usize = 256;
/// Deadline of one `refs.list` query, in milliseconds (the value of `DIFF_DEADLINE_MS`).
pub const REFS_DEADLINE_MS: u64 = 2_000;
/// Serialized response cap, under `MAX_MESSAGE_BYTES`.
pub const MAX_REFS_RESPONSE_BYTES: usize = 768 * 1024;

/// `refs.list` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RefsListParams {
    pub repo_id: String,
    /// Case-insensitive literal substring of the short branch name.
    #[serde(default)]
    pub name_contains: Option<String>,
}

/// `refs.list` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RefsList {
    pub computed_at_utc_ms: i64,
    pub outcome: RefsOutcome,
}

/// What the query found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum RefsOutcome {
    Listed {
        refs: Vec<RefEntry>,
        /// Every branch that passed the filter, also the ones that did not fit.
        total: u32,
        has_more: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cut: Option<RefsCut>,
    },
    /// The repo is known but not observed right now.
    RepoUnavailable {},
}

/// Why the list is shorter than `total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RefsCut {
    Count,
    Bytes,
}

/// Local branch or remote-tracking branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RefKind {
    Local,
    Remote,
}

/// One branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RefEntry {
    /// Full name: `refs/heads/x` or `refs/remotes/o/x`.
    pub name: UntrustedName,
    pub kind: RefKind,
    /// Full oid of the tip.
    pub tip: String,
    /// Only local branches with `branch.<x>.remote` and `merge`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracking: Option<Tracking>,
    /// Root of the worktree that has the branch checked out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<Untrusted>,
    /// The oldest present session of that worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Actor>,
}

/// The upstream of a local branch and how far apart they are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Tracking {
    /// Short name, e.g. `origin/main`.
    pub upstream: UntrustedName,
    pub counts: TrackingCounts,
}

/// Ahead/behind against the upstream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum TrackingCounts {
    Counted {
        ahead: CommitCountView,
        behind: CommitCountView,
    },
    UpstreamMissing,
    NotCounted,
}
