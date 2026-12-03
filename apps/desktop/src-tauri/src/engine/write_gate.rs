//! The write gate: decides from the connection's `hello` whether this window may write, and
//! admits or refuses each write before it is queued. Pure functions plus one atomic shared by the
//! command thread and the supervisor.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU8, Ordering};

use gitraptor_api::actor::Actor;
use gitraptor_api::messages::{ConnectionProfile, HelloResult};
use gitraptor_api::methods;
use gitraptor_api::scope::ConnectionRequester;
use serde::Serialize;

use crate::ipc::CommandError;

/// The `#[tauri::command]` fns of `commands/write/`, exactly.
pub const WRITE_COMMANDS: &[&str] = &["repo_add"];
/// Every daemon method the backend calls, exactly (checked by a test over `src-tauri/src`). A
/// story that calls another method appends it here.
pub const DAEMON_METHODS: &[&str] = &[
    methods::DISCOVERY_CANDIDATES,
    methods::ENGINE_SNAPSHOT,
    methods::EVENTS_UNSUBSCRIBE,
    methods::GRAPH_LANES,
    methods::GUARD_LOG,
    methods::GUARD_STATUS,
    methods::PREDICTION_LIST,
    methods::SCOPE_SNAPSHOT,
    methods::SCOPE_SUBSCRIBE,
    methods::SESSIONS_LIST,
    methods::REPO_LOCATE,
    methods::REPO_ADD,
];
/// The reserved ones: only `write_repo_add` in the supervisor passes them to the link.
pub const RESERVED_DAEMON_METHODS: &[&str] = &[methods::REPO_ADD];
/// Capability the daemon announces when it has the OS factor. Daemon-wide: it only counts when
/// this connection accepted it and is of the `desktop` class.
pub const CAP_OS_FACTOR: &str = "presence.os-factor";

/// Method every desktop-class connection lists in `hello.methods`.
const CONNECTION_DESKTOP: &str = "connection.desktop";

/// What this window may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum WriteMode {
    ReadOnly,
    CopyOnly,
    OsFactor,
}

/// How a write proves human presence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteKind {
    PerAction,
}

/// Proof that [`admit`] let a write through. Only `admit` can build one.
#[derive(Debug)]
pub struct WriteToken(());

/// The mode shared by `EngineHub` and the supervisor. Any unknown value reads `ReadOnly`, and
/// there is no lock to poison.
#[derive(Debug, Default)]
pub struct SharedMode(AtomicU8);

const RAW_READ_ONLY: u8 = 0;
const RAW_COPY_ONLY: u8 = 1;
const RAW_OS_FACTOR: u8 = 2;

impl SharedMode {
    /// Starts `ReadOnly`.
    #[must_use]
    pub fn new() -> Self {
        Self(AtomicU8::new(RAW_READ_ONLY))
    }

    #[must_use]
    pub fn load(&self) -> WriteMode {
        match self.0.load(Ordering::SeqCst) {
            RAW_COPY_ONLY => WriteMode::CopyOnly,
            RAW_OS_FACTOR => WriteMode::OsFactor,
            _ => WriteMode::ReadOnly,
        }
    }

    pub fn store(&self, mode: WriteMode) {
        let raw = match mode {
            WriteMode::ReadOnly => RAW_READ_ONLY,
            WriteMode::CopyOnly => RAW_COPY_ONLY,
            WriteMode::OsFactor => RAW_OS_FACTOR,
        };
        self.0.store(raw, Ordering::SeqCst);
    }

    #[cfg(test)]
    fn from_raw(raw: u8) -> Self {
        Self(AtomicU8::new(raw))
    }
}

/// Whether the window must not show repos: an agent opened it, or it is not known who did
/// (fails closed).
#[must_use]
pub fn restricted(hello: &HelloResult) -> bool {
    hello.profile == ConnectionProfile::Mcp
        || match &hello.requester {
            Some(ConnectionRequester::Resolved { actor, .. }) => {
                matches!(actor, Actor::Agent { .. })
            }
            Some(ConnectionRequester::Unverified) | None => true,
        }
}

/// The mode of a connection. `OsFactor` needs the capability in `accepted` (what this connection
/// accepted, not what the daemon announced) and `connection.desktop` in `hello.methods`.
#[must_use]
pub fn mode_for(hello: &HelloResult, accepted: &[String]) -> WriteMode {
    if restricted(hello) {
        WriteMode::ReadOnly
    } else if accepted.iter().any(|c| c == CAP_OS_FACTOR)
        && hello.methods.iter().any(|m| m == CONNECTION_DESKTOP)
    {
        WriteMode::OsFactor
    } else {
        WriteMode::CopyOnly
    }
}

/// Lets a write through. `command` is the IPC name, for the refusal line only.
///
/// # Errors
/// `ReadOnly` in `ReadOnly`, `PresenceUnavailable` in `CopyOnly`; both leave a log line.
pub fn admit(
    mode: WriteMode,
    kind: WriteKind,
    command: &'static str,
) -> Result<WriteToken, CommandError> {
    let WriteKind::PerAction = kind;
    match mode {
        WriteMode::OsFactor => Ok(WriteToken(())),
        WriteMode::ReadOnly => Err(refuse(command, CommandError::ReadOnly)),
        WriteMode::CopyOnly => Err(refuse(command, CommandError::PresenceUnavailable)),
    }
}

/// Lets a read that opens something (the folder picker) through: only `ReadOnly` refuses.
///
/// # Errors
/// `ReadOnly` in `ReadOnly`, with a log line.
pub fn admit_read(mode: WriteMode, command: &'static str) -> Result<(), CommandError> {
    match mode {
        WriteMode::ReadOnly => Err(refuse(command, CommandError::ReadOnly)),
        WriteMode::CopyOnly | WriteMode::OsFactor => Ok(()),
    }
}

fn refuse(command: &str, error: CommandError) -> CommandError {
    emit(refusal_line(command, &error.to_string()));
    error
}

/// The local telemetry line of a refusal: closed vocabulary, no paths, no ids.
#[must_use]
pub fn refusal_line(command: &str, code: &str) -> String {
    format!("desktop_write_refused command={command} code={code}")
}

thread_local! {
    static SINK: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

fn emit(line: String) {
    let kept = SINK.with(|sink| match sink.borrow_mut().as_mut() {
        Some(lines) => {
            lines.push(line.clone());
            true
        }
        None => false,
    });
    if !kept {
        eprintln!("{line}");
    }
}

/// Runs `f` and returns the refusal lines it logged on this thread instead of printing them.
pub fn capture_refusals<R>(f: impl FnOnce() -> R) -> Vec<String> {
    let previous = SINK.with(|sink| sink.borrow_mut().replace(Vec::new()));
    drop(f());
    SINK.with(|sink| std::mem::replace(&mut *sink.borrow_mut(), previous))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_poisoned_mode_is_read_only() {
        for raw in [3, 4, 100, u8::MAX] {
            assert_eq!(SharedMode::from_raw(raw).load(), WriteMode::ReadOnly);
        }
        assert_eq!(SharedMode::from_raw(2).load(), WriteMode::OsFactor);
    }
}
