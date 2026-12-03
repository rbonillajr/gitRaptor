//! `repo_add`: add the folder of the last `repo_pick` (the one write command of this list).

use serde::Deserialize;

use crate::engine::EngineHub;
use crate::ipc::{self, CommandError};

/// Params of `repo_add`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RepoAddParams {
    pub target_id: String,
}

/// Asks the supervisor to add the target `targetId`; the outcome arrives by the engine channel
/// as `repoAddResult`.
///
/// # Errors
///
/// [`CommandError::InvalidParams`] for a bad body or id; [`CommandError::ReadOnly`] or
/// [`CommandError::PresenceUnavailable`] when the write gate refuses;
/// [`CommandError::NotWatching`] when no `engine_watch` started the supervisor.
#[tauri::command]
pub fn repo_add(
    request: tauri::ipc::Request<'_>,
    hub: tauri::State<'_, EngineHub>,
) -> Result<serde_json::Value, CommandError> {
    let params: RepoAddParams = ipc::params(&request)?;
    hub.repo_add(params.target_id)?;
    Ok(serde_json::json!({}))
}
