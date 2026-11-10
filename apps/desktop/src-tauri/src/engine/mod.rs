//! The app's way to the engine: the seam ([`link`]) and its real implementation through the
//! bundle's `raptor` ([`launcher`]), the connection loop ([`supervisor`]) and what it sends to the
//! webview ([`wire`], [`ingest`], [`seq`]).

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

pub mod add_target;
pub mod autostart;
pub mod exception_command;
pub mod ingest;
pub mod launcher;
pub mod link;
mod prediction;
pub mod seq;
pub mod shell_command;
pub mod supervisor;
pub mod wire;
pub mod write_gate;

use crate::ipc::CommandError;
use link::Connector;
use supervisor::{HubCmd, Sink, SupervisorHandle};

/// `retry` was asked before any `watch`: there is no supervisor to retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotWatching;

/// Where `repo_pick` goes: the native folder dialog or a discovered candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickRoute {
    Folder,
    Candidate(String),
}

/// Tauri state: one per process, owns the supervisor from the first `watch` until `shutdown`.
pub struct EngineHub {
    handle: Mutex<Option<SupervisorHandle>>,
    connector: Mutex<Option<Box<dyn Connector>>>,
    own_raptor: Option<PathBuf>,
    write_mode: Arc<write_gate::SharedMode>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Longest repo id the app passes on, in bytes.
const REPO_ID_MAX_BYTES: usize = 128;

fn valid_repo_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= REPO_ID_MAX_BYTES && !id.chars().any(char::is_control)
}

impl EngineHub {
    pub fn new(connector: Box<dyn Connector>, own_raptor: Option<PathBuf>) -> Self {
        Self {
            handle: Mutex::new(None),
            connector: Mutex::new(Some(connector)),
            own_raptor,
            write_mode: Arc::new(write_gate::SharedMode::new()),
        }
    }

    /// Starts the supervisor on the first call; later calls hand `sink` to the running one.
    pub fn watch(&self, sink: Sink) {
        let mut handle = lock(&self.handle);
        if let Some(running) = handle.as_ref() {
            running.send(HubCmd::Watch(sink));
        } else if let Some(connector) = lock(&self.connector).take() {
            *handle = Some(supervisor::spawn_with_mode(
                connector,
                self.own_raptor.clone(),
                sink,
                Arc::clone(&self.write_mode),
            ));
        }
    }

    /// Asks the supervisor to connect now, starting the engine when `start`.
    ///
    /// # Errors
    /// [`NotWatching`] when no `watch` has started the supervisor yet.
    pub fn retry(&self, start: bool) -> Result<(), NotWatching> {
        match lock(&self.handle).as_ref() {
            Some(running) if running.send(HubCmd::Retry { start }) => Ok(()),
            _ => Err(NotWatching),
        }
    }

    /// Asks the supervisor to open `repo_id`'s scope. The id is checked first, so a bad one is
    /// `invalid-params` even before any `watch`.
    ///
    /// # Errors
    /// [`CommandError::InvalidParams`] for an empty id, one over 128 bytes or one with control
    /// characters; [`CommandError::NotWatching`] when no `watch` has started the supervisor yet.
    pub fn open(&self, repo_id: String) -> Result<(), CommandError> {
        if !valid_repo_id(&repo_id) {
            return Err(CommandError::InvalidParams);
        }
        match lock(&self.handle).as_ref() {
            Some(running) if running.send(HubCmd::Open { repo_id }) => Ok(()),
            _ => Err(CommandError::NotWatching),
        }
    }

    /// Asks the supervisor to read the open repo's guard log.
    ///
    /// # Errors
    /// [`CommandError::InvalidParams`] for an invalid id; [`CommandError::NotWatching`] when no
    /// `watch` has started the supervisor yet.
    pub fn guard_blocks(&self, repo_id: String) -> Result<(), CommandError> {
        if !valid_repo_id(&repo_id) {
            return Err(CommandError::InvalidParams);
        }
        match lock(&self.handle).as_ref() {
            Some(running) if running.send(HubCmd::GuardBlocks { repo_id }) => Ok(()),
            _ => Err(CommandError::NotWatching),
        }
    }

    /// What this window may do on the current connection; `ReadOnly` outside a session.
    #[must_use]
    pub fn write_mode(&self) -> write_gate::WriteMode {
        self.write_mode.load()
    }

    /// Checks a `repo_pick` and says where it goes: the folder dialog or a discovered candidate.
    /// The order is id, gate, supervisor.
    ///
    /// # Errors
    /// [`CommandError::InvalidParams`] for a bad `candidate_id`; [`CommandError::ReadOnly`] in a
    /// read-only window; [`CommandError::NotWatching`] when no `watch` has started the supervisor.
    pub fn pick(&self, candidate_id: Option<String>) -> Result<PickRoute, CommandError> {
        if candidate_id.as_deref().is_some_and(|id| !valid_repo_id(id)) {
            return Err(CommandError::InvalidParams);
        }
        write_gate::admit_read(self.write_mode(), "repo_pick")?;
        if lock(&self.handle).is_none() {
            return Err(CommandError::NotWatching);
        }
        Ok(candidate_id.map_or(PickRoute::Folder, PickRoute::Candidate))
    }

    /// Sends the supervisor an order that already passed [`EngineHub::pick`] (or a test's own).
    ///
    /// # Errors
    /// [`CommandError::NotWatching`] when there is no supervisor to take it.
    pub fn send_pick(&self, cmd: HubCmd) -> Result<(), CommandError> {
        match lock(&self.handle).as_ref() {
            Some(running) if running.send(cmd) => Ok(()),
            _ => Err(CommandError::NotWatching),
        }
    }

    /// Asks the supervisor to add the target `target_id`. This is the only way to queue a write:
    /// the order carries the token that only the gate can mint.
    ///
    /// # Errors
    /// [`CommandError::InvalidParams`] for a bad id; [`CommandError::ReadOnly`] or
    /// [`CommandError::PresenceUnavailable`] when the gate refuses; [`CommandError::NotWatching`]
    /// when no `watch` has started the supervisor.
    pub fn repo_add(&self, target_id: String) -> Result<(), CommandError> {
        if !valid_repo_id(&target_id) {
            return Err(CommandError::InvalidParams);
        }
        let token = write_gate::admit(
            self.write_mode(),
            write_gate::WriteKind::PerAction,
            "repo_add",
        )?;
        self.send_pick(HubCmd::RepoAdd { target_id, token })
    }

    /// Asks the supervisor to stop without waiting for its thread, so the process can exit while a
    /// connection attempt is in flight; a later `retry` reports [`NotWatching`].
    pub fn shutdown(&self) {
        if let Some(running) = lock(&self.handle).take() {
            running.shutdown_detached();
        }
    }
}
