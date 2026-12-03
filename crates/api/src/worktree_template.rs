//! `cockpit.worktreePathTemplate`: where a new worktree goes, as a closed set of markers.
//!
//! The markers are `~/` (only at the start: the home of the daemon's user), `<padre>` (the
//! parent of the main worktree), `<repo>` (its folder name) and `<rama>` (the branch, already
//! sanitized). Nothing else expands: no environment variables, no `~user`, no wildcards, no
//! `..`. A marker's value is data and is never expanded again. The result is absolute, has no
//! UNC prefix, each component is 1 to 255 bytes and the last one is never a Windows device name,
//! on every platform.

use std::path::{Component, Path, PathBuf};

/// Longest component of the final path, in bytes.
const MAX_COMPONENT_BYTES: usize = 255;

/// One piece of a parsed template.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Home,
    Parent,
    Repo,
    Branch,
    Literal(String),
}

/// A parsed template value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathTemplate {
    segments: Vec<Segment>,
}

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

/// Why a template, or the path it renders, is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateError {
    /// Something that is not one of the closed markers, or a character that would expand
    /// elsewhere (`$`, `%`, `~user`, wildcards, braces).
    UnknownMarker,
    /// The result is not an absolute path.
    NotAbsolute,
    /// A UNC path (`\\server\share` or `//server/share`).
    Unc,
    /// A component that is empty, `.` or `..`, or longer than 255 bytes.
    BadComponent,
    /// The last component is a Windows device name.
    ReservedName,
    /// `~/` with no home to expand it.
    NoHome,
}

impl TemplateError {
    /// A stable, closed description: never carries the template or the path.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnknownMarker => "unknown marker in the path template",
            Self::NotAbsolute => "the path is not absolute",
            Self::Unc => "UNC paths are not allowed",
            Self::BadComponent => "a path component is empty, relative or too long",
            Self::ReservedName => "the last component is a reserved device name",
            Self::NoHome => "no home directory for ~/",
        }
    }
}

impl std::fmt::Display for TemplateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for TemplateError {}

/// Characters that would mean an expansion somewhere else; a template never has them.
fn expands_elsewhere(c: char) -> bool {
    matches!(
        c,
        '$' | '%' | '~' | '*' | '?' | '[' | ']' | '{' | '}' | '<' | '>'
    ) || c.is_control()
}

fn is_unc(text: &str) -> bool {
    text.starts_with("//") || text.starts_with(r"\\")
}

impl PathTemplate {
    /// The template used when none is configured: `<padre>/<repo>-<rama>`.
    pub fn default_template() -> Self {
        Self {
            segments: vec![
                Segment::Parent,
                Segment::Literal("/".to_owned()),
                Segment::Repo,
                Segment::Literal("-".to_owned()),
                Segment::Branch,
            ],
        }
    }

    /// Parses a template value.
    ///
    /// # Errors
    /// [`TemplateError::Unc`] for a UNC template, [`TemplateError::BadComponent`] for a `..` or
    /// `.` component and [`TemplateError::UnknownMarker`] for anything outside the closed set.
    pub fn parse(text: &str) -> Result<Self, TemplateError> {
        if is_unc(text) {
            return Err(TemplateError::Unc);
        }
        if text
            .split(['/', '\\'])
            .any(|part| part == ".." || part == ".")
        {
            return Err(TemplateError::BadComponent);
        }
        let mut segments = Vec::new();
        let mut rest = text;
        if let Some(after) = rest.strip_prefix("~/") {
            segments.push(Segment::Home);
            segments.push(Segment::Literal("/".to_owned()));
            rest = after;
        }
        let mut literal = String::new();
        while let Some(c) = rest.chars().next() {
            if c == '<' {
                let end = rest.find('>').ok_or(TemplateError::UnknownMarker)?;
                let marker = match &rest[..=end] {
                    "<padre>" => Segment::Parent,
                    "<repo>" => Segment::Repo,
                    "<rama>" => Segment::Branch,
                    _ => return Err(TemplateError::UnknownMarker),
                };
                if !literal.is_empty() {
                    segments.push(Segment::Literal(std::mem::take(&mut literal)));
                }
                segments.push(marker);
                rest = &rest[end + 1..];
                continue;
            }
            if expands_elsewhere(c) {
                return Err(TemplateError::UnknownMarker);
            }
            literal.push(c);
            rest = &rest[c.len_utf8()..];
        }
        if !literal.is_empty() {
            segments.push(Segment::Literal(literal));
        }
        // Only `~/`, `<padre>` or a rooted literal can start an absolute path: anything else is
        // refused here, so a relative template never reaches the configuration.
        let rooted = match segments.first() {
            Some(Segment::Home | Segment::Parent) => true,
            Some(Segment::Literal(text)) => Path::new(text).has_root(),
            _ => false,
        };
        if !rooted {
            return Err(TemplateError::NotAbsolute);
        }
        Ok(Self { segments })
    }

    /// Renders the template with `input`; each marker is replaced once, its value literally.
    ///
    /// # Errors
    /// [`TemplateError::NoHome`] for `~/` without a home, and the rules of [`check_final_path`]
    /// plus [`TemplateError::NotAbsolute`] and [`TemplateError::Unc`] for the result.
    pub fn render(&self, input: &TemplateInput<'_>) -> Result<PathBuf, TemplateError> {
        let mut out = std::ffi::OsString::new();
        for segment in &self.segments {
            match segment {
                Segment::Home => {
                    let home = input.home.ok_or(TemplateError::NoHome)?;
                    out.push(home.as_os_str());
                }
                Segment::Parent => out.push(input.parent.as_os_str()),
                Segment::Repo => out.push(input.repo),
                Segment::Branch => out.push(input.branch),
                Segment::Literal(text) => out.push(text),
            }
        }
        let path = PathBuf::from(out);
        let text = path.as_os_str().to_string_lossy();
        if is_unc(&text) || has_unc_prefix(&path) {
            return Err(TemplateError::Unc);
        }
        if !path.is_absolute() {
            return Err(TemplateError::NotAbsolute);
        }
        check_final_path(&path)?;
        Ok(path)
    }
}

#[cfg(windows)]
fn has_unc_prefix(path: &Path) -> bool {
    use std::path::Prefix;
    matches!(
        path.components().next(),
        Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..) | Prefix::DeviceNS(_))
    )
}

#[cfg(not(windows))]
fn has_unc_prefix(_path: &Path) -> bool {
    false
}

/// Windows device names, refused as the last component on every platform.
const DEVICE_NAMES: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];

fn is_device_name(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or(component);
    if DEVICE_NAMES.iter().any(|d| stem.eq_ignore_ascii_case(d)) {
        return true;
    }
    let bytes = stem.as_bytes();
    // Compared as bytes: slicing the text could split a multibyte character.
    match bytes {
        [a, b, c, d] => {
            let head = [*a, *b, *c];
            (head.eq_ignore_ascii_case(b"COM") || head.eq_ignore_ascii_case(b"LPT"))
                && matches!(d, b'1'..=b'9')
        }
        _ => false,
    }
}

/// The final path rules: components of 1 to 255 bytes, none `.` or `..`, and a last component
/// that is not a Windows device name (with or without an extension, any case).
///
/// # Errors
/// [`TemplateError::BadComponent`] or [`TemplateError::ReservedName`].
pub fn check_final_path(path: &Path) -> Result<(), TemplateError> {
    let mut last = None;
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                let len = part.as_encoded_bytes().len();
                if len == 0 || len > MAX_COMPONENT_BYTES {
                    return Err(TemplateError::BadComponent);
                }
                last = Some(part);
            }
            Component::CurDir | Component::ParentDir => return Err(TemplateError::BadComponent),
            Component::RootDir | Component::Prefix(_) => {}
        }
    }
    let last = last.ok_or(TemplateError::BadComponent)?;
    if is_device_name(&last.to_string_lossy()) {
        return Err(TemplateError::ReservedName);
    }
    Ok(())
}
