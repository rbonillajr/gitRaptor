//! The folder the window is about to add: kept by the supervisor with its raw path, which never
//! reaches the webview, and the command the user can paste instead of the OS factor.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use gitraptor_api::display::{NAME_MAX_CHARS, TEXT_MAX_CHARS, visible};

use super::shell_command;
use super::wire::{AddCommandDto, AddNotOffered, RepoTargetDto, TargetState};
use super::write_gate::WriteMode;

/// Source of the `t<n>` and `c<n>` ids: one counter for the process, so an id is never reused
/// after a reconnection and an old id of the webview cannot point at another folder.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// A fresh id with the prefix `t` (target) or `c` (candidate).
pub fn next_id(prefix: char) -> String {
    format!("{prefix}{}", NEXT_ID.fetch_add(1, Ordering::Relaxed))
}

/// The one folder waiting to be added.
#[derive(Debug, Clone)]
pub struct AddTarget {
    pub id: String,
    /// As the picker or the daemon gave it; never sent to the webview.
    pub raw_path: String,
    /// `repo.add` was already asked for this target: it is used once.
    pub adding: bool,
    /// What `repo.locate` said about the folder.
    pub state: TargetState,
}

impl AddTarget {
    /// The target as the webview sees it: escaped and cut name and path, never the raw path.
    #[must_use]
    pub fn dto(&self, mode: WriteMode, command: AddCommandDto) -> RepoTargetDto {
        let name = Path::new(&self.raw_path)
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        RepoTargetDto {
            target_id: self.id.clone(),
            name: visible(&name, NAME_MAX_CHARS),
            path: visible(&self.raw_path, TEXT_MAX_CHARS),
            state: self.state.clone(),
            mode,
            command,
        }
    }
}

/// The command to paste in a terminal to add `raw_path`: `raptor repo add -- <path>`, every
/// argument single-quoted. Not offered when the path is not absolute, `raptor` is unknown or an
/// argument could act on the terminal.
#[must_use]
pub fn command(raptor: Option<&Path>, raw_path: &str) -> AddCommandDto {
    if !Path::new(raw_path).is_absolute() {
        return not_offered(AddNotOffered::Invalid);
    }
    let Some(raptor) = raptor else {
        return not_offered(AddNotOffered::RaptorUnknown);
    };
    let Some(raptor) = raptor.to_str() else {
        return not_offered(AddNotOffered::RaptorUnknown);
    };
    match shell_command::posix(&[raptor, "repo", "add", "--", raw_path]) {
        Some(command) => AddCommandDto::Offered { command },
        None => not_offered(AddNotOffered::UnsafeText),
    }
}

fn not_offered(reason: AddNotOffered) -> AddCommandDto {
    AddCommandDto::NotOffered { reason }
}
