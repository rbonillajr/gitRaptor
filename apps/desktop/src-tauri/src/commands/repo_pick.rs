//! `repo_pick`: choose the folder to add, by the native folder dialog or from a discovered
//! candidate. The webview never sends a path.

use std::sync::atomic::{AtomicBool, Ordering};

use serde::Deserialize;
use tauri_plugin_dialog::DialogExt;

use crate::engine::supervisor::HubCmd;
use crate::engine::wire::TargetNoneCause;
use crate::engine::{EngineHub, PickRoute};
use crate::ipc::{self, CommandError};

/// Params of `repo_pick`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RepoPickParams {
    pub candidate_id: Option<String>,
}

/// Whether the native folder picker is open (one at a time).
static PICKER_OPEN: AtomicBool = AtomicBool::new(false);

/// Starts a pick; the folder arrives by the engine channel as `repoTarget` or `repoTargetNone`.
/// It is `async` because the folder dialog blocks and must not hold the main thread.
///
/// # Errors
///
/// [`CommandError::InvalidParams`] for a bad body or `candidateId`; [`CommandError::ReadOnly`]
/// in a read-only window; [`CommandError::NotWatching`] when no `engine_watch` started the
/// supervisor.
#[tauri::command]
pub async fn repo_pick(
    request: tauri::ipc::Request<'_>,
    app: tauri::AppHandle,
    hub: tauri::State<'_, EngineHub>,
) -> Result<serde_json::Value, CommandError> {
    let params: RepoPickParams = ipc::params(&request)?;
    match hub.pick(params.candidate_id)? {
        PickRoute::Candidate(candidate_id) => {
            hub.send_pick(HubCmd::PickCandidate { candidate_id })?;
        }
        PickRoute::Folder => {
            // One native picker at a time: a second request while it is open does nothing.
            if PICKER_OPEN.swap(true, Ordering::AcqRel) {
                return Ok(serde_json::json!({}));
            }
            let picked = tauri::async_runtime::spawn_blocking(move || {
                app.dialog().file().blocking_pick_folder()
            })
            .await;
            PICKER_OPEN.store(false, Ordering::Release);
            let cmd = match picked {
                Ok(Some(path)) => match path
                    .into_path()
                    .ok()
                    .and_then(|p| p.into_os_string().into_string().ok())
                {
                    Some(path) => HubCmd::Pick { path },
                    None => HubCmd::PickCancelled {
                        cause: TargetNoneCause::UnsupportedPath,
                    },
                },
                Ok(None) | Err(_) => HubCmd::PickCancelled {
                    cause: TargetNoneCause::Cancelled,
                },
            };
            hub.send_pick(cmd)?;
        }
    }
    Ok(serde_json::json!({}))
}
