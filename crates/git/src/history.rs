//! One page of the commits reachable from a ref or an oid, read with gitoxide (TS-CKP-007).
//! Reads only: nothing here writes to the repo or starts a process, and no email is read.

use std::time::Instant;

use gix::bstr::ByteSlice;

use crate::ReadError;
use crate::diff::{Lookup, is_full_oid};
use crate::reader::RepoReader;
use crate::refname::RefName;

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

/// Commits between two looks at the deadline and the stop signal.
const CHECK_EVERY: u64 = 64;

/// A resolved start: the oids the cursor will pin.
struct Pinned {
    tip: gix::ObjectId,
    hidden: Option<gix::ObjectId>,
}

impl RepoReader {
    /// The first page with `resume: None`; the next ones with the cursor's entry.
    ///
    /// The walk goes newest commit time first from the pinned tip (hiding `base` when given) and
    /// resumes by skipping `position` commits and checking that the one before is `last`. Filters
    /// are literal substrings of the delivered (cut) summary and author name, already lowercase.
    /// Only the author name is read, never an email or the message body.
    ///
    /// # Errors
    /// [`ReadError::InvalidInput`] for a ref or an oid that is malformed and
    /// [`ReadError::Unavailable`] when an object cannot be read.
    pub fn log_page(
        &self,
        start: &GitLogStart,
        resume: Option<&GitLogResume>,
        filter: &GitLogFilter,
        limits: &GitLogLimits,
        stop: &dyn Fn() -> bool,
    ) -> Result<Lookup<GitLogOutcome>, ReadError> {
        let pinned = match resume {
            None => match self.pin_first(start, limits.deadline, stop)? {
                Some(pinned) => pinned,
                None => return Ok(Lookup::Missing),
            },
            Some(resume) => match self.pin_resumed(start, resume)? {
                Some(pinned) => pinned,
                None => return Ok(Lookup::Found(GitLogOutcome::TipMoved)),
            },
        };
        let mut platform = match pinned.hidden {
            Some(hidden) => self.only_in_walk(pinned.tip, hidden),
            None => self.repo.rev_walk([pinned.tip]),
        };
        platform = platform.sorting(gix::revision::walk::Sorting::ByCommitTime(
            gix::traverse::commit::simple::CommitTimeOrder::NewestFirst,
        ));
        let mut walk = platform
            .all()
            .map_err(|e| ReadError::Unavailable(format!("rev-walk: {e}")))?;
        let walk_err = |e: &dyn std::fmt::Display| ReadError::Unavailable(format!("rev-walk: {e}"));

        let text = filter.text.as_deref().map(str::to_lowercase);
        let author = filter.author.as_deref().map(str::to_lowercase);
        let mut page = GitLogPage {
            commits: Vec::new(),
            tip: pinned.tip.to_string(),
            hidden: pinned.hidden.map(|h| h.to_string()),
            position: 0,
            last: None,
            examined: 0,
            has_more: false,
            cut: None,
        };
        let mut ticks: u64 = 0;
        // Set when the loop pulled a commit it must not consume.
        let mut pending = false;

        // Skip the commits earlier pages consumed: order only, no subject or author read.
        let skip = resume.map_or(0, |r| r.position);
        while page.position < skip {
            if ticks.is_multiple_of(CHECK_EVERY) {
                if stop() {
                    return Ok(Lookup::Found(GitLogOutcome::Cancelled));
                }
                if Instant::now() >= limits.deadline {
                    // The skip itself did not fit: an empty page that keeps the position.
                    page.position = skip;
                    return Ok(Lookup::Found(GitLogOutcome::Page(self.timed_out_in_skip(
                        page, resume,
                    ))));
                }
            }
            ticks += 1;
            let Some(info) = walk.next() else {
                return Ok(Lookup::Found(GitLogOutcome::TipMoved));
            };
            let id = info.map_err(|e| walk_err(&e))?.id;
            page.position += 1;
            page.last = Some(id.to_string());
        }
        if let Some(resume) = resume
            && skip > 0
            && page.last != resume.last
        {
            return Ok(Lookup::Found(GitLogOutcome::TipMoved));
        }

        loop {
            let Some(info) = walk.next() else { break };
            let id = info.map_err(|e| walk_err(&e))?.id;
            if page.commits.len() >= limits.limit {
                pending = true;
                break;
            }
            if ticks.is_multiple_of(CHECK_EVERY) {
                if stop() {
                    return Ok(Lookup::Found(GitLogOutcome::Cancelled));
                }
                if Instant::now() >= limits.deadline {
                    page.cut = Some(GitLogCut::Time);
                    pending = true;
                    break;
                }
            }
            ticks += 1;
            if page.examined >= limits.max_examined {
                page.cut = Some(GitLogCut::Examined);
                pending = true;
                break;
            }
            if page.position >= crate::MAX_ANCESTRY_WALK as u64 {
                page.cut = Some(GitLogCut::WalkLimit);
                break;
            }
            page.position += 1;
            page.examined += 1;
            page.last = Some(id.to_string());
            let commit = self.log_commit(id, limits, page.position)?;
            let wanted = text
                .as_deref()
                .is_none_or(|t| commit.summary.to_lowercase().contains(t))
                && author
                    .as_deref()
                    .is_none_or(|a| commit.author.to_lowercase().contains(a));
            if wanted {
                page.commits.push(commit);
            }
        }
        page.has_more = pending;
        Ok(Lookup::Found(GitLogOutcome::Page(page)))
    }

    fn timed_out_in_skip(&self, mut page: GitLogPage, resume: Option<&GitLogResume>) -> GitLogPage {
        page.last = resume.and_then(|r| r.last.clone());
        page.cut = Some(GitLogCut::Time);
        page.has_more = true;
        page
    }

    /// Resolves the first page's start. `None`: nonexistent, unreachable or not a commit.
    fn pin_first(
        &self,
        start: &GitLogStart,
        deadline: Instant,
        stop: &dyn Fn() -> bool,
    ) -> Result<Option<Pinned>, ReadError> {
        let Some(tip) = self.resolve_rev(&start.rev)? else {
            return Ok(None);
        };
        let hidden = match &start.base {
            Some(base) => match self.resolve_rev(base)? {
                Some(id) => Some(id),
                None => return Ok(None),
            },
            None => None,
        };
        // Refs name what the graph shows; only an oid needs the reachability check.
        let oids: Vec<gix::ObjectId> = [Some((&start.rev, tip)), start.base.as_ref().zip(hidden)]
            .into_iter()
            .flatten()
            .filter(|(rev, _)| matches!(rev, GitRev::Oid(_)))
            .map(|(_, id)| id)
            .collect();
        if !oids.is_empty() && !self.reached_from_shown_refs(&oids, deadline, stop)? {
            return Ok(None);
        }
        for id in std::iter::once(tip).chain(hidden) {
            if self.repo.find_commit(id).is_err() {
                return Ok(None);
            }
        }
        Ok(Some(Pinned { tip, hidden }))
    }

    /// Checks a cursor's pinned oids against the refs now. `None`: a ref moved or vanished.
    fn pin_resumed(
        &self,
        start: &GitLogStart,
        resume: &GitLogResume,
    ) -> Result<Option<Pinned>, ReadError> {
        let parse = |hex: &str| gix::ObjectId::from_hex(hex.as_bytes()).ok();
        let (Some(tip), hidden) = (parse(&resume.tip), resume.hidden.as_deref().map(parse)) else {
            return Ok(None);
        };
        let hidden = match hidden {
            Some(None) => return Ok(None),
            Some(Some(id)) => Some(id),
            None => None,
        };
        if start.base.is_some() != hidden.is_some() {
            return Ok(None);
        }
        let unmoved = |rev: &GitRev, pinned: gix::ObjectId| match rev {
            GitRev::Oid(_) => Ok(true),
            GitRev::Ref(_) => Ok::<_, ReadError>(self.resolve_rev(rev)? == Some(pinned)),
        };
        if !unmoved(&start.rev, tip)? {
            return Ok(None);
        }
        if let (Some(base), Some(hidden)) = (&start.base, hidden)
            && !unmoved(base, hidden)?
        {
            return Ok(None);
        }
        Ok(Some(Pinned { tip, hidden }))
    }

    /// The oid a rev names; `None` for a ref that does not exist or an oid of another hash kind.
    fn resolve_rev(&self, rev: &GitRev) -> Result<Option<gix::ObjectId>, ReadError> {
        match rev {
            GitRev::Ref(name) => {
                let name = RefName::new(name)?;
                Ok(self
                    .resolve_ref(&name)?
                    .and_then(|hex| gix::ObjectId::from_hex(hex.as_bytes()).ok()))
            }
            GitRev::Oid(hex) => {
                if !is_full_oid(hex) {
                    return Err(ReadError::InvalidInput("invalid object id".into()));
                }
                Ok(gix::ObjectId::from_hex(hex.as_bytes()).ok())
            }
        }
    }

    fn log_commit(
        &self,
        id: gix::ObjectId,
        limits: &GitLogLimits,
        position: u64,
    ) -> Result<GitLogCommit, ReadError> {
        let bad = |e: &dyn std::fmt::Display| ReadError::Unavailable(format!("commit: {e}"));
        let commit = self.repo.find_commit(id).map_err(|e| bad(&e))?;
        let committed_s = commit.time().map_err(|e| bad(&e))?.seconds;
        let parents_total = commit.parent_ids().count();
        let parents = commit
            .parent_ids()
            .take(limits.max_parents)
            .map(|p| p.to_string())
            .collect();
        let message = commit.message_raw().map_err(|e| bad(&e))?;
        let first = message.split(|b| *b == b'\n').next().unwrap_or_default();
        let first = String::from_utf8_lossy(first);
        let author = commit.author().map_err(|e| bad(&e))?.name.to_str_lossy();
        Ok(GitLogCommit {
            id: id.to_string(),
            parents,
            parents_total,
            summary: cut_on_boundary(first.trim_end_matches('\r'), limits.max_summary_bytes)
                .to_owned(),
            author: cut_on_boundary(&author, limits.max_author_bytes).to_owned(),
            committed_s,
            position,
        })
    }
}

/// `text` cut to at most `max` bytes on a character boundary.
fn cut_on_boundary(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
