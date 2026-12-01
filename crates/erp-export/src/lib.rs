//! Report export for the Arabic ERP.
//!
//! A neutral, renderer-independent document model ([`ReportDoc`]) with
//! validation and money formatting. Renderers build on top of it:
//! [`render_pdf`] (A4 PDF, Arabic/English) and [`render_xlsx`] (single-sheet
//! Excel workbook).

pub mod doc;
pub mod error;
pub mod format;
mod pdf;
mod text;
mod xlsx;

pub use doc::{Cell, Column, ColumnKind, Lang, MAX_INDENT, ReportDoc, Row, RowStyle, Section};
pub use error::ExportError;
pub use format::format_money;
pub use pdf::{MAX_PDF_TEXT_CHARS, render_pdf};
pub use xlsx::render_xlsx;
