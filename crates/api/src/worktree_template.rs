//! `cockpit.worktreePathTemplate`: a closed set of markers (DS-US-MCP-019 D2). Signature stub:
//! the bodies answer harmlessly wrong until T001 builds them.

use std::path::{Path, PathBuf};

/// A parsed template value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathTemplate {}

/// What a template expands with.
#[derive(Debug, Clone)]
pub struct TemplateInput<'a> {
    pub home: Option<&'a Path>,
    /// Parent of the main worktree.
    pub parent: &'a Path,
    /// Folder name of the main worktree.
    pub repo: &'a str,
    /// Already sanitized (`/` becomes `-`).
    pub branch: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateError {
    UnknownMarker,
    NotAbsolute,
    Unc,
    BadComponent,
    ReservedName,
    NoHome,
}

impl PathTemplate {
    /// # Errors
    /// Stub: always [`TemplateError::UnknownMarker`].
    pub fn parse(_text: &str) -> Result<Self, TemplateError> {
        Err(TemplateError::UnknownMarker)
    }

    /// # Errors
    /// Stub: always [`TemplateError::UnknownMarker`].
    pub fn render(&self, _input: &TemplateInput<'_>) -> Result<PathBuf, TemplateError> {
        Err(TemplateError::UnknownMarker)
    }
}

/// The final path rules: components of 1 to 255 bytes, no Windows device names.
///
/// # Errors
/// Stub: never.
pub fn check_final_path(_path: &Path) -> Result<(), TemplateError> {
    Ok(())
}
