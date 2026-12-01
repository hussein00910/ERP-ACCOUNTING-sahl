//! Backup, verify and restore orchestration.
//!
//! A backup run dumps the database into a private temporary directory
//! `<dir>/.tmp-<stamp>` (mode 0700, files 0600 on unix), checks the dump's
//! table of contents, encrypts it with `age`, deletes the plaintext, writes the
//! manifest next to the archive, and only then `rename`s archive and manifest
//! into `dir`: a file under its final name is always complete. The temporary
//! directory is removed on success and on every error; if the future is
//! dropped mid-run a guard removes it, and [`sweep_temp`] removes whatever an
//! interrupted process left behind.
//!
//! Only after the archive is stored are the off-machine copy and the pruning
//! done. A failing off-machine copy is reported in the [`BackupReport`] (never
//! an `Err`, the local archive is safe by then) and prunes nothing remotely.
//!
//! Blocking work (encryption, hashing, std file system calls) runs on Tokio's
//! blocking pool, never on the executor thread.

use crate::crypto::{decrypt_file, encrypt_file, sha256_file};
use crate::error::{BackupError, Result};
use crate::manifest::{Manifest, archive_name, manifest_name, parse_stamp};
use crate::offsite::Offsite;
use crate::pg::{PgConn, PgTools};
use crate::retention::{Retention, select_expired};
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Prefix of every temporary directory this module creates inside a backup
/// directory; [`sweep_temp`] removes directories with this prefix.
const TEMP_PREFIX: &str = ".tmp-";

/// Everything one backup run needs. `recipient` is the `age` public key
/// (`age1…`); without a valid one no backup is made.
#[derive(Debug, Clone)]
pub struct BackupConfig {
    pub dir: PathBuf,
    pub recipient: String,
    pub conn: PgConn,
    pub pg: PgTools,
    pub offsite: Option<Offsite>,
    pub retention: Retention,
    /// Upper bound for `pg_dump` (the version probe included).
    pub dump_timeout: Duration,
}

/// What happened to the off-machine copy of this run's backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OffsiteStatus {
    NotConfigured,
    /// Archive and manifest were uploaded and their sizes verified on the target.
    Uploaded,
    /// The reason, free of the database password, the recipient and local or
    /// target directory paths (only file names remain).
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupReport {
    pub file_name: String,
    /// Size of the encrypted archive.
    pub size_bytes: u64,
    /// SHA-256 of the encrypted archive (what the manifest records).
    pub sha256: String,
    pub pg_dump_version: String,
    pub offsite: OffsiteStatus,
    /// Names deleted from `dir`, each archive before its manifest.
    pub pruned_local: Vec<String>,
    /// Names deleted from the off-machine target, each archive before its manifest.
    pub pruned_offsite: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifyReport {
    pub toc_entries: usize,
    /// Whether a manifest was given and its size and SHA-256 matched.
    pub sha256_checked: bool,
}

fn config(message: impl Into<String>) -> BackupError {
    BackupError::Config(message.into())
}

fn io_err(what: &str, path: &Path, e: &io::Error) -> BackupError {
    BackupError::Io(format!("{what} {}: {e}", path.display()))
}

/// Runs `f` on Tokio's blocking pool.
async fn blocking<T, F>(f: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| BackupError::Io(format!("background task failed: {e}")))?
}

/// A private temporary directory that is removed when this guard is dropped
/// (the cancellation path) or by [`TempDir::remove`] (every other path, on the
/// blocking pool).
struct TempDir {
    path: Option<PathBuf>,
}

impl TempDir {
    fn path(&self) -> &Path {
        self.path
            .as_deref()
            .expect("temporary directory already removed")
    }

    async fn remove(mut self) {
        if let Some(path) = self.path.take() {
            // Best effort: a leftover is found by `sweep_temp` at the next start.
            let _ = tokio::task::spawn_blocking(move || fs::remove_dir_all(path)).await;
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_dir_all(path);
        }
    }
}

/// Creates `path` (not its parents) with mode 0700 on unix; fails if it exists.
fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

/// Creates `dir` and missing parents; new directories get mode 0700 on unix.
/// An existing directory is left as it is.
fn create_backup_dir(dir: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|e| io_err("cannot create", dir, &e))
}

#[cfg(unix)]
fn set_private(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|e| io_err("cannot restrict", path, &e))
}

#[cfg(not(unix))]
fn set_private(_path: &Path) -> Result<()> {
    Ok(())
}

/// `Config` if `path` exists (as anything, a dangling symlink included).
fn refuse_existing(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(config(format!(
            "{} already exists; a backup never replaces an existing file",
            path.display()
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err("cannot inspect", path, &e)),
    }
}

/// Fails closed: no valid `age` recipient, no backup. The recipient is never
/// echoed in the error.
fn check_recipient(recipient: &str) -> Result<()> {
    recipient
        .trim()
        .parse::<age::x25519::Recipient>()
        .map(drop)
        .map_err(|_| config("no valid age recipient is configured; refusing to back up"))
}

fn check_stamp(stamp: &str) -> Result<()> {
    if parse_stamp(&archive_name(stamp)) == Some(stamp) {
        Ok(())
    } else {
        Err(config(format!(
            "backup stamp {stamp:?} is not of the form YYYYMMDDTHHMMSSZ"
        )))
    }
}

/// Makes a backup of `cfg.conn` named after `stamp` (`YYYYMMDDTHHMMSSZ`, from
/// the caller's clock) in `cfg.dir`, copies it off-machine if configured, and
/// applies the retention policy.
///
/// Errors: an invalid recipient or stamp, an existing final name for `stamp`,
/// or a leftover `<dir>/.tmp-<stamp>` (an interrupted or concurrent run with the
/// same stamp; it is not touched, [`sweep_temp`] removes leftovers at startup)
/// are [`BackupError::Config`]; the dump, check, encryption and storing steps
/// return their own errors, and then nothing under a final name is left and the
/// temporary directory is gone. Once the archive and manifest are stored, an
/// off-machine failure is only reported ([`OffsiteStatus::Failed`]); a failure
/// while pruning `dir` is an `Err` (the new backup is stored nonetheless).
pub async fn run_backup(cfg: &BackupConfig, stamp: &str) -> Result<BackupReport> {
    check_recipient(&cfg.recipient)?;
    check_stamp(stamp)?;
    let archive = archive_name(stamp);
    let manifest = manifest_name(stamp);

    let temp_path = {
        let (dir, archive, manifest) = (cfg.dir.clone(), archive.clone(), manifest.clone());
        let temp = cfg.dir.join(format!("{TEMP_PREFIX}{stamp}"));
        blocking(move || {
            create_backup_dir(&dir)?;
            refuse_existing(&dir.join(&archive))?;
            refuse_existing(&dir.join(&manifest))?;
            match create_private_dir(&temp) {
                Ok(()) => Ok(temp),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(config(format!(
                    "{} already exists (an interrupted or concurrent run); \
                     it is removed by the startup sweep",
                    temp.display()
                ))),
                Err(e) => Err(io_err("cannot create", &temp, &e)),
            }
        })
        .await?
    };
    let temp = TempDir {
        path: Some(temp_path),
    };
    let stored = produce_and_store(cfg, stamp, temp.path()).await;
    temp.remove().await;
    let stored = stored?;

    let mut report = BackupReport {
        file_name: archive.clone(),
        size_bytes: stored.size,
        sha256: stored.sha256,
        pg_dump_version: stored.pg_dump_version,
        offsite: OffsiteStatus::NotConfigured,
        pruned_local: Vec::new(),
        pruned_offsite: Vec::new(),
    };

    let uploaded = match &cfg.offsite {
        None => false,
        Some(target) => match upload(target, &cfg.dir, &archive, &manifest).await {
            Ok(()) => true,
            Err(e) => {
                // A failed upload may have left an object under its final name
                // (rclone size mismatch): remove this run's names, best effort,
                // so a half object is never taken for a valid backup.
                let _ = target.delete(&archive).await;
                let _ = target.delete(&manifest).await;
                report.offsite = OffsiteStatus::Failed(scrub(&e.to_string(), cfg));
                false
            }
        },
    };

    report.pruned_local = prune_local(&cfg.dir, stamp, &cfg.retention).await?;

    if let (true, Some(target)) = (uploaded, &cfg.offsite) {
        report.offsite = match prune_offsite(target, stamp, &cfg.retention).await {
            Ok(pruned) => {
                report.pruned_offsite = pruned;
                OffsiteStatus::Uploaded
            }
            Err((pruned, e)) => {
                report.pruned_offsite = pruned;
                OffsiteStatus::Failed(scrub(
                    &format!("uploaded and verified, but pruning the target failed: {e}"),
                    cfg,
                ))
            }
        };
    }
    Ok(report)
}

struct Stored {
    size: u64,
    sha256: String,
    pg_dump_version: String,
}

/// Dump → check → encrypt → delete plaintext → manifest → publish into `dir`.
async fn produce_and_store(cfg: &BackupConfig, stamp: &str, temp: &Path) -> Result<Stored> {
    let plain = temp.join(format!("erp-{stamp}.dump"));
    let archive = archive_name(stamp);
    let manifest = manifest_name(stamp);
    let enc = temp.join(&archive);
    let man = temp.join(&manifest);

    // Pre-create the dump file 0600: pg_dump truncates it and keeps the mode.
    {
        let plain = plain.clone();
        blocking(move || {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            options
                .open(&plain)
                .map(drop)
                .map_err(|e| io_err("cannot create", &plain, &e))
        })
        .await?;
    }

    let pg_dump_version = cfg.pg.dump(&cfg.conn, &plain, cfg.dump_timeout).await?;

    {
        let plain = plain.clone();
        blocking(move || {
            set_private(&plain)?;
            let len = fs::metadata(&plain)
                .map_err(|e| io_err("cannot inspect", &plain, &e))?
                .len();
            if len == 0 {
                return Err(BackupError::Integrity(
                    "pg_dump produced an empty file".into(),
                ));
            }
            Ok(())
        })
        .await?;
    }
    cfg.pg.toc_entries(&plain).await?;

    let (size, sha256) = {
        let (plain, enc, recipient) = (plain.clone(), enc.clone(), cfg.recipient.trim().to_owned());
        blocking(move || {
            encrypt_file(&plain, &enc, &recipient)?;
            // The plaintext goes as soon as the ciphertext is complete; if it
            // cannot be removed, nothing is published.
            fs::remove_file(&plain).map_err(|e| io_err("cannot remove", &plain, &e))?;
            let size = fs::metadata(&enc)
                .map_err(|e| io_err("cannot inspect", &enc, &e))?
                .len();
            Ok((size, sha256_file(&enc)?))
        })
        .await?
    };

    let record = Manifest {
        format_version: 1,
        stamp: stamp.to_owned(),
        file_name: archive.clone(),
        size_bytes: size,
        sha256: sha256.clone(),
        database: cfg.conn.database.clone(),
        pg_dump_version: pg_dump_version.clone(),
    };
    let dir = cfg.dir.clone();
    blocking(move || {
        // Written under the private temp dir, never under `dir` directly.
        record.write(&man)?;
        set_private(&man)?;
        fs::File::open(&man)
            .and_then(|f| f.sync_all())
            .map_err(|e| io_err("cannot sync", &man, &e))?;
        publish(&dir, &enc, &man, &archive, &manifest)
    })
    .await?;

    Ok(Stored {
        size,
        sha256,
        pg_dump_version,
    })
}

/// Moves the finished archive, then its manifest, into `dir`. The final names
/// are checked again right before (a run with the same stamp is excluded by
/// the temp directory, which is created exclusively). If the manifest cannot be
/// moved, the archive just moved is taken back out, so no archive is left
/// without its manifest.
fn publish(dir: &Path, enc: &Path, man: &Path, archive: &str, manifest: &str) -> Result<()> {
    let final_archive = dir.join(archive);
    let final_manifest = dir.join(manifest);
    refuse_existing(&final_archive)?;
    refuse_existing(&final_manifest)?;
    fs::rename(enc, &final_archive).map_err(|e| io_err("cannot move into", &final_archive, &e))?;
    if let Err(e) = fs::rename(man, &final_manifest) {
        let _ = fs::remove_file(&final_archive);
        return Err(io_err("cannot move into", &final_manifest, &e));
    }
    // Best effort: make the renames durable.
    #[cfg(unix)]
    let _ = fs::File::open(dir).and_then(|d| d.sync_all());
    Ok(())
}

async fn upload(target: &Offsite, dir: &Path, archive: &str, manifest: &str) -> Result<()> {
    // Archive first: a manifest on the target always has its archive.
    target.put(&dir.join(archive), archive).await?;
    target.put(&dir.join(manifest), manifest).await
}

/// Removes from an off-machine failure text everything that must not leave
/// this process: the local and target directory paths (file names remain), and,
/// defensively, the database password and the recipient.
fn scrub(text: &str, cfg: &BackupConfig) -> String {
    let mut paths: Vec<String> = Vec::new();
    let mut add = |p: &Path| {
        paths.push(p.display().to_string());
        if let Ok(abs) = std::path::absolute(p) {
            paths.push(abs.display().to_string());
        }
    };
    add(&cfg.dir);
    if let Some(Offsite::Dir(d)) = &cfg.offsite {
        add(d);
    }
    // Longest first, so a path is never half replaced by its own prefix.
    paths.retain(|p| !p.is_empty());
    paths.sort_by_key(|p| std::cmp::Reverse(p.len()));
    let mut out = text.to_owned();
    for p in &paths {
        out = out.replace(&format!("{p}{}", std::path::MAIN_SEPARATOR), "");
        out = out.replace(p.as_str(), "<dir>");
    }
    let mut secrets: Vec<&str> = vec![cfg.recipient.trim()];
    if let Some(password) = &cfg.conn.password {
        secrets.push(password);
    }
    for secret in secrets.into_iter().filter(|s| !s.is_empty()) {
        out = out.replace(secret, "***");
    }
    out
}

/// What to delete from a target whose backup names are `listing`, as groups
/// deleted in order: each expired archive followed by its manifest (when
/// listed), then manifests whose archive is gone and that are older than the
/// newest listed archive (left over by an interrupted prune; an upload or a
/// publish always stores the archive first, so a newer orphan may still be in
/// progress and is left alone). Names of `current` are never included, and
/// every name is a listed name that passes `parse_stamp`.
fn plan_prune(listing: &[String], current: &str, r: &Retention) -> Vec<Vec<String>> {
    let listed: BTreeSet<&str> = listing
        .iter()
        .map(String::as_str)
        .filter(|n| parse_stamp(n).is_some())
        .collect();
    let archives: BTreeSet<&str> = listed
        .iter()
        .filter(|n| n.ends_with(".dump.age"))
        .filter_map(|n| parse_stamp(n))
        .collect();

    let mut groups = Vec::new();
    // `select_expired` sees the current archive too, so `keep_recent` counts it;
    // it is filtered out here in case the caller's stamp is not the newest.
    let expired = select_expired(listing, r);
    for stamp in expired
        .iter()
        .filter(|n| n.ends_with(".dump.age"))
        .filter_map(|n| parse_stamp(n))
        .filter(|s| *s != current && archives.contains(s))
    {
        let group: Vec<String> = [archive_name(stamp), manifest_name(stamp)]
            .into_iter()
            .filter(|n| listed.contains(n.as_str()))
            .collect();
        groups.push(group);
    }

    if let Some(newest) = archives.last() {
        for name in listed.iter().filter(|n| n.ends_with(".manifest.json")) {
            if let Some(stamp) = parse_stamp(name)
                && stamp != current
                && !archives.contains(stamp)
                && stamp < *newest
            {
                groups.push(vec![(*name).to_owned()]);
            }
        }
    }
    groups
}

/// The backup file names directly in `dir` (regular files only).
fn list_local(dir: &Path) -> Result<Vec<String>> {
    let reader = fs::read_dir(dir).map_err(|e| io_err("cannot list", dir, &e))?;
    let mut names = Vec::new();
    for entry in reader {
        let entry = entry.map_err(|e| io_err("cannot list", dir, &e))?;
        let is_file = entry.file_type().is_ok_and(|t| t.is_file());
        if let (true, Ok(name)) = (is_file, entry.file_name().into_string())
            && parse_stamp(&name).is_some()
        {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// Applies retention to `dir`, from a fresh listing. Within a group the archive
/// goes first: a crash in between leaves an orphan manifest (removed by a later
/// prune), never an archive that lost its manifest. A file already gone is
/// skipped; any other failure stops pruning.
async fn prune_local(dir: &Path, current: &str, r: &Retention) -> Result<Vec<String>> {
    let (dir, current, r) = (dir.to_path_buf(), current.to_owned(), *r);
    blocking(move || {
        let listing = list_local(&dir)?;
        let mut pruned = Vec::new();
        for group in plan_prune(&listing, &current, &r) {
            for name in group {
                let path = dir.join(&name);
                match fs::remove_file(&path) {
                    Ok(()) => pruned.push(name),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(BackupError::Io(format!(
                            "the new backup is stored, but pruning {name} failed: {e}"
                        )));
                    }
                }
            }
        }
        Ok(pruned)
    })
    .await
}

/// Applies retention to the off-machine target, from a fresh listing of it.
/// Same order as [`prune_local`]; on failure, returns what was deleted so far.
async fn prune_offsite(
    target: &Offsite,
    current: &str,
    r: &Retention,
) -> std::result::Result<Vec<String>, (Vec<String>, BackupError)> {
    let listing = target.list().await.map_err(|e| (Vec::new(), e))?;
    let mut pruned = Vec::new();
    for group in plan_prune(&listing, current, r) {
        for name in group {
            if let Err(e) = target.delete(&name).await {
                return Err((pruned, e));
            }
            pruned.push(name);
        }
    }
    Ok(pruned)
}

/// Removes the `.tmp-*` directories in `dir` left by interrupted runs and
/// returns how many. Symlinks and files are never touched; a missing `dir` is
/// `Ok(0)`. Blocking: call it at startup, before any run (from async code, on
/// the blocking pool), since it would also remove a running backup's directory.
pub fn sweep_temp(dir: &Path) -> Result<usize> {
    let reader = match fs::read_dir(dir) {
        Ok(reader) => reader,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(io_err("cannot list", dir, &e)),
    };
    let mut removed = 0;
    for entry in reader {
        let entry = entry.map_err(|e| io_err("cannot list", dir, &e))?;
        // `file_type` does not follow symlinks.
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        let ours = entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(TEMP_PREFIX));
        if is_dir && ours {
            let path = entry.path();
            fs::remove_dir_all(&path).map_err(|e| io_err("cannot remove", &path, &e))?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Checks `archive` against `manifest` (when given) and decrypts it into a new
/// private temporary directory next to it. The manifest's `file_name` must be
/// the archive's file name, and its `size_bytes` and `sha256` (of the encrypted
/// file, as [`run_backup`] records them) must match; all of that is checked
/// before anything is decrypted.
async fn check_and_decrypt(
    archive: &Path,
    manifest: Option<&Path>,
    identity: &str,
) -> Result<(TempDir, PathBuf, bool)> {
    let checked = manifest.is_some();
    if let Some(manifest) = manifest {
        let (archive, manifest) = (archive.to_path_buf(), manifest.to_path_buf());
        blocking(move || check_against_manifest(&archive, &manifest)).await?;
    }

    let parent = match archive.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let temp_path = blocking(move || new_verify_dir(&parent)).await?;
    let temp = TempDir {
        path: Some(temp_path),
    };
    let plain = temp.path().join("decrypted.dump");
    let decrypted = {
        let (archive, plain, identity) =
            (archive.to_path_buf(), plain.clone(), identity.to_owned());
        blocking(move || decrypt_file(&archive, &plain, &identity)).await
    };
    match decrypted {
        Ok(()) => Ok((temp, plain, checked)),
        Err(e) => {
            temp.remove().await;
            Err(e)
        }
    }
}

fn check_against_manifest(archive: &Path, manifest: &Path) -> Result<()> {
    let record = Manifest::read(manifest)?;
    let name = archive.file_name().and_then(|n| n.to_str());
    if name != Some(record.file_name.as_str()) {
        return Err(BackupError::Integrity(format!(
            "the manifest describes {}, not {}",
            record.file_name,
            name.unwrap_or("this file")
        )));
    }
    let size = fs::metadata(archive)
        .map_err(|e| io_err("cannot inspect", archive, &e))?
        .len();
    if size != record.size_bytes {
        return Err(BackupError::Integrity(format!(
            "{} is {size} bytes, the manifest says {}",
            record.file_name, record.size_bytes
        )));
    }
    if sha256_file(archive)? != record.sha256 {
        return Err(BackupError::Integrity(format!(
            "the SHA-256 of {} does not match its manifest",
            record.file_name
        )));
    }
    Ok(())
}

/// A fresh `.tmp-verify-<pid>-<n>` directory (mode 0700) in `parent`.
fn new_verify_dir(parent: &Path) -> Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    for _ in 0..100 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!("{TEMP_PREFIX}verify-{}-{n}", std::process::id()));
        match create_private_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_err("cannot create", &path, &e)),
        }
    }
    Err(BackupError::Io(format!(
        "cannot create a temporary directory in {}",
        parent.display()
    )))
}

/// Checks that `archive` is intact and restorable: when `manifest` is given,
/// its file name, size and SHA-256 (of the encrypted file) must match; then the
/// archive is decrypted into a private temporary directory next to it and its
/// table of contents is read. The temporary directory is always removed.
pub async fn verify_archive(
    archive: &Path,
    manifest: Option<&Path>,
    identity: &str,
    pg: &PgTools,
) -> Result<VerifyReport> {
    let (temp, plain, sha256_checked) = check_and_decrypt(archive, manifest, identity).await?;
    let toc = pg.toc_entries(&plain).await;
    temp.remove().await;
    Ok(VerifyReport {
        toc_entries: toc?,
        sha256_checked,
    })
}

/// Restores `archive` into `target`, which must be empty: that is checked
/// first, before anything is decrypted. Then the same checks as
/// [`verify_archive`], then one `pg_restore` transaction (nothing is left
/// half-restored). `target` is always explicit, never taken from the
/// environment.
pub async fn restore_archive(
    archive: &Path,
    manifest: Option<&Path>,
    identity: &str,
    target: &PgConn,
    pg: &PgTools,
    timeout: Duration,
) -> Result<()> {
    pg.ensure_empty(target).await?;
    let (temp, plain, _) = check_and_decrypt(archive, manifest, identity).await?;
    let restored = async {
        pg.toc_entries(&plain).await?;
        pg.restore_into_empty(target, &plain, timeout).await
    }
    .await;
    temp.remove().await;
    restored
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::crypto::generate_identity;
    use crate::manifest::{Manifest, archive_name, manifest_name};
    use crate::test_support::install_script;
    use std::collections::BTreeSet;

    const STAMP: &str = "20261201T000000Z";
    const PASSWORD: &str = "sekrit-pw-123";
    const VERSION: &str =
        r#"if [ "$1" = "--version" ]; then echo "pg_dump (PostgreSQL) 16.99"; exit 0; fi"#;
    /// Writes a fake dump to `--file <out>` (argument 4).
    const DUMP_OK: &str = "printf 'PGDMP fake dump body' > \"$4\"";
    /// `pg_restore --list -- <file>`: only answers if the file is the decrypted dump.
    const RESTORE_OK: &str = "case \"$1\" in --list) grep -q 'PGDMP fake' \"$3\" || exit 9; \
         printf ';\\n1; 1 2 TABLE public a x\\n2; 3 4 TABLE public b x\\n';; esac";

    struct Fx {
        root: tempfile::TempDir,
        identity: String,
        recipient: String,
    }

    impl Fx {
        fn new() -> Self {
            let (identity, recipient) = generate_identity();
            let fx = Fx {
                root: tempfile::tempdir().unwrap(),
                identity,
                recipient,
            };
            std::fs::create_dir(fx.bin()).unwrap();
            fx.tool("pg_dump", &format!("{VERSION}\n{DUMP_OK}"));
            fx.tool("pg_restore", RESTORE_OK);
            fx.tool("psql", "echo 0");
            fx
        }

        fn bin(&self) -> PathBuf {
            self.root.path().join("bin")
        }

        fn dir(&self) -> PathBuf {
            self.root.path().join("backups")
        }

        fn tool(&self, name: &str, body: &str) {
            install_script(&self.bin().join(name), body);
        }

        fn pg(&self) -> PgTools {
            PgTools {
                bin_dir: Some(self.bin()),
            }
        }

        fn cfg(&self, offsite: Option<Offsite>) -> BackupConfig {
            BackupConfig {
                dir: self.dir(),
                recipient: self.recipient.clone(),
                conn: PgConn::from_url(&format!("postgres://erp:{PASSWORD}@127.0.0.1:1/erp"))
                    .unwrap(),
                pg: self.pg(),
                offsite,
                retention: Retention {
                    keep_recent: 2,
                    keep_months: 1,
                },
                dump_timeout: Duration::from_secs(20),
            }
        }

        /// Writes a fake (not decryptable) backup pair into `dir`.
        fn seed(&self, dir: &Path, stamp: &str, with_manifest: bool) {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(archive_name(stamp)), b"old archive").unwrap();
            if with_manifest {
                std::fs::write(dir.join(manifest_name(stamp)), b"{}").unwrap();
            }
        }
    }

    fn entries(dir: &Path) -> BTreeSet<String> {
        match std::fs::read_dir(dir) {
            Ok(rd) => rd
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect(),
            Err(_) => BTreeSet::new(),
        }
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn pair(stamp: &str) -> [String; 2] {
        [archive_name(stamp), manifest_name(stamp)]
    }

    fn no_temp_left(dir: &Path) {
        let left: Vec<_> = entries(dir)
            .into_iter()
            .filter(|n| n.starts_with(".tmp-"))
            .collect();
        assert!(left.is_empty(), "temporary directories left: {left:?}");
    }

    fn assert_no_secrets(text: &str, fx: &Fx, paths: &[&Path]) {
        assert!(!text.contains(PASSWORD), "password in {text:?}");
        assert!(!text.contains(&fx.recipient), "recipient in {text:?}");
        for p in paths {
            let p = p.display().to_string();
            assert!(!text.contains(&p), "path {p} in {text:?}");
        }
    }

    #[tokio::test]
    async fn a_successful_run_publishes_archive_and_manifest_only() {
        let fx = Fx::new();
        let report = run_backup(&fx.cfg(None), STAMP).await.unwrap();
        let [a, m] = pair(STAMP);
        assert_eq!(entries(&fx.dir()), set(&[&a, &m]));
        assert_eq!(report.file_name, a);
        assert_eq!(report.offsite, OffsiteStatus::NotConfigured);
        assert_eq!(report.pg_dump_version, "pg_dump (PostgreSQL) 16.99");
        let manifest = Manifest::read(&fx.dir().join(&m)).unwrap();
        assert_eq!(manifest.sha256, report.sha256);
        assert_eq!(manifest.size_bytes, report.size_bytes);
        assert_eq!(manifest.file_name, a);
        assert_eq!(manifest.database, "erp");
        let archive = std::fs::read(fx.dir().join(&a)).unwrap();
        assert!(archive.starts_with(b"age-encryption.org/v1"));
        assert!(!archive.windows(5).any(|w| w == b"PGDMP"));

        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&fx.dir()), 0o700);
        assert_eq!(mode(&fx.dir().join(&a)), 0o600);
        assert_eq!(mode(&fx.dir().join(&m)), 0o600);
    }

    #[tokio::test]
    async fn a_failing_pg_dump_is_a_tool_error_and_leaves_nothing() {
        let fx = Fx::new();
        fx.tool(
            "pg_dump",
            &format!(
                "{VERSION}\nprintf 'partial' > \"$4\"\necho 'pg_dump: error: boom' >&2\nexit 1"
            ),
        );
        let err = run_backup(&fx.cfg(None), STAMP).await.unwrap_err();
        assert!(
            matches!(
                err,
                BackupError::Tool {
                    tool: "pg_dump",
                    ..
                }
            ),
            "{err:?}"
        );
        assert_eq!(entries(&fx.dir()), BTreeSet::new());
    }

    #[tokio::test]
    async fn an_empty_dump_is_an_integrity_error_and_leaves_nothing() {
        let fx = Fx::new();
        fx.tool("pg_dump", &format!("{VERSION}\n: > \"$4\""));
        let err = run_backup(&fx.cfg(None), STAMP).await.unwrap_err();
        assert!(matches!(err, BackupError::Integrity(_)), "{err:?}");
        assert_eq!(entries(&fx.dir()), BTreeSet::new());
    }

    #[tokio::test]
    async fn a_dump_without_toc_entries_leaves_nothing() {
        let fx = Fx::new();
        fx.tool("pg_restore", "printf ';\\n; nothing\\n'");
        let err = run_backup(&fx.cfg(None), STAMP).await.unwrap_err();
        assert!(matches!(err, BackupError::Integrity(_)), "{err:?}");
        assert_eq!(entries(&fx.dir()), BTreeSet::new());
    }

    #[tokio::test]
    async fn a_missing_or_invalid_recipient_makes_no_backup_and_runs_no_tool() {
        let fx = Fx::new();
        let marker = fx.root.path().join("ran");
        fx.tool(
            "pg_dump",
            &format!("touch '{}'\n{VERSION}\n{DUMP_OK}", marker.display()),
        );
        for bad in ["", "   ", "age1notarecipient"] {
            let mut cfg = fx.cfg(None);
            cfg.recipient = bad.into();
            let err = run_backup(&cfg, STAMP).await.unwrap_err();
            assert!(matches!(err, BackupError::Config(_)), "{bad:?}: {err:?}");
        }
        assert!(!marker.exists(), "pg_dump must not run without a recipient");
        assert!(!fx.dir().exists());
    }

    #[tokio::test]
    async fn an_invalid_stamp_is_a_config_error() {
        let fx = Fx::new();
        for bad in ["", "../20261201T000000Z", "20261301T000000Z", "x"] {
            let err = run_backup(&fx.cfg(None), bad).await.unwrap_err();
            assert!(matches!(err, BackupError::Config(_)), "{bad:?}: {err:?}");
        }
        assert!(!fx.dir().exists());
    }

    #[tokio::test]
    async fn an_existing_final_name_is_a_config_error_and_is_not_touched() {
        for which in 0..2 {
            let fx = Fx::new();
            let name = pair(STAMP)[which].clone();
            std::fs::create_dir_all(fx.dir()).unwrap();
            std::fs::write(fx.dir().join(&name), b"precious").unwrap();
            let err = run_backup(&fx.cfg(None), STAMP).await.unwrap_err();
            assert!(matches!(err, BackupError::Config(_)), "{err:?}");
            assert_eq!(std::fs::read(fx.dir().join(&name)).unwrap(), b"precious");
            assert_eq!(entries(&fx.dir()), set(&[&name]));
        }
    }

    #[tokio::test]
    async fn a_second_run_with_the_same_stamp_is_a_config_error() {
        let fx = Fx::new();
        run_backup(&fx.cfg(None), STAMP).await.unwrap();
        let before = std::fs::read(fx.dir().join(archive_name(STAMP))).unwrap();
        let err = run_backup(&fx.cfg(None), STAMP).await.unwrap_err();
        assert!(matches!(err, BackupError::Config(_)), "{err:?}");
        assert_eq!(
            std::fs::read(fx.dir().join(archive_name(STAMP))).unwrap(),
            before
        );
        assert_eq!(entries(&fx.dir()), set(&[&pair(STAMP)[0], &pair(STAMP)[1]]));
    }

    #[tokio::test]
    async fn a_leftover_temp_dir_for_the_stamp_is_a_config_error_and_is_kept() {
        let fx = Fx::new();
        let leftover = fx.dir().join(format!(".tmp-{STAMP}"));
        std::fs::create_dir_all(&leftover).unwrap();
        std::fs::write(leftover.join("other-run"), b"x").unwrap();
        let err = run_backup(&fx.cfg(None), STAMP).await.unwrap_err();
        assert!(matches!(err, BackupError::Config(_)), "{err:?}");
        assert!(leftover.join("other-run").exists());
        assert_eq!(entries(&fx.dir()), set(&[&format!(".tmp-{STAMP}")]));
    }

    #[tokio::test]
    async fn a_failed_dir_upload_is_reported_not_returned_and_prunes_nothing_remote() {
        let fx = Fx::new();
        let remote = fx.root.path().join("remote");
        for s in ["20261101T000000Z", "20261102T000000Z", "20261103T000000Z"] {
            fx.seed(&remote, s, true);
        }
        // The final name on the remote is a non-empty directory: the upload's
        // rename fails (this works even when the tests run as root).
        std::fs::create_dir(remote.join(archive_name(STAMP))).unwrap();
        std::fs::write(remote.join(archive_name(STAMP)).join("inner"), b"y").unwrap();
        let remote_before = entries(&remote);

        let report = run_backup(&fx.cfg(Some(Offsite::Dir(remote.clone()))), STAMP)
            .await
            .unwrap();
        let OffsiteStatus::Failed(text) = &report.offsite else {
            panic!("expected Failed, got {:?}", report.offsite);
        };
        assert!(text.contains(&archive_name(STAMP)), "{text}");
        assert_no_secrets(text, &fx, &[&remote, &fx.dir(), fx.root.path()]);
        assert!(report.pruned_offsite.is_empty());
        assert_eq!(entries(&remote), remote_before);
        assert!(remote.join(archive_name(STAMP)).join("inner").exists());
        let [a, m] = pair(STAMP);
        assert_eq!(entries(&fx.dir()), set(&[&a, &m]));
    }

    fn rclone_calls(dir: &Path) -> Vec<Vec<String>> {
        std::fs::read_to_string(dir.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.split('\t').skip(1).map(str::to_owned).collect())
            .collect()
    }

    fn rclone(fx: &Fx, body: &str) -> Offsite {
        let log = fx.root.path().join("calls.log");
        let path = fx.bin().join("rclone");
        install_script(
            &path,
            &format!(
                "{{ printf 'CALL'; for a in \"$@\"; do printf '\\t%s' \"$a\"; done; printf '\\n'; }} >> '{}'\n{body}",
                log.display()
            ),
        );
        Offsite::parse("rclone:mega:erp", &path).unwrap()
    }

    #[tokio::test]
    async fn an_unreachable_rclone_remote_is_reported_and_prunes_nothing() {
        let fx = Fx::new();
        let o = rclone(
            &fx,
            "echo 'Failed to create file system: no route to host' >&2\nexit 7",
        );
        fx.seed(&fx.dir(), "20261101T000000Z", true);
        fx.seed(&fx.dir(), "20261102T000000Z", true);
        let report = run_backup(&fx.cfg(Some(o)), STAMP).await.unwrap();
        let OffsiteStatus::Failed(text) = &report.offsite else {
            panic!("expected Failed, got {:?}", report.offsite);
        };
        assert!(text.contains("no route to host"), "{text}");
        assert_no_secrets(text, &fx, &[&fx.dir(), fx.root.path()]);
        assert!(report.pruned_offsite.is_empty());
        let [a, m] = pair(STAMP);
        let calls = rclone_calls(fx.root.path());
        assert_eq!(calls[0][0], "copyto");
        // After the failed copy, only best-effort deletes of this run's names.
        assert_eq!(
            calls[1..].to_vec(),
            vec![
                vec!["deletefile".to_string(), format!("mega:erp/{a}")],
                vec!["deletefile".to_string(), format!("mega:erp/{m}")],
            ]
        );
        // The local copy is stored and local retention still ran.
        let [a1, m1] = pair("20261101T000000Z");
        assert_eq!(report.pruned_local, vec![a1, m1]);
        assert!(fx.dir().join(&a).exists() && fx.dir().join(&m).exists());
    }

    #[tokio::test]
    async fn a_size_mismatch_after_rclone_upload_removes_the_half_object() {
        let fx = Fx::new();
        let [a, m] = pair(STAMP);
        let o = rclone(
            &fx,
            &format!("case \"$1\" in lsf) printf '{a};1\\n';; esac"),
        );
        let report = run_backup(&fx.cfg(Some(o)), STAMP).await.unwrap();
        let OffsiteStatus::Failed(text) = &report.offsite else {
            panic!("expected Failed, got {:?}", report.offsite);
        };
        assert!(text.contains("bytes on the remote"), "{text}");
        let calls = rclone_calls(fx.root.path());
        let kinds: Vec<&str> = calls.iter().map(|c| c[0].as_str()).collect();
        assert_eq!(kinds, ["copyto", "lsf", "deletefile", "deletefile"]);
        assert_eq!(calls[2][1], format!("mega:erp/{a}"));
        assert_eq!(calls[3][1], format!("mega:erp/{m}"));
    }

    #[tokio::test]
    async fn local_pruning_tolerates_missing_manifests_and_ignores_foreign_names() {
        let fx = Fx::new();
        let d = fx.dir();
        fx.seed(&d, "20261101T000000Z", true); // expired
        fx.seed(&d, "20261110T000000Z", false); // expired, manifest missing
        fx.seed(&d, "20261120T000000Z", true); // kept (2nd newest)
        // Orphan manifest of an older archive that is already gone.
        std::fs::write(d.join(manifest_name("20261105T000000Z")), b"{}").unwrap();
        for junk in [
            "notes.txt",
            "erp-20261102T000000Z.dump.age.tmp",
            "erp-x.dump.age",
        ] {
            std::fs::write(d.join(junk), b"mine").unwrap();
        }
        std::fs::create_dir(d.join(archive_name("20261001T000000Z"))).unwrap();

        let report = run_backup(&fx.cfg(None), STAMP).await.unwrap();
        let pruned: BTreeSet<String> = report.pruned_local.iter().cloned().collect();
        let [a1, m1] = pair("20261101T000000Z");
        let a2 = archive_name("20261110T000000Z");
        let orphan = manifest_name("20261105T000000Z");
        assert_eq!(pruned, set(&[&a1, &m1, &a2, &orphan]));
        // An archive is always deleted before its manifest.
        let pos = |n: &str| report.pruned_local.iter().position(|x| x == n).unwrap();
        assert!(pos(&a1) < pos(&m1));

        let [a3, m3] = pair("20261120T000000Z");
        let [a, m] = pair(STAMP);
        assert_eq!(
            entries(&d),
            set(&[
                &a3,
                &m3,
                &a,
                &m,
                "notes.txt",
                "erp-20261102T000000Z.dump.age.tmp",
                "erp-x.dump.age",
                &archive_name("20261001T000000Z"),
            ])
        );
    }

    #[tokio::test]
    async fn the_archive_just_made_is_never_pruned_even_if_it_is_the_oldest() {
        let fx = Fx::new();
        fx.seed(&fx.dir(), "20261210T000000Z", true);
        fx.seed(&fx.dir(), "20261211T000000Z", true);
        let report = run_backup(&fx.cfg(None), STAMP).await.unwrap();
        assert!(report.pruned_local.is_empty(), "{:?}", report.pruned_local);
        assert!(fx.dir().join(archive_name(STAMP)).exists());
        assert!(fx.dir().join(manifest_name(STAMP)).exists());
    }

    #[test]
    fn sweep_temp_removes_only_temp_directories() {
        let root = tempfile::tempdir().unwrap();
        let d = root.path().join("backups");
        std::fs::create_dir(&d).unwrap();
        std::fs::create_dir(d.join(".tmp-20261201T000000Z")).unwrap();
        std::fs::write(d.join(".tmp-20261201T000000Z").join("erp.dump"), b"plain").unwrap();
        std::fs::create_dir_all(d.join(".tmp-verify-1-0").join("nested")).unwrap();
        std::fs::write(d.join(".tmp-file"), b"a file, not ours").unwrap();
        std::fs::create_dir(d.join("keep")).unwrap();
        std::fs::write(d.join(archive_name(STAMP)), b"a").unwrap();
        // A symlink named like a temp dir is not followed or removed.
        let outside = root.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("precious"), b"p").unwrap();
        std::os::unix::fs::symlink(&outside, d.join(".tmp-link")).unwrap();

        assert_eq!(sweep_temp(&d).unwrap(), 2);
        assert_eq!(
            entries(&d),
            set(&[".tmp-file", "keep", &archive_name(STAMP), ".tmp-link"])
        );
        assert!(outside.join("precious").exists());
        assert_eq!(sweep_temp(&root.path().join("absent")).unwrap(), 0);
    }

    #[tokio::test]
    async fn verify_decrypts_and_reads_the_toc_with_or_without_a_manifest() {
        let fx = Fx::new();
        run_backup(&fx.cfg(None), STAMP).await.unwrap();
        let [a, m] = pair(STAMP);
        let archive = fx.dir().join(&a);
        let manifest = fx.dir().join(&m);

        let r = verify_archive(&archive, None, &fx.identity, &fx.pg())
            .await
            .unwrap();
        assert_eq!(
            r,
            VerifyReport {
                toc_entries: 2,
                sha256_checked: false
            }
        );
        let r = verify_archive(&archive, Some(&manifest), &fx.identity, &fx.pg())
            .await
            .unwrap();
        assert!(r.sha256_checked);
        no_temp_left(&fx.dir());

        let (wrong, _) = generate_identity();
        let err = verify_archive(&archive, None, &wrong, &fx.pg())
            .await
            .unwrap_err();
        assert!(matches!(err, BackupError::Crypto(_)), "{err:?}");
        no_temp_left(&fx.dir());
    }

    #[tokio::test]
    async fn verify_rejects_a_manifest_for_another_file_before_decrypting() {
        let fx = Fx::new();
        run_backup(&fx.cfg(None), STAMP).await.unwrap();
        // The same bytes under another backup name: sizes and digests match,
        // only the name in the manifest does not.
        let other = "20261202T000000Z";
        let renamed = fx.dir().join(archive_name(other));
        std::fs::copy(fx.dir().join(archive_name(STAMP)), &renamed).unwrap();
        let manifest = fx.dir().join(manifest_name(STAMP));
        let (wrong, _) = generate_identity();
        // A wrong identity shows that no decryption was attempted.
        let err = verify_archive(&renamed, Some(&manifest), &wrong, &fx.pg())
            .await
            .unwrap_err();
        assert!(matches!(err, BackupError::Integrity(_)), "{err:?}");
        no_temp_left(&fx.dir());
    }

    #[tokio::test]
    async fn restore_checks_the_target_before_decrypting() {
        let fx = Fx::new();
        run_backup(&fx.cfg(None), STAMP).await.unwrap();
        let archive = fx.dir().join(archive_name(STAMP));
        let target = fx.cfg(None).conn.with_database("target");
        let secs = Duration::from_secs(20);

        fx.tool("psql", "echo 3");
        let (wrong, _) = generate_identity();
        let err = restore_archive(&archive, None, &wrong, &target, &fx.pg(), secs)
            .await
            .unwrap_err();
        assert!(matches!(err, BackupError::TargetNotEmpty), "{err:?}");

        fx.tool("psql", "echo 0");
        restore_archive(&archive, None, &fx.identity, &target, &fx.pg(), secs)
            .await
            .unwrap();
        no_temp_left(&fx.dir());
    }
}
