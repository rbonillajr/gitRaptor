//! Types of `log.page`: a page of the commits reachable from a ref or an oid (TS-CKP-007).
//!
//! Subjects, authors and ref names are untrusted text (SEC-12). Nothing here carries an email,
//! a message body, a committer or an actor per commit, and nothing is persisted.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::untrusted::{Untrusted, UntrustedName};

/// Commits per page when `limit` is absent.
pub const DEFAULT_LOG_PAGE: u32 = 50;
/// Largest `limit`.
pub const MAX_LOG_PAGE: u32 = 200;
/// Commits examined per request.
pub const MAX_LOG_EXAMINED: u32 = 10_000;
/// Bytes of a commit subject.
pub const MAX_LOG_SUMMARY_BYTES: usize = 256;
/// Bytes of an author name.
pub const MAX_LOG_AUTHOR_BYTES: usize = 256;
/// Bytes of the `text` and `author` filters.
pub const MAX_LOG_FILTER_BYTES: usize = 256;
/// Parents listed per commit; `parents_total` says the rest.
pub const MAX_LOG_PARENTS: usize = 16;
/// Bytes of a ref in `rev` and `base`.
pub const MAX_LOG_REF_BYTES: usize = 1_024;
/// Characters of a cursor (lowercase hex).
pub const LOG_CURSOR_LEN: usize = 32;
/// Cursors kept per connection.
pub const MAX_LOG_CURSORS: usize = 8;
/// Life of a cursor, in milliseconds.
pub const LOG_CURSOR_TTL_MS: u64 = 600_000;
/// Deadline of one `log.page` query, in milliseconds.
pub const LOG_DEADLINE_MS: u64 = 2_000;
/// Serialized response cap, under `MAX_MESSAGE_BYTES`.
pub const MAX_LOG_RESPONSE_BYTES: usize = 768 * 1024;

/// A starting point: a full ref name or a full oid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum LogRev {
    Ref(String),
    Oid(String),
}

/// `log.page` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogPageParams {
    pub repo_id: String,
    pub rev: LogRev,
    /// Excludes what is reachable from it (`base..rev`).
    #[serde(default)]
    pub base: Option<LogRev>,
    /// Case-insensitive literal substring of the subject.
    #[serde(default)]
    pub text: Option<String>,
    /// Case-insensitive literal substring of the author name.
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub cursor: Option<String>,
}

/// `log.page` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogPage {
    pub computed_at_utc_ms: i64,
    pub outcome: LogOutcome,
}

/// What the query found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum LogOutcome {
    Page {
        commits: Vec<LogCommit>,
        /// Commits examined by this request.
        examined: u32,
        /// Commits examined by the whole chain of cursors.
        examined_total: u64,
        has_more: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cut: Option<LogCut>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_cursor: Option<String>,
    },
    /// The cursor cannot be used: start again.
    Restart { reason: RestartReason },
    /// The repo is known but not observed right now.
    RepoUnavailable {},
}

/// Why the walk stopped before the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum LogCut {
    Examined,
    Time,
    WalkLimit,
    Bytes,
}

/// Why the app has to start again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RestartReason {
    Expired,
    TipMoved,
}

/// One commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogCommit {
    pub oid: String,
    pub parents: Vec<String>,
    pub parents_total: u32,
    pub summary: Untrusted,
    /// Name only, never the email.
    pub author: UntrustedName,
    pub committed_utc_ms: i64,
}
