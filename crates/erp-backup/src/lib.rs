//! Encrypted, verifiable backups for the ERP database.
//!
//! This crate holds the pieces that need no database and no clock: the error
//! type, `age` encryption, SHA-256 integrity, the JSON manifest and the backup
//! file-name helpers.

mod crypto;
mod error;
mod manifest;

pub use crypto::{decrypt_file, encrypt_file, generate_identity, sha256_file};
pub use error::{BackupError, Result};
pub use manifest::{Manifest, archive_name, manifest_name, parse_stamp};
