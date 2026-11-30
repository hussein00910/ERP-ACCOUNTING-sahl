//! Export errors.

use std::fmt;

/// Failure while validating or rendering a report document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportError {
    /// The document model is malformed (caller bug).
    Invalid(String),
    /// A renderer failed to produce its output.
    Render(String),
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExportError::Invalid(msg) => write!(f, "invalid report document: {msg}"),
            ExportError::Render(msg) => write!(f, "render failed: {msg}"),
        }
    }
}

impl std::error::Error for ExportError {}
