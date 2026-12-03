//! The cursors of `log.page`: random handles into a table owned by one connection.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use gitraptor_api::history::{LOG_CURSOR_TTL_MS, LogRev, MAX_LOG_CURSORS};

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
    /// Commits the chain has searched so far; equals `position`, kept as the contract's field.
    #[allow(dead_code)]
    pub examined_total: u64,
    pub issued: Instant,
}

/// The cursors of one connection, oldest first.
#[derive(Default)]
pub(in crate::channel) struct LogCursors {
    entries: VecDeque<(String, LogCursorEntry)>,
}

/// Tries before giving up on a handle that collides: 128 random bits colliding is not expected
/// once, let alone repeatedly.
const MINT_TRIES: usize = 8;

impl LogCursors {
    /// Stores the entry and returns its handle; `None` when no random handle could be made.
    /// Past [`MAX_LOG_CURSORS`] the oldest entries go.
    pub(in crate::channel) fn mint(
        &mut self,
        entry: LogCursorEntry,
        now: Instant,
    ) -> Option<String> {
        let ttl = Duration::from_millis(LOG_CURSOR_TTL_MS);
        self.entries
            .retain(|(_, e)| now.saturating_duration_since(e.issued) < ttl);
        for _ in 0..MINT_TRIES {
            let mut bytes = [0u8; 16];
            getrandom::fill(&mut bytes).ok()?;
            let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            if self.entries.iter().any(|(known, _)| *known == id) {
                continue;
            }
            self.entries.push_back((id.clone(), entry));
            while self.entries.len() > MAX_LOG_CURSORS {
                self.entries.pop_front();
            }
            return Some(id);
        }
        None
    }

    /// The entry of a handle that exists and has not expired.
    pub(in crate::channel) fn get(&self, id: &str, now: Instant) -> Option<&LogCursorEntry> {
        let ttl = Duration::from_millis(LOG_CURSOR_TTL_MS);
        self.entries
            .iter()
            .find(|(known, _)| known == id)
            .map(|(_, entry)| entry)
            .filter(|entry| now.saturating_duration_since(entry.issued) < ttl)
    }
}

#[cfg(test)]
#[path = "cursor_tests.rs"]
mod tests;
