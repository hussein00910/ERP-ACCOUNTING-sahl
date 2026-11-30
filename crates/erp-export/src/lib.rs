//! Report export for the Arabic ERP.
//!
//! A neutral, renderer-independent document model ([`ReportDoc`]) with
//! validation and money formatting. Renderers (PDF, XLSX) build on top of it.

pub mod doc;
pub mod error;
pub mod format;

pub use doc::{Cell, Column, ColumnKind, Lang, ReportDoc, Row, RowStyle, Section};
pub use error::ExportError;
pub use format::format_money;
