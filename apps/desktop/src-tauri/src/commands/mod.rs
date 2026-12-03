//! The closed list of IPC commands. It must match `commands.json` (a test checks it), and each
//! command needs its `allow-<command>` permission in `capabilities/main.json`.
//!
//! Never add a generic command that receives a channel method name.

pub mod app_info;
pub mod engine_autostart;
pub mod engine_autostart_offer;
pub mod engine_retry;
pub mod engine_watch;
pub mod fleet_open;
pub mod guard_blocks;
pub mod repo_pick;
pub mod write;

/// The invoke handler with every command of the list.
pub fn handler() -> impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        app_info::app_info,
        engine_watch::engine_watch,
        engine_retry::engine_retry,
        engine_autostart_offer::engine_autostart_offer,
        engine_autostart::engine_autostart,
        fleet_open::fleet_open,
        guard_blocks::guard_blocks,
        repo_pick::repo_pick,
        write::repo_add::repo_add
    ]
}
