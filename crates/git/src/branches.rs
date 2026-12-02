//! The branches of a repo with their tracking and ahead/behind, read with gitoxide
//! (TS-CKP-007). Reads only: nothing here writes to the repo or starts a process.

use std::time::Instant;

use crate::ReadError;
use crate::reader::{Count, RepoReader};

/// Local branch or remote-tracking branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitRefKind {
    Local,
    Remote,
}

/// Ahead/behind of a local branch against its upstream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackingState {
    Counted { ahead: Count, behind: Count },
    UpstreamMissing,
    NotCounted,
}

/// One branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitBranch {
    /// `refs/heads/<short>` or `refs/remotes/<short>`.
    pub name: String,
    pub short: String,
    pub kind: GitRefKind,
    /// Full oid of the tip.
    pub tip: String,
    /// `(short upstream name, state)`.
    pub tracking: Option<(String, TrackingState)>,
}

/// The branches that fit and how many passed the filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitBranchList {
    pub branches: Vec<GitBranch>,
    pub total: usize,
}

impl RepoReader {
    /// Local branches first, then remote ones, each group by name; at most `max` of them.
    pub fn branch_list(
        &self,
        name_contains: Option<&str>,
        max: usize,
        deadline: Instant,
        stop: &dyn Fn() -> bool,
    ) -> Result<GitBranchList, ReadError> {
        let _ = (name_contains, max, deadline, stop);
        Err(ReadError::Unavailable("not implemented".into()))
    }
}
