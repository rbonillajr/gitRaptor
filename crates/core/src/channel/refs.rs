//! `refs.list` (TS-CKP-007): the branches of a repo, answered from the query pool.
//!
//! The answer goes only to the connection that asked. The log line holds the repo id, the
//! duration, the number of refs and the cut; never a branch name, an oid or a filter.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gitraptor_api::messages::{
    CommitCountView, EngineStateView, HeadView, RepoStateView, SessionsListParams, WorktreeStatus,
};
use gitraptor_api::refs::{
    MAX_REFS_FILTER_BYTES, MAX_REFS_PAGE, MAX_REFS_RESPONSE_BYTES, REFS_DEADLINE_MS, RefEntry,
    RefKind, RefsCut, RefsList, RefsListParams, RefsOutcome, Tracking, TrackingCounts,
};
use gitraptor_api::rpc::{ErrorObject, Request, code};
use gitraptor_api::{Actor, Untrusted, UntrustedName};
use gitraptor_git::branches::{GitBranch, GitRefKind, TrackingState};
use gitraptor_git::{Count, ReadError, ReaderOptions, RepoReader};
use serde::Serialize;

use super::ServerCtx;
use super::bus::Outbox;
use super::diff::valid_repo_id;
use super::query::{QueryTable, QueryToken};
use crate::daemon::{Field, now_ms};

/// Slack under [`MAX_REFS_RESPONSE_BYTES`] for the envelope of the response.
const ENVELOPE_MARGIN: usize = 256;

fn invalid() -> ErrorObject {
    ErrorObject::new(code::INVALID_PARAMS, "invalid params")
}

/// Serves `refs.list`: `Err` is the answer, at once; `Ok` means the query is queued and its
/// answer will come from the pool.
pub(super) fn start(
    ctx: &ServerCtx,
    queries: &QueryTable,
    outbox: &Arc<Outbox>,
    request: &Request,
) -> Result<(), ErrorObject> {
    let params: RefsListParams = request.params().map_err(|_| invalid())?;
    if !valid_repo_id(&params.repo_id) {
        return Err(invalid());
    }
    if let Some(filter) = &params.name_contains
        && !valid_filter(filter, MAX_REFS_FILTER_BYTES)
    {
        return Err(invalid());
    }
    let repo = resolve_repo(ctx, &params.repo_id)?;
    let filter = params.name_contains;
    let repo_id = params.repo_id;
    let (worktrees, agents) = if repo.is_some() {
        (worktree_map(ctx, &repo_id), agent_map(ctx, &repo_id))
    } else {
        Default::default()
    };
    let common_dir = repo.map(|r| r.common_dir);

    let token = queries.register(&request.id).map_err(|busy| busy.error())?;
    let (table, outbox, id) = (queries.clone(), Arc::clone(outbox), request.id.clone());
    let logger = ctx.logger.clone();
    let job_token = token.clone();
    let deadline = Duration::from_millis(REFS_DEADLINE_MS);
    #[cfg(debug_assertions)]
    let deadline = ctx.config.test_diff_deadline.unwrap_or(deadline);
    let job = Box::new(move || {
        let started = Instant::now();
        table.run(&outbox, id.clone(), &job_token, |token: &QueryToken| {
            let (result, count, cut) = match &common_dir {
                Some(dir) => list(
                    dir,
                    filter.as_deref(),
                    &worktrees,
                    &agents,
                    started + deadline,
                    token,
                )?,
                None => (unavailable(), 0, "none"),
            };
            let ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
            logger.info(
                "refs_list",
                &[
                    ("repo", Field::Id(repo_id)),
                    ("ms", Field::Int(ms)),
                    ("refs", Field::Int(i64::try_from(count).unwrap_or(i64::MAX))),
                    ("cut", Field::Text(cut)),
                ],
            );
            Ok(result)
        });
    });
    if let Err(busy) = ctx.query.submit(job) {
        queries.finish(&request.id);
        return Err(busy.error());
    }
    Ok(())
}

/// 1 to `max` bytes and no control character (C0, DEL, C1).
fn valid_filter(filter: &str, max: usize) -> bool {
    !filter.is_empty() && filter.len() <= max && !filter.chars().any(char::is_control)
}

struct ReadyRepo {
    common_dir: PathBuf,
}

/// The repo in the engine's state: unknown with the engine observing is `not-found`; unknown
/// before that, or not ready, is the `repo-unavailable` result (`None`).
fn resolve_repo(ctx: &ServerCtx, repo_id: &str) -> Result<Option<ReadyRepo>, ErrorObject> {
    let (_, shared) = ctx.bus.snapshot();
    let Some(repo) = shared.repos.iter().find(|r| r.repo_id == repo_id) else {
        return if shared.engine.state == EngineStateView::Observing {
            Err(ErrorObject::new(code::NOT_FOUND, "not found"))
        } else {
            Ok(None)
        };
    };
    if repo.state != RepoStateView::Observed || repo.worktrees.is_empty() {
        return Ok(None);
    }
    Ok(Some(ReadyRepo {
        common_dir: PathBuf::from(repo.path.raw()),
    }))
}

/// Short branch name to the root of the `Ready` worktree that has it checked out.
fn worktree_map(ctx: &ServerCtx, repo_id: &str) -> HashMap<String, Untrusted> {
    let (_, shared) = ctx.bus.snapshot();
    let mut map = HashMap::new();
    let Some(repo) = shared.repos.iter().find(|r| r.repo_id == repo_id) else {
        return map;
    };
    for worktree in &repo.worktrees {
        if let WorktreeStatus::Ready {
            head: HeadView::Branch { name },
            ..
        } = &worktree.status
        {
            map.entry(name.raw().to_owned())
                .or_insert_with(|| worktree.path.clone());
        }
    }
    map
}

/// Worktree root to the actor of its oldest present session. A failed read leaves it empty:
/// the list is still useful without agents.
fn agent_map(ctx: &ServerCtx, repo_id: &str) -> HashMap<String, Actor> {
    let Ok((_, sessions)) = ctx.control.sessions_list(SessionsListParams {
        repo_id: Some(repo_id.to_owned()),
        include_ended: false,
        limit: None,
    }) else {
        return HashMap::new();
    };
    let mut oldest: HashMap<String, (i64, Actor)> = HashMap::new();
    for session in sessions {
        let root = session.worktree.raw().to_owned();
        let started = session.started_utc_ms;
        match oldest.get(&root) {
            Some((at, _)) if *at <= started => {}
            _ => {
                oldest.insert(root, (started, session.actor));
            }
        }
    }
    oldest.into_iter().map(|(k, (_, a))| (k, a)).collect()
}

fn unavailable() -> RefsList {
    RefsList {
        computed_at_utc_ms: now_ms(),
        outcome: RefsOutcome::RepoUnavailable {},
    }
}

fn count_view(count: Count) -> CommitCountView {
    match count {
        Count::Exact(count) => CommitCountView { count, exact: true },
        Count::AtLeast(count) => CommitCountView {
            count,
            exact: false,
        },
    }
}

fn entry(
    branch: GitBranch,
    worktrees: &HashMap<String, Untrusted>,
    agents: &HashMap<String, Actor>,
) -> RefEntry {
    let local = branch.kind == GitRefKind::Local;
    let worktree = local
        .then(|| worktrees.get(&branch.short).cloned())
        .flatten();
    let agent = worktree
        .as_ref()
        .and_then(|root| agents.get(root.raw()).cloned());
    RefEntry {
        name: UntrustedName::new(branch.name),
        kind: if local {
            RefKind::Local
        } else {
            RefKind::Remote
        },
        tip: branch.tip,
        tracking: branch.tracking.map(|(upstream, state)| Tracking {
            upstream: UntrustedName::new(upstream),
            counts: match state {
                TrackingState::Counted { ahead, behind } => TrackingCounts::Counted {
                    ahead: count_view(ahead),
                    behind: count_view(behind),
                },
                TrackingState::UpstreamMissing => TrackingCounts::UpstreamMissing,
                TrackingState::NotCounted => TrackingCounts::NotCounted,
            },
        }),
        worktree,
        agent,
    }
}

/// Reads and maps the branches: the result, how many refs it holds and the log name of the cut.
fn list(
    common_dir: &std::path::Path,
    filter: Option<&str>,
    worktrees: &HashMap<String, Untrusted>,
    agents: &HashMap<String, Actor>,
    deadline: Instant,
    token: &QueryToken,
) -> Result<(RefsList, usize, &'static str), ErrorObject> {
    let reader = match RepoReader::open(common_dir, &ReaderOptions::default()) {
        Ok(reader) => reader,
        Err(ReadError::Unavailable(_) | ReadError::Untrusted(_) | ReadError::NotARepository(_)) => {
            return Ok((unavailable(), 0, "none"));
        }
        Err(_) => return Err(failed()),
    };
    let listed = reader
        .branch_list(filter, MAX_REFS_PAGE as usize, deadline, &|| {
            token.is_cancelled()
        })
        .map_err(|_| failed())?;
    let total = u32::try_from(listed.total).unwrap_or(u32::MAX);
    let mut refs: Vec<RefEntry> = listed
        .branches
        .into_iter()
        .map(|b| entry(b, worktrees, agents))
        .collect();
    let mut has_more = refs.len() < listed.total;
    let mut cut = has_more.then_some(RefsCut::Count);
    // Bytes: drop refs from the end until the serialized answer fits.
    let limit = MAX_REFS_RESPONSE_BYTES - ENVELOPE_MARGIN;
    let mut size = serialized_len(&refs);
    while size > limit {
        let Some(last) = refs.pop() else { break };
        size = size.saturating_sub(serialized_len(&last) + 1);
        has_more = true;
        cut = Some(RefsCut::Bytes);
    }
    let name = match cut {
        None => "none",
        Some(RefsCut::Count) => "count",
        Some(RefsCut::Bytes) => "bytes",
    };
    let count = refs.len();
    Ok((
        RefsList {
            computed_at_utc_ms: now_ms(),
            outcome: RefsOutcome::Listed {
                refs,
                total,
                has_more,
                cut,
            },
        },
        count,
        name,
    ))
}

fn serialized_len<T: Serialize>(value: &T) -> usize {
    serde_json::to_vec(value).map_or(0, |v| v.len())
}

fn failed() -> ErrorObject {
    ErrorObject::new(code::INTERNAL, "refs failed")
}
