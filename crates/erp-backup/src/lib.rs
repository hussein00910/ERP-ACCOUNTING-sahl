//! Encrypted, verifiable backups for the ERP database.
//!
//! This crate holds the error type, `age` encryption, SHA-256 integrity, the
//! JSON manifest, the backup file-name helpers and thin wrappers around the
//! PostgreSQL client tools (`pg_dump`, `pg_restore`, `psql`), the off-machine
//! targets (a directory or `rclone`) and the retention policy.

mod crypto;
mod error;
mod manifest;
mod offsite;
mod pg;
mod retention;

pub use crypto::{decrypt_file, encrypt_file, generate_identity, sha256_file};
pub use error::{BackupError, Result};
pub use manifest::{Manifest, archive_name, manifest_name, parse_stamp};
pub use offsite::Offsite;
pub use pg::{PgConn, PgTools};
pub use retention::{Retention, select_expired};
