//! `log.page` (TS-CKP-007): a page of commits with a cursor, answered from the query pool.
//!
//! The cursor is a random handle into a table owned by the connection: it never leaves it. The
//! answer goes only to the connection that asked. The log line holds the repo id, the duration,
//! the counts, the cut and whether the page resumed a cursor; never a ref, an oid, a filter, a
//! subject or an author.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use gitraptor_api::history::{
    DEFAULT_LOG_PAGE, LOG_CURSOR_LEN, LOG_DEADLINE_MS, LogCommit, LogCut, LogOutcome, LogPage,
    LogPageParams, LogRev, MAX_LOG_AUTHOR_BYTES, MAX_LOG_EXAMINED, MAX_LOG_FILTER_BYTES,
    MAX_LOG_PAGE, MAX_LOG_PARENTS, MAX_LOG_REF_BYTES, MAX_LOG_RESPONSE_BYTES,
    MAX_LOG_SUMMARY_BYTES, RestartReason,
};
use gitraptor_api::messages::{EngineStateView, RepoStateView};
use gitraptor_api::rpc::{ErrorObject, Request, code};
use gitraptor_api::{Untrusted, UntrustedName};
use gitraptor_git::diff::{Lookup, is_full_oid};
use gitraptor_git::history::{
    GitLogCut, GitLogFilter, GitLogLimits, GitLogOutcome, GitLogResume, GitLogStart, GitRev,
};
use gitraptor_git::{ReadError, ReaderOptions, RefName, RepoReader};
use serde::Serialize;

use super::ServerCtx;
use super::bus::Outbox;
use super::diff::valid_repo_id;
use super::query::{QueryTable, QueryToken};
use crate::daemon::{Field, now_ms};

pub(super) mod cursor;

use cursor::{LogCursorEntry, LogCursors, LogKey};

/// Slack under [`MAX_LOG_RESPONSE_BYTES`] for the envelope of the response.
const ENVELOPE_MARGIN: usize = 256;

fn invalid() -> ErrorObject {
    ErrorObject::new(code::INVALID_PARAMS, "invalid params")
}

fn not_found() -> ErrorObject {
    ErrorObject::new(code::NOT_FOUND, "not found")
}

fn failed() -> ErrorObject {
    ErrorObject::new(code::INTERNAL, "log failed")
}

/// The validated request.
struct Ask {
    repo_id: String,
    key: LogKey,
    limit: usize,
    /// The entry of the cursor the request carried, already compared with the parameters.
    resume: Option<LogCursorEntry>,
}

/// What a finished page says about itself, for the log line.
struct Line {
    commits: usize,
    examined: usize,
    cut: &'static str,
    resumed: bool,
}

/// Serves `log.page`: `Err` is the answer, at once; `Ok` means the query is queued and its
/// answer will come from the pool.
pub(super) fn start(
    ctx: &ServerCtx,
    queries: &QueryTable,
    cursors: &Arc<Mutex<LogCursors>>,
    outbox: &Arc<Outbox>,
    request: &Request,
) -> Result<(), ErrorObject> {
    let params: LogPageParams = request.params().map_err(|_| invalid())?;
    if !valid_repo_id(&params.repo_id) {
        return Err(invalid());
    }
    let limit = params.limit.unwrap_or(DEFAULT_LOG_PAGE);
    if !(1..=MAX_LOG_PAGE).contains(&limit) {
        return Err(invalid());
    }
    if !valid_rev(&params.rev) || params.base.as_ref().is_some_and(|b| !valid_rev(b)) {
        return Err(invalid());
    }
    for filter in [&params.text, &params.author].into_iter().flatten() {
        if !valid_filter(filter) {
            return Err(invalid());
        }
    }
    if params.cursor.as_deref().is_some_and(|c| !valid_cursor(c)) {
        return Err(invalid());
    }
    let key = LogKey {
        rev: params.rev,
        base: params.base,
        text: params.text,
        author: params.author,
    };
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let mut ask = Ask {
        repo_id: params.repo_id,
        key,
        limit,
        resume: None,
    };
    if let Some(handle) = &params.cursor {
        let found = lock(cursors).get(handle, Instant::now()).cloned();
        let Some(entry) = found else {
            // Unknown, foreign, tampered, expired or dropped: the same answer, no oracle.
            let repo_id = ask.repo_id;
            return queue(ctx, queries, outbox, request, repo_id, move |_, _| {
                Ok((restart(RestartReason::Expired), no_line()))
            });
        };
        if entry.repo_id != ask.repo_id || entry.params != ask.key {
            return Err(invalid());
        }
        ask.resume = Some(entry);
    }
    let common_dir = resolve_repo(ctx, &ask.repo_id)?;
    let repo_id = ask.repo_id.clone();
    match common_dir {
        None => queue(ctx, queries, outbox, request, repo_id, |_, _| {
            Ok(unavailable())
        }),
        Some(dir) => {
            let cursors = Arc::clone(cursors);
            queue(
                ctx,
                queries,
                outbox,
                request,
                repo_id,
                move |deadline, token| read_page(&dir, ask, deadline, token, &cursors),
            )
        }
    }
}

fn no_line() -> Line {
    Line {
        commits: 0,
        examined: 0,
        cut: "none",
        resumed: false,
    }
}

fn restart(reason: RestartReason) -> LogPage {
    LogPage {
        computed_at_utc_ms: now_ms(),
        outcome: LogOutcome::Restart { reason },
    }
}

fn lock(cursors: &Mutex<LogCursors>) -> MutexGuard<'_, LogCursors> {
    cursors.lock().unwrap_or_else(|e| e.into_inner())
}

/// A ref under `refs/heads/` or `refs/remotes/` that is a valid name, or a full oid.
fn valid_rev(rev: &LogRev) -> bool {
    match rev {
        LogRev::Ref(name) => {
            name.len() <= MAX_LOG_REF_BYTES
                && (name.starts_with("refs/heads/") || name.starts_with("refs/remotes/"))
                && RefName::new(name).is_ok()
        }
        LogRev::Oid(hex) => is_full_oid(hex),
    }
}

/// 1 to 256 bytes and no control character (C0, DEL, C1).
fn valid_filter(filter: &str) -> bool {
    !filter.is_empty()
        && filter.len() <= MAX_LOG_FILTER_BYTES
        && !filter.chars().any(char::is_control)
}

fn valid_cursor(cursor: &str) -> bool {
    cursor.len() == LOG_CURSOR_LEN
        && cursor
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The common directory of an observed repo: unknown with the engine observing is `not-found`;
/// unknown before that, or not ready, is the `repo-unavailable` result (`None`).
fn resolve_repo(ctx: &ServerCtx, repo_id: &str) -> Result<Option<PathBuf>, ErrorObject> {
    let (_, shared) = ctx.bus.snapshot();
    let Some(repo) = shared.repos.iter().find(|r| r.repo_id == repo_id) else {
        return if shared.engine.state == EngineStateView::Observing {
            Err(not_found())
        } else {
            Ok(None)
        };
    };
    if repo.state != RepoStateView::Observed || repo.worktrees.is_empty() {
        return Ok(None);
    }
    Ok(Some(PathBuf::from(repo.path.raw())))
}

fn git_rev(rev: &LogRev) -> GitRev {
    match rev {
        LogRev::Ref(name) => GitRev::Ref(name.clone()),
        LogRev::Oid(hex) => GitRev::Oid(hex.clone()),
    }
}

/// Registers the query on the connection and queues `work` in the pool, with the deadline of
/// the on-demand queries (overridable in debug builds, for the tests).
fn queue(
    ctx: &ServerCtx,
    queries: &QueryTable,
    outbox: &Arc<Outbox>,
    request: &Request,
    repo_id: String,
    work: impl FnOnce(Instant, &QueryToken) -> Result<(LogPage, Line), ErrorObject> + Send + 'static,
) -> Result<(), ErrorObject> {
    let token = queries.register(&request.id).map_err(|busy| busy.error())?;
    let (table, outbox, id) = (queries.clone(), Arc::clone(outbox), request.id.clone());
    let logger = ctx.logger.clone();
    let job_token = token.clone();
    let deadline = Duration::from_millis(LOG_DEADLINE_MS);
    #[cfg(debug_assertions)]
    let deadline = ctx.config.test_diff_deadline.unwrap_or(deadline);
    let job = Box::new(move || {
        let started = Instant::now();
        table.run(&outbox, id.clone(), &job_token, |token: &QueryToken| {
            let (page, line) = work(started + deadline, token)?;
            let ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
            let int = |n: usize| Field::Int(i64::try_from(n).unwrap_or(i64::MAX));
            logger.info(
                "log_page",
                &[
                    ("repo", Field::Id(repo_id)),
                    ("ms", Field::Int(ms)),
                    ("commits", int(line.commits)),
                    ("examined", int(line.examined)),
                    ("cut", Field::Text(line.cut)),
                    ("resumed", Field::Bool(line.resumed)),
                ],
            );
            Ok(page)
        });
    });
    if let Err(busy) = ctx.query.submit(job) {
        queries.finish(&request.id);
        return Err(busy.error());
    }
    Ok(())
}

fn unavailable() -> (LogPage, Line) {
    (
        LogPage {
            computed_at_utc_ms: now_ms(),
            outcome: LogOutcome::RepoUnavailable {},
        },
        no_line(),
    )
}

fn cut_name(cut: Option<LogCut>) -> &'static str {
    match cut {
        None => "none",
        Some(LogCut::Examined) => "examined",
        Some(LogCut::Time) => "time",
        Some(LogCut::WalkLimit) => "walk-limit",
        Some(LogCut::Bytes) => "bytes",
    }
}

fn serialized_len<T: Serialize>(value: &T) -> usize {
    serde_json::to_vec(value).map_or(0, |v| v.len())
}

/// Reads the page and mints the next cursor.
fn read_page(
    common_dir: &std::path::Path,
    ask: Ask,
    deadline: Instant,
    token: &QueryToken,
    cursors: &Mutex<LogCursors>,
) -> Result<(LogPage, Line), ErrorObject> {
    let reader = match RepoReader::open(common_dir, &ReaderOptions::default()) {
        Ok(reader) => reader,
        Err(ReadError::Unavailable(_) | ReadError::Untrusted(_) | ReadError::NotARepository(_)) => {
            return Ok(unavailable());
        }
        Err(_) => return Err(failed()),
    };
    let start = GitLogStart {
        rev: git_rev(&ask.key.rev),
        base: ask.key.base.as_ref().map(git_rev),
    };
    let resume = ask.resume.as_ref().map(|e| GitLogResume {
        tip: e.tip.clone(),
        hidden: e.hidden.clone(),
        position: e.position,
        last: e.last.clone(),
    });
    let filter = GitLogFilter {
        text: ask.key.text.as_deref().map(str::to_lowercase),
        author: ask.key.author.as_deref().map(str::to_lowercase),
    };
    let limits = GitLogLimits {
        limit: ask.limit,
        max_examined: MAX_LOG_EXAMINED as usize,
        max_summary_bytes: MAX_LOG_SUMMARY_BYTES,
        max_author_bytes: MAX_LOG_AUTHOR_BYTES,
        max_parents: MAX_LOG_PARENTS,
        deadline,
    };
    let outcome = reader.log_page(&start, resume.as_ref(), &filter, &limits, &|| {
        token.is_cancelled()
    });
    let git = match outcome {
        Ok(Lookup::Found(GitLogOutcome::Page(page))) => page,
        Ok(Lookup::Found(GitLogOutcome::TipMoved)) => {
            return Ok((restart(RestartReason::TipMoved), no_line()));
        }
        // The token is set: `run` answers `query-cancelled` whatever this says.
        Ok(Lookup::Found(GitLogOutcome::Cancelled)) => return Err(failed()),
        Ok(Lookup::Missing) => return Err(not_found()),
        Err(ReadError::InvalidInput(_)) => return Err(invalid()),
        Err(_) => return Err(failed()),
    };

    let mut position = git.position;
    let mut last = git.last.clone();
    let mut cut = git.cut.map(|c| match c {
        GitLogCut::Examined => LogCut::Examined,
        GitLogCut::Time => LogCut::Time,
        GitLogCut::WalkLimit => LogCut::WalkLimit,
    });
    let mut has_more = git.has_more;
    let mut commits: Vec<(LogCommit, u64)> = git
        .commits
        .into_iter()
        .map(|c| {
            let view = LogCommit {
                oid: c.id,
                parents: c.parents,
                parents_total: u32::try_from(c.parents_total).unwrap_or(u32::MAX),
                summary: Untrusted::new(c.summary),
                author: UntrustedName::new(c.author),
                committed_utc_ms: c.committed_s.saturating_mul(1_000),
            };
            (view, c.position)
        })
        .collect();

    // Bytes: a defense, the caps of a commit keep a page far below the limit. Commits go from
    // the end and the position follows the last one that stays.
    let limit = MAX_LOG_RESPONSE_BYTES - ENVELOPE_MARGIN;
    let mut size: usize = commits.iter().map(|(c, _)| serialized_len(c) + 1).sum();
    while size > limit {
        let Some((gone, _)) = commits.pop() else {
            break;
        };
        size = size.saturating_sub(serialized_len(&gone) + 1);
        has_more = true;
        cut = Some(LogCut::Bytes);
        match commits.last() {
            Some((c, p)) => {
                position = *p;
                last = Some(c.oid.clone());
            }
            None => {
                position = resume.as_ref().map_or(0, |r| r.position);
                last = resume.as_ref().and_then(|r| r.last.clone());
            }
        }
    }

    let examined = git.examined;
    let next_cursor = has_more
        .then(|| {
            let entry = LogCursorEntry {
                repo_id: ask.repo_id.clone(),
                params: ask.key.clone(),
                tip: git.tip.clone(),
                hidden: git.hidden.clone(),
                position,
                last,
                examined_total: position,
                issued: Instant::now(),
            };
            // The table is locked for the mint only, never during the walk.
            lock(cursors).mint(entry, Instant::now())
        })
        .flatten();
    let line = Line {
        commits: commits.len(),
        examined,
        cut: cut_name(cut),
        resumed: ask.resume.is_some(),
    };
    let page = LogPage {
        computed_at_utc_ms: now_ms(),
        outcome: LogOutcome::Page {
            commits: commits.into_iter().map(|(c, _)| c).collect(),
            examined: u32::try_from(examined).unwrap_or(u32::MAX),
            examined_total: position,
            has_more,
            cut,
            next_cursor,
        },
    };
    Ok((page, line))
}
