//! `erp-backup`: create the backup key, verify an archive, restore it.
//!
//! A thin layer over the library: parse the arguments, read the identity file,
//! call `verify_archive` / `restore_archive`, print the outcome. Exit status is
//! 0 on success and 1 on any error (argument errors included), with the error
//! text on stderr. The identity text and the target password are never printed.

use clap::{Args, Parser, Subcommand};
use erp_backup::{
    BackupError, PgConn, PgTools, Result, generate_identity, manifest_name, parse_stamp,
    restore_archive, verify_archive,
};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

/// A restore that runs longer than this is killed (same bound as a backup).
const RESTORE_TIMEOUT: Duration = Duration::from_secs(120 * 60);

#[derive(Parser)]
#[command(
    version,
    about = "Encrypted PostgreSQL backups: keygen, verify, restore"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create an age key pair: the identity file (secret) and the recipient (public)
    Keygen {
        /// Identity file to create; an existing file is never overwritten
        #[arg(long)]
        out: PathBuf,
    },
    /// Check that an archive is intact and restorable, without touching any database
    Verify(Source),
    /// Restore an archive into an empty database
    Restore {
        #[command(flatten)]
        source: Source,
        #[command(flatten)]
        target: Target,
    },
}

/// Where the empty target database is; exactly one of the two, no default.
#[derive(Args)]
#[group(required = true, multiple = false)]
struct Target {
    /// postgres://user:password@host:port/database of the empty target. A password
    /// given here is visible to other local users (`ps`, shell history): prefer
    /// --target-url-file
    #[arg(long)]
    target_url: Option<String>,
    /// File holding the target URL (`-` reads it from stdin); keeps the password out of argv
    #[arg(long)]
    target_url_file: Option<PathBuf>,
}

#[derive(Args)]
struct Source {
    /// The encrypted archive, erp-<stamp>.dump.age
    #[arg(long)]
    archive: PathBuf,
    /// File holding the age identity (secret key) that opens the archive
    #[arg(long)]
    identity: PathBuf,
    /// Manifest to check the archive against (default: erp-<stamp>.manifest.json beside it)
    #[arg(long, conflicts_with = "no_manifest")]
    manifest: Option<PathBuf>,
    /// Skip the manifest and its SHA-256 check
    #[arg(long)]
    no_manifest: bool,
    /// Directory holding pg_restore and psql (default: found on PATH)
    #[arg(long)]
    pg_bin_dir: Option<PathBuf>,
    /// Where the decrypted dump is placed, in a private directory (default: the temp dir)
    #[arg(long)]
    work_dir: Option<PathBuf>,
}

const KEYGEN_REMINDER: &str = "تنبيه مهم: ملف المفتاح السري تم إنشاؤه في المسار التالي:
{path}
احفظ هذا الملف خارج الخادم (على جهاز آخر أو على USB) ولا تتركه بجوار النسخ الاحتياطية.
إذا فُقد هذا الملف فلا يمكن فك تشفير النسخ الاحتياطية أبدًا.";

fn io_error(what: &str, path: &Path, e: &std::io::Error) -> BackupError {
    BackupError::Io(format!("{what} {}: {e}", path.display()))
}

/// Creates `path` (it must not exist) with mode 0600 from the first instant and
/// writes `contents`; a file that this call created is removed again on failure.
fn write_new_private(path: &Path, contents: &str) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            BackupError::Io(format!(
                "{} already exists; refusing to overwrite it",
                path.display()
            ))
        } else {
            io_error("cannot create", path, &e)
        }
    })?;
    let written = file
        .write_all(contents.as_bytes())
        .and_then(|()| file.sync_all());
    if let Err(e) = written {
        let _ = std::fs::remove_file(path);
        return Err(io_error("cannot write", path, &e));
    }
    Ok(())
}

fn keygen(out: &Path) -> Result<()> {
    let (identity, recipient) = generate_identity();
    write_new_private(out, &format!("{identity}\n"))?;
    // stdout carries only the recipient, so it can be captured by a script.
    println!("{recipient}");
    eprintln!(
        "{}",
        KEYGEN_REMINDER.replace("{path}", &out.display().to_string())
    );
    Ok(())
}

fn read_identity(path: &Path) -> Result<String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| io_error("cannot read identity file", path, &e))?;
    Ok(text.trim().to_owned())
}

/// The manifest to check against: none with `--no-manifest`, the given one, or
/// the sibling `erp-<stamp>.manifest.json`, which must then exist.
fn manifest_for(source: &Source) -> Result<Option<PathBuf>> {
    if source.no_manifest {
        return Ok(None);
    }
    if let Some(manifest) = &source.manifest {
        return Ok(Some(manifest.clone()));
    }
    let hint = "pass --manifest <file>, or --no-manifest to skip the SHA-256 check";
    let stamp = source
        .archive
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| name.ends_with(".dump.age"))
        .and_then(parse_stamp)
        .ok_or_else(|| {
            BackupError::Config(format!(
                "cannot tell the manifest name from the archive name; {hint}"
            ))
        })?;
    let sibling = source.archive.with_file_name(manifest_name(stamp));
    if !sibling.is_file() {
        return Err(BackupError::Config(format!(
            "manifest {} not found; {hint}",
            sibling.display()
        )));
    }
    Ok(Some(sibling))
}

async fn verify(source: Source) -> Result<()> {
    let identity = read_identity(&source.identity)?;
    let manifest = manifest_for(&source)?;
    let work_dir = source.work_dir.unwrap_or_else(std::env::temp_dir);
    let pg = PgTools {
        bin_dir: source.pg_bin_dir,
    };
    let report = verify_archive(
        &source.archive,
        manifest.as_deref(),
        &identity,
        &pg,
        &work_dir,
    )
    .await?;
    let sha = if report.sha256_checked {
        "checked"
    } else {
        "not checked"
    };
    println!("verify OK: {} entries, sha256 {sha}", report.toc_entries);
    Ok(())
}

/// The target URL from its option; one read from a file or stdin is also added
/// to `secrets` (whole and its password) so no later error can show it.
fn target_url(target: Target, secrets: &mut Vec<String>) -> Result<String> {
    let path = match (target.target_url, target.target_url_file) {
        (Some(url), _) => return Ok(url),
        (None, Some(path)) => path,
        (None, None) => return Err(BackupError::Config("no target URL given".into())),
    };
    let read = if path == Path::new("-") {
        std::io::read_to_string(std::io::stdin())
    } else {
        std::fs::read_to_string(&path)
    };
    let text = read.map_err(|e| io_error("cannot read target URL file", &path, &e))?;
    let url = text.trim().to_owned();
    if url.is_empty() {
        return Err(BackupError::Config("the target URL file is empty".into()));
    }
    secrets.extend(url_passwords(std::slice::from_ref(&url)));
    secrets.insert(0, url.clone());
    Ok(url)
}

async fn restore(source: Source, target: Target, secrets: &mut Vec<String>) -> Result<()> {
    let identity = read_identity(&source.identity)?;
    let manifest = manifest_for(&source)?;
    let target = PgConn::from_url(&target_url(target, secrets)?)?;
    let work_dir = source.work_dir.unwrap_or_else(std::env::temp_dir);
    let pg = PgTools {
        bin_dir: source.pg_bin_dir,
    };
    restore_archive(
        &source.archive,
        manifest.as_deref(),
        &identity,
        &target,
        &pg,
        &work_dir,
        RESTORE_TIMEOUT,
    )
    .await?;
    println!("restore OK");
    Ok(())
}

/// Passwords of every `scheme://user:password@host…` argument. Argument errors
/// echo what was typed, so these are masked before anything is printed.
fn url_passwords(args: &[String]) -> Vec<String> {
    args.iter()
        .filter_map(|arg| {
            let rest = &arg[arg.find("://")? + 3..];
            let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
            let userinfo = &authority[..authority.rfind('@')?];
            let (_, password) = userinfo.split_once(':')?;
            (!password.is_empty()).then(|| password.to_owned())
        })
        .collect()
}

fn redact(text: &str, secrets: &[String]) -> String {
    secrets
        .iter()
        .fold(text.to_owned(), |text, secret| text.replace(secret, "***"))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let lossy: Vec<String> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let mut secrets = url_passwords(&lossy);

    let cli = match Cli::try_parse_from(&args) {
        Ok(cli) => cli,
        Err(e) => {
            let message = redact(&e.render().to_string(), &secrets);
            if e.use_stderr() {
                eprint!("{message}");
                return ExitCode::from(1);
            }
            print!("{message}"); // --help, --version
            return ExitCode::SUCCESS;
        }
    };
    let done = match cli.command {
        Command::Keygen { out } => keygen(&out),
        Command::Verify(source) => verify(source).await,
        Command::Restore { source, target } => restore(source, target, &mut secrets).await,
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}", redact(&e.to_string(), &secrets));
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_url_read_from_a_file_is_added_to_the_masked_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("url");
        std::fs::write(&file, "postgres://u:s3cr3t@h/db\n").unwrap();
        let target = Target {
            target_url: None,
            target_url_file: Some(file),
        };
        let mut secrets = Vec::new();
        let url = target_url(target, &mut secrets).unwrap();
        assert_eq!(url, "postgres://u:s3cr3t@h/db");
        let masked = redact("bad: postgres://u:s3cr3t@h/db / s3cr3t", &secrets);
        assert!(!masked.contains("s3cr3t"), "{masked}");
    }
}
