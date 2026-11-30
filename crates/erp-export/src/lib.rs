//! Report export for the Arabic ERP.
//!
//! A neutral, renderer-independent document model ([`ReportDoc`]) with
//! validation and money formatting. Renderers build on top of it:
//! [`render_pdf`] (A4 PDF, Arabic/English) and, later, XLSX.

pub mod doc;
pub mod error;
pub mod format;
mod pdf;
mod text;

pub use doc::{Cell, Column, ColumnKind, Lang, ReportDoc, Row, RowStyle, Section};
pub use error::ExportError;
pub use format::format_money;
pub use pdf::render_pdf;
