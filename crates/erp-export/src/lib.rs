//! Report export for the Arabic ERP.
//!
//! A neutral, renderer-independent document model ([`ReportDoc`]) with
//! validation and money formatting. Renderers (PDF, XLSX) build on top of it.

pub mod doc;
pub mod error;
pub mod format;
// consumed by pdf/xlsx renderers (next tasks)
#[cfg_attr(not(test), allow(dead_code))]
mod text;

pub use doc::{Cell, Column, ColumnKind, Lang, ReportDoc, Row, RowStyle, Section};
pub use error::ExportError;
pub use format::format_money;
