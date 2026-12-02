//! One page of the commits reachable from a ref or an oid, read with gitoxide (TS-CKP-007).
//! Reads only: nothing here writes to the repo or starts a process, and no email is read.

use std::time::Instant;

use crate::ReadError;
use crate::diff::Lookup;
use crate::reader::RepoReader;

/// A starting point: a full ref name or a full oid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitRev {
    Ref(String),
    Oid(String),
}

/// Where a walk starts and what it hides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLogStart {
    pub rev: GitRev,
    pub base: Option<GitRev>,
}

/// What a cursor remembers of the previous page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLogResume {
    pub tip: String,
    pub hidden: Option<String>,
    pub position: u64,
    pub last: Option<String>,
}

/// Filters, already lowercased literals.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitLogFilter {
    pub text: Option<String>,
    pub author: Option<String>,
}

/// Caps of one request.
#[derive(Debug, Clone)]
pub struct GitLogLimits {
    pub limit: usize,
    pub max_examined: usize,
    pub max_summary_bytes: usize,
    pub max_author_bytes: usize,
    pub max_parents: usize,
    pub deadline: Instant,
}

/// One commit; it has no email field on purpose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLogCommit {
    pub id: String,
    pub parents: Vec<String>,
    pub parents_total: usize,
    pub summary: String,
    pub author: String,
    pub committed_s: i64,
    /// Position of the walk after consuming this commit (also with filters).
    pub position: u64,
}

/// Why the walk stopped before the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitLogCut {
    Examined,
    Time,
    WalkLimit,
}

/// A page and where the walk stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLogPage {
    pub commits: Vec<GitLogCommit>,
    pub tip: String,
    pub hidden: Option<String>,
    pub position: u64,
    pub last: Option<String>,
    pub examined: usize,
    pub has_more: bool,
    pub cut: Option<GitLogCut>,
}

/// What a page request produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitLogOutcome {
    Page(GitLogPage),
    TipMoved,
    Cancelled,
}

impl RepoReader {
    /// The first page with `resume: None`; the next ones with the cursor's entry.
    pub fn log_page(
        &self,
        start: &GitLogStart,
        resume: Option<&GitLogResume>,
        filter: &GitLogFilter,
        limits: &GitLogLimits,
        stop: &dyn Fn() -> bool,
    ) -> Result<Lookup<GitLogOutcome>, ReadError> {
        let _ = (start, resume, filter, limits, stop);
        Err(ReadError::Unavailable("not implemented".into()))
    }
}
