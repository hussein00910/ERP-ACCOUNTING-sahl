//! Export errors.

use std::fmt;

/// Failure while validating or rendering a report document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportError {
    /// The document model is malformed (caller bug).
    Invalid(String),
    /// A renderer failed to produce its output.
    Render(String),
    /// The document needs more layout work than a renderer allows (too many
    /// wrapped lines): the caller should ask for a smaller report.
    TooLarge(String),
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExportError::Invalid(msg) => write!(f, "invalid report document: {msg}"),
            ExportError::Render(msg) => write!(f, "render failed: {msg}"),
            ExportError::TooLarge(msg) => write!(f, "report too large to render: {msg}"),
        }
    }
}

impl std::error::Error for ExportError {}
