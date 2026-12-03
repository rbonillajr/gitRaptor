//! Signature stub of US-DSK-001 T001 (criterion tests W1..W3): bodies return the default and
//! hold no logic. The expert replaces this file whole.

use gitraptor_api::messages::HelloResult;
use gitraptor_api::methods;
use serde::Serialize;

use crate::ipc::CommandError;

pub const WRITE_COMMANDS: &[&str] = &[];
pub const DAEMON_METHODS: &[&str] = &[];
pub const RESERVED_DAEMON_METHODS: &[&str] = &[methods::REPO_ADD];
pub const CAP_OS_FACTOR: &str = "presence.os-factor";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum WriteMode {
    ReadOnly,
    CopyOnly,
    OsFactor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteKind {
    PerAction,
}

#[derive(Debug)]
pub struct WriteToken(());

#[derive(Default)]
pub struct SharedMode;

impl SharedMode {
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    #[must_use]
    pub fn load(&self) -> WriteMode {
        WriteMode::ReadOnly
    }

    pub fn store(&self, _mode: WriteMode) {}
}

#[must_use]
pub fn restricted(_hello: &HelloResult) -> bool {
    false
}

#[must_use]
pub fn mode_for(_hello: &HelloResult, _accepted: &[String]) -> WriteMode {
    WriteMode::ReadOnly
}

/// # Errors
/// Stub: always `ReadOnly`.
pub fn admit(
    _mode: WriteMode,
    _kind: WriteKind,
    _command: &'static str,
) -> Result<WriteToken, CommandError> {
    Err(CommandError::ReadOnly)
}

/// # Errors
/// Stub: always `ReadOnly`.
pub fn admit_read(_mode: WriteMode, _command: &'static str) -> Result<(), CommandError> {
    Err(CommandError::ReadOnly)
}

#[must_use]
pub fn refusal_line(_command: &str, _code: &str) -> String {
    String::new()
}

pub fn capture_refusals<R>(_f: impl FnOnce() -> R) -> Vec<String> {
    Vec::new()
}
