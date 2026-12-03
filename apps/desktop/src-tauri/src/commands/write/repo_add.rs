//! Signature stub of US-DSK-001 T002 (params only, no command yet). The expert replaces this file.

use serde::Deserialize;

/// Params of `repo_add`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RepoAddParams {
    pub target_id: String,
}
