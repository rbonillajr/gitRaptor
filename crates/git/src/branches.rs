//! The branches of a repo with their tracking and ahead/behind, read with gitoxide
//! (TS-CKP-007). Reads only: nothing here writes to the repo or starts a process.

use std::time::Instant;

use crate::ReadError;
use crate::refname::RefName;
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

/// Commits walked per side when counting ahead/behind; the same cap as the stream's counts.
const DIVERGENCE_WALK: u64 = 10_000;

impl RepoReader {
    /// Local branches first, then remote ones, each group by name; at most `max` of them.
    ///
    /// `name_contains` is a literal, case-insensitive substring of the short name. `total` counts
    /// every branch that passes it. Ahead/behind is counted only while `deadline` has not passed
    /// and `stop` says `false`, checked before each count; a later branch is `NotCounted`.
    ///
    /// # Errors
    /// [`ReadError::Unavailable`] when the refs cannot be read.
    pub fn branch_list(
        &self,
        name_contains: Option<&str>,
        max: usize,
        deadline: Instant,
        stop: &dyn Fn() -> bool,
    ) -> Result<GitBranchList, ReadError> {
        let needle = name_contains.map(str::to_lowercase);
        let passes = |short: &str| {
            needle
                .as_deref()
                .is_none_or(|n| short.to_lowercase().contains(n))
        };
        let mut all: Vec<GitBranch> = Vec::new();
        for (kind, prefix, found) in [
            (GitRefKind::Local, "refs/heads/", self.local_branches()?),
            (GitRefKind::Remote, "refs/remotes/", self.remote_branches()?),
        ] {
            let mut group: Vec<GitBranch> = found
                .into_iter()
                .filter(|b| passes(&b.name))
                .map(|b| GitBranch {
                    name: format!("{prefix}{}", b.name),
                    short: b.name,
                    kind,
                    tip: b.commit,
                    tracking: None,
                })
                .collect();
            group.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
            all.extend(group);
        }
        let total = all.len();
        all.truncate(max);
        for branch in &mut all {
            if branch.kind == GitRefKind::Local {
                branch.tracking = self.tracking_of(branch, deadline, stop);
            }
        }
        Ok(GitBranchList {
            branches: all,
            total,
        })
    }

    fn tracking_of(
        &self,
        branch: &GitBranch,
        deadline: Instant,
        stop: &dyn Fn() -> bool,
    ) -> Option<(String, TrackingState)> {
        let upstream = self.branch_upstream(&branch.short)?;
        // Deadline and stop are looked at before the count, never in the middle of it.
        if Instant::now() >= deadline || stop() {
            return Some((upstream, TrackingState::NotCounted));
        }
        let counted = (|| {
            let local = RefName::new(&branch.name).ok()?;
            let remote = RefName::new(&format!("refs/remotes/{upstream}")).ok()?;
            self.resolve_ref(&remote).ok()??;
            self.ahead_behind(&local, &remote, DIVERGENCE_WALK).ok()
        })();
        let state = match counted {
            Some((ahead, behind)) => TrackingState::Counted { ahead, behind },
            None => TrackingState::UpstreamMissing,
        };
        Some((upstream, state))
    }
}
