//! The cursors of `log.page`: random handles into a table owned by one connection.
#![allow(dead_code)] // stub until TS-CKP-007 T005 uses it

use std::collections::VecDeque;
use std::time::Instant;

use gitraptor_api::history::LogRev;

/// The parameters a cursor is bound to, as they arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::channel) struct LogKey {
    pub rev: LogRev,
    pub base: Option<LogRev>,
    pub text: Option<String>,
    pub author: Option<String>,
}

/// What a cursor remembers.
#[derive(Debug, Clone)]
pub(in crate::channel) struct LogCursorEntry {
    pub repo_id: String,
    pub params: LogKey,
    pub tip: String,
    pub hidden: Option<String>,
    pub position: u64,
    pub last: Option<String>,
    pub examined_total: u64,
    pub issued: Instant,
}

/// The cursors of one connection, oldest first.
#[derive(Default)]
pub(in crate::channel) struct LogCursors {
    #[allow(dead_code)]
    entries: VecDeque<(String, LogCursorEntry)>,
}

#[cfg(test)]
#[path = "cursor_tests.rs"]
mod tests;

impl LogCursors {
    /// Stores the entry and returns its handle; `None` when no random handle could be made.
    pub(in crate::channel) fn mint(
        &mut self,
        entry: LogCursorEntry,
        now: Instant,
    ) -> Option<String> {
        let _ = (entry, now);
        None
    }

    /// The entry of a handle that exists and has not expired.
    pub(in crate::channel) fn get(&self, id: &str, now: Instant) -> Option<&LogCursorEntry> {
        let _ = (id, now);
        None
    }
}
