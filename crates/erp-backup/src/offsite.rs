//! Off-machine copies of backups: a local/mounted directory or an `rclone`
//! remote.
//!
//! Only files named exactly like a backup archive or manifest (see
//! [`parse_stamp`]) are ever listed, written, deleted or handed to `rclone`.
//! A file under its final name is complete: uploads go to a hidden temporary
//! name (directory target) or are written atomically by the `rclone` backend,
//! and a copy only counts once the target reports the local file's size.

use crate::error::{BackupError, Result};
use crate::manifest::parse_stamp;
use crate::pg::run_command;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;

/// Every `rclone` call, including the verification listing, is bounded by this.
const RCLONE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Where backups are copied to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offsite {
    /// A directory (a mounted share, an external disk, ...). It must exist.
    Dir(PathBuf),
    /// An `rclone` target such as `mega:erp-backups`, run with `bin`.
    Rclone { remote: String, bin: PathBuf },
}

fn offsite(message: impl Into<String>) -> BackupError {
    BackupError::Offsite(message.into())
}

fn config(message: impl Into<String>) -> BackupError {
    BackupError::Config(message.into())
}

/// Callers hand over names built by `archive_name`/`manifest_name`; anything
/// else (a foreign file, a partial upload, a path, something that could pass
/// for an option) is refused before any file or tool is touched.
fn check_name(name: &str) -> Result<()> {
    if parse_stamp(name).is_some() {
        Ok(())
    } else {
        Err(config(format!("{name:?} is not a backup file name")))
    }
}

/// The local file as `rclone` is told about it: always absolute, so it can
/// never start with `-` and be mistaken for an option.
fn local_arg(local: &Path) -> Result<PathBuf> {
    std::path::absolute(local)
        .map_err(|e| BackupError::Io(format!("cannot resolve {}: {e}", local.display())))
}

impl Offsite {
    /// `dir:<path>` or `rclone:<remote>:<path>`; everything after `rclone:` is
    /// the rclone target (for example `mega:erp-backups`). An empty path,
    /// remote or path part, a control character, or a target starting with `-`
    /// (it could be read as an option) is a [`BackupError::Config`].
    pub fn parse(spec: &str, rclone_bin: &Path) -> Result<Offsite> {
        if let Some(path) = spec.strip_prefix("dir:") {
            if path.is_empty() {
                return Err(config("off-machine target `dir:` needs a path"));
            }
            return Ok(Offsite::Dir(PathBuf::from(path)));
        }
        let Some(target) = spec.strip_prefix("rclone:") else {
            return Err(config(
                "off-machine target must be `dir:<path>` or `rclone:<remote>:<path>`",
            ));
        };
        if target.starts_with('-') {
            return Err(config("rclone target must not start with `-`"));
        }
        if target.chars().any(char::is_control) {
            return Err(config("rclone target must not contain control characters"));
        }
        match target.split_once(':') {
            Some((remote, path)) if !remote.is_empty() && !path.is_empty() => Ok(Offsite::Rclone {
                remote: target.to_owned(),
                bin: rclone_bin.to_path_buf(),
            }),
            _ => Err(config(
                "rclone target must look like `rclone:<remote>:<path>`",
            )),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Offsite::Dir(_) => "dir",
            Offsite::Rclone { .. } => "rclone",
        }
    }

    /// Copies `local` to the target as `name` (a backup archive or manifest
    /// name) and checks that the target now holds a file of the same size. A
    /// file under its final name is always complete: a directory target copies
    /// to a hidden `.<name>.part` first and renames it into place.
    pub async fn put(&self, local: &Path, name: &str) -> Result<()> {
        check_name(name)?;
        let size = tokio::fs::metadata(local)
            .await
            .map_err(|e| BackupError::Io(format!("cannot read {}: {e}", local.display())))?
            .len();
        match self {
            Offsite::Dir(dir) => {
                let part = dir.join(format!(".{name}.part"));
                let copied = Self::copy_into_dir(local, size, &part, &dir.join(name)).await;
                if copied.is_err() {
                    let _ = tokio::fs::remove_file(&part).await;
                }
                copied
            }
            Offsite::Rclone { remote, bin } => {
                let args = vec![
                    "copyto".into(),
                    local_arg(local)?.into_os_string(),
                    format!("{remote}/{name}").into(),
                ];
                run_rclone(bin, args).await?;
                match Self::rclone_list(remote, bin).await?.get(name) {
                    Some(&remote_size) if remote_size == size => Ok(()),
                    Some(remote_size) => Err(offsite(format!(
                        "{name} is {remote_size} bytes on the remote but {size} bytes locally"
                    ))),
                    None => Err(offsite(format!(
                        "{name} is missing from the remote after the upload"
                    ))),
                }
            }
        }
    }

    async fn copy_into_dir(local: &Path, size: u64, part: &Path, dest: &Path) -> Result<()> {
        let fail = |what: &str, path: &Path, e: std::io::Error| {
            offsite(format!("{what} {}: {e}", path.display()))
        };
        tokio::fs::copy(local, part)
            .await
            .map_err(|e| fail("cannot copy to", part, e))?;
        let file = tokio::fs::File::open(part)
            .await
            .map_err(|e| fail("cannot open", part, e))?;
        file.sync_all()
            .await
            .map_err(|e| fail("cannot flush", part, e))?;
        drop(file);
        let copied = tokio::fs::metadata(part)
            .await
            .map_err(|e| fail("cannot stat", part, e))?
            .len();
        if copied != size {
            return Err(offsite(format!(
                "{} is {copied} bytes after the copy but {size} bytes locally",
                part.display()
            )));
        }
        tokio::fs::rename(part, dest)
            .await
            .map_err(|e| fail("cannot move into place", dest, e))
    }

    /// The backup file names (archives and manifests) on the target, sorted;
    /// everything else on it is ignored.
    pub async fn list(&self) -> Result<Vec<String>> {
        match self {
            Offsite::Dir(dir) => {
                let mut reader = tokio::fs::read_dir(dir)
                    .await
                    .map_err(|e| offsite(format!("cannot list {}: {e}", dir.display())))?;
                let mut names = Vec::new();
                loop {
                    let entry = reader
                        .next_entry()
                        .await
                        .map_err(|e| offsite(format!("cannot list {}: {e}", dir.display())))?;
                    let Some(entry) = entry else { break };
                    let is_file = entry.file_type().await.is_ok_and(|t| t.is_file());
                    if let (true, Ok(name)) = (is_file, entry.file_name().into_string())
                        && parse_stamp(&name).is_some()
                    {
                        names.push(name);
                    }
                }
                names.sort();
                Ok(names)
            }
            Offsite::Rclone { remote, bin } => {
                Ok(Self::rclone_list(remote, bin).await?.into_keys().collect())
            }
        }
    }

    /// Removes one backup file (a name from [`Offsite::list`]).
    pub async fn delete(&self, name: &str) -> Result<()> {
        check_name(name)?;
        match self {
            Offsite::Dir(dir) => {
                let path = dir.join(name);
                tokio::fs::remove_file(&path)
                    .await
                    .map_err(|e| offsite(format!("cannot delete {}: {e}", path.display())))
            }
            Offsite::Rclone { remote, bin } => run_rclone(
                bin,
                vec!["deletefile".into(), format!("{remote}/{name}").into()],
            )
            .await
            .map(drop),
        }
    }

    /// Backup file names on an rclone target with their sizes.
    async fn rclone_list(remote: &str, bin: &Path) -> Result<BTreeMap<String, u64>> {
        let args = ["lsf", "--files-only", "--format", "ps", remote]
            .map(OsString::from)
            .to_vec();
        let out = run_rclone(bin, args).await?;
        let out = String::from_utf8_lossy(&out);
        let mut files = BTreeMap::new();
        for line in out.lines() {
            // `path;size`: split on the last `;`, a file name may contain one.
            // Lines that are not a backup name are not ours and are ignored.
            let Some((name, size)) = line.rsplit_once(';') else {
                continue;
            };
            if parse_stamp(name).is_none() {
                continue;
            }
            let size = size
                .trim()
                .parse()
                .map_err(|_| offsite(format!("rclone listed {name} with an unreadable size")))?;
            files.insert(name.to_owned(), size);
        }
        Ok(files)
    }
}

/// Runs `rclone` with `args` under [`RCLONE_TIMEOUT`]. A failing or unreachable
/// remote becomes an [`BackupError::Offsite`] carrying the tail of rclone's
/// stderr; the child never outlives the call.
async fn run_rclone(bin: &Path, args: Vec<OsString>) -> Result<Vec<u8>> {
    let mut cmd = Command::new(bin);
    cmd.args(args);
    run_command(cmd, "rclone", RCLONE_TIMEOUT, || {
        config(format!("rclone not found at {}", bin.display()))
    })
    .await
    .map_err(|e| match e {
        BackupError::Tool { .. } => offsite(e.to_string()),
        other => other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const A1: &str = "erp-20261201T023000Z.dump.age";
    const M1: &str = "erp-20261201T023000Z.manifest.json";
    const A2: &str = "erp-20261202T023000Z.dump.age";

    fn bin() -> PathBuf {
        PathBuf::from("rclone")
    }

    fn config_message(r: Result<Offsite>) -> String {
        match r {
            Err(BackupError::Config(m)) => m,
            other => panic!("expected a Config error, got {other:?}"),
        }
    }

    #[test]
    fn parse_dir_and_rclone_shapes() {
        assert_eq!(
            Offsite::parse("dir:/mnt/backup", &bin()).unwrap(),
            Offsite::Dir(PathBuf::from("/mnt/backup"))
        );
        assert_eq!(
            Offsite::parse("dir:relative/dir", &bin()).unwrap(),
            Offsite::Dir(PathBuf::from("relative/dir"))
        );
        // Paths may contain colons.
        assert_eq!(
            Offsite::parse("dir:/mnt/a:b", &bin()).unwrap(),
            Offsite::Dir(PathBuf::from("/mnt/a:b"))
        );
        let o = Offsite::parse("rclone:mega:erp-backups", Path::new("/usr/bin/rclone")).unwrap();
        assert_eq!(
            o,
            Offsite::Rclone {
                remote: "mega:erp-backups".into(),
                bin: PathBuf::from("/usr/bin/rclone"),
            }
        );
        assert_eq!(o.kind(), "rclone");
        assert_eq!(Offsite::Dir(PathBuf::from("/x")).kind(), "dir");
        // Nested paths and spaces are part of the target.
        assert_eq!(
            Offsite::parse("rclone:s3:bucket/erp prod", &bin()).unwrap(),
            Offsite::Rclone {
                remote: "s3:bucket/erp prod".into(),
                bin: bin(),
            }
        );
    }

    #[test]
    fn parse_rejects_bad_specs() {
        for bad in [
            "",
            "rclone:",
            "rclone:-x:y",
            "rclone:-",
            "rclone:mega",
            "rclone:mega:",
            "rclone::path",
            "rclone:mega:a\nb",
            "dir:",
            "ftp:x",
            "mega:erp-backups",
            "DIR:/x",
            "/mnt/backup",
        ] {
            let m = config_message(Offsite::parse(bad, &bin()));
            assert!(!m.is_empty(), "{bad:?}");
        }
    }

    mod dir {
        use super::*;

        fn target(dir: &Path) -> Offsite {
            Offsite::Dir(dir.to_path_buf())
        }

        fn entries(dir: &Path) -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            v.sort();
            v
        }

        #[tokio::test]
        async fn put_list_delete_round_trip() {
            let src = tempfile::tempdir().unwrap();
            let dst = tempfile::tempdir().unwrap();
            let t = target(dst.path());
            std::fs::write(src.path().join("a"), b"archive bytes").unwrap();
            std::fs::write(src.path().join("m"), b"{}").unwrap();

            t.put(&src.path().join("a"), A1).await.unwrap();
            t.put(&src.path().join("m"), M1).await.unwrap();
            t.put(&src.path().join("a"), A2).await.unwrap();
            assert_eq!(
                std::fs::read(dst.path().join(A1)).unwrap(),
                b"archive bytes"
            );
            assert_eq!(t.list().await.unwrap(), vec![A1, M1, A2]);
            assert_eq!(entries(dst.path()), vec![A1, M1, A2]);

            t.delete(A1).await.unwrap();
            assert_eq!(t.list().await.unwrap(), vec![M1, A2]);
        }

        #[tokio::test]
        async fn put_overwrites_an_existing_file_of_the_same_name() {
            let src = tempfile::tempdir().unwrap();
            let dst = tempfile::tempdir().unwrap();
            let t = target(dst.path());
            std::fs::write(dst.path().join(A1), b"old and longer").unwrap();
            std::fs::write(src.path().join("a"), b"new").unwrap();
            t.put(&src.path().join("a"), A1).await.unwrap();
            assert_eq!(std::fs::read(dst.path().join(A1)).unwrap(), b"new");
        }

        #[tokio::test]
        async fn put_and_delete_refuse_names_that_are_not_backup_names() {
            let src = tempfile::tempdir().unwrap();
            let dst = tempfile::tempdir().unwrap();
            let t = target(dst.path());
            let file = src.path().join("a");
            std::fs::write(&file, b"x").unwrap();
            std::fs::write(dst.path().join("keep.txt"), b"mine").unwrap();
            for bad in [
                "notes.txt",
                "erp-20261201T023000Z.dump.age.tmp",
                ".erp-20261201T023000Z.dump.age.part",
                "../erp-20261201T023000Z.dump.age",
                "sub/erp-20261201T023000Z.dump.age",
                "/erp-20261201T023000Z.dump.age",
                "-erp-20261201T023000Z.dump.age",
                "",
            ] {
                let r = t.put(&file, bad).await;
                assert!(
                    matches!(r, Err(BackupError::Config(_))),
                    "put {bad:?}: {r:?}"
                );
                let r = t.delete(bad).await;
                assert!(
                    matches!(r, Err(BackupError::Config(_))),
                    "delete {bad:?}: {r:?}"
                );
            }
            assert_eq!(entries(dst.path()), vec!["keep.txt"]);
        }

        #[tokio::test]
        async fn list_ignores_foreign_files_partial_files_and_directories() {
            let dst = tempfile::tempdir().unwrap();
            let t = target(dst.path());
            for f in [
                A1,
                M1,
                "notes.txt",
                "erp-20261201T023000Z.dump.age.tmp",
                ".erp-20261202T023000Z.dump.age.part",
                "erp-20261201T023000Z.sql",
            ] {
                std::fs::write(dst.path().join(f), b"x").unwrap();
            }
            // A directory with a backup-like name is not a backup file.
            std::fs::create_dir(dst.path().join(A2)).unwrap();
            assert_eq!(t.list().await.unwrap(), vec![A1, M1]);
        }

        #[tokio::test]
        async fn no_part_file_is_left_after_success() {
            let src = tempfile::tempdir().unwrap();
            let dst = tempfile::tempdir().unwrap();
            std::fs::write(src.path().join("a"), b"x").unwrap();
            target(dst.path())
                .put(&src.path().join("a"), A1)
                .await
                .unwrap();
            assert_eq!(entries(dst.path()), vec![A1]);
        }

        #[tokio::test]
        async fn a_failed_put_leaves_no_part_file_and_no_final_file() {
            let src = tempfile::tempdir().unwrap();
            let dst = tempfile::tempdir().unwrap();
            let t = target(dst.path());

            // Source missing.
            let r = t.put(&src.path().join("absent"), A1).await;
            assert!(matches!(r, Err(BackupError::Io(_))), "{r:?}");
            assert_eq!(entries(dst.path()), Vec::<String>::new());

            // The copy succeeds but the final rename cannot: the final name is
            // a non-empty directory. The temporary file must be cleaned up.
            std::fs::write(src.path().join("a"), b"x").unwrap();
            std::fs::create_dir(dst.path().join(A1)).unwrap();
            std::fs::write(dst.path().join(A1).join("inner"), b"y").unwrap();
            let r = t.put(&src.path().join("a"), A1).await;
            assert!(matches!(r, Err(BackupError::Offsite(_))), "{r:?}");
            assert_eq!(entries(dst.path()), vec![A1]);
            assert!(dst.path().join(A1).join("inner").exists());
        }

        #[tokio::test]
        async fn a_stale_part_file_from_a_crashed_run_is_replaced() {
            let src = tempfile::tempdir().unwrap();
            let dst = tempfile::tempdir().unwrap();
            std::fs::write(dst.path().join(format!(".{A1}.part")), b"stale and longer").unwrap();
            std::fs::write(src.path().join("a"), b"fresh").unwrap();
            target(dst.path())
                .put(&src.path().join("a"), A1)
                .await
                .unwrap();
            assert_eq!(entries(dst.path()), vec![A1]);
            assert_eq!(std::fs::read(dst.path().join(A1)).unwrap(), b"fresh");
        }

        #[tokio::test]
        async fn a_missing_target_directory_is_an_offsite_error_and_is_not_created() {
            let src = tempfile::tempdir().unwrap();
            let base = tempfile::tempdir().unwrap();
            let gone = base.path().join("not-mounted");
            std::fs::write(src.path().join("a"), b"x").unwrap();
            let t = target(&gone);
            let r = t.put(&src.path().join("a"), A1).await;
            assert!(matches!(r, Err(BackupError::Offsite(_))), "{r:?}");
            assert!(matches!(t.list().await, Err(BackupError::Offsite(_))));
            assert!(matches!(t.delete(A1).await, Err(BackupError::Offsite(_))));
            assert!(!gone.exists());
        }
    }

    #[cfg(unix)]
    mod rclone {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        const TARGET: &str = "mega:erp-backups";

        /// A stub `rclone` in `dir`. It answers `--probe` without logging (used
        /// to wait out `ETXTBSY`), appends one tab-separated line per other
        /// call to `dir/calls.log`, and then runs `body` (`$1` is the
        /// subcommand).
        fn write_stub(dir: &Path, body: &str) -> PathBuf {
            let path = dir.join("rclone");
            let script = format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = \"--probe\" ]; then exit 0; fi\n\
                 {{ printf 'CALL'; for a in \"$@\"; do printf '\\t%s' \"$a\"; done; printf '\\n'; }} >> '{log}'\n\
                 {body}\n",
                log = dir.join("calls.log").display(),
            );
            {
                let f = std::fs::File::create(&path).unwrap();
                std::io::Write::write_all(&mut &f, script.as_bytes()).unwrap();
                f.sync_all().unwrap();
            }
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            // Another test thread may have forked while the script was open
            // for writing; executing it then fails with ETXTBSY until that
            // child has exec'd. Wait it out here, not in production code.
            for _ in 0..200 {
                match std::process::Command::new(&path).arg("--probe").status() {
                    Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    other => {
                        other.unwrap();
                        break;
                    }
                }
            }
            path
        }

        fn calls(dir: &Path) -> Vec<Vec<String>> {
            match std::fs::read_to_string(dir.join("calls.log")) {
                Ok(log) => log
                    .lines()
                    .map(|l| l.split('\t').skip(1).map(str::to_owned).collect())
                    .collect(),
                Err(_) => Vec::new(),
            }
        }

        fn strings(parts: &[&str]) -> Vec<String> {
            parts.iter().map(|s| s.to_string()).collect()
        }

        fn target(bin: PathBuf) -> Offsite {
            Offsite::parse(&format!("rclone:{TARGET}"), &bin).unwrap()
        }

        /// Serves `listing` for `lsf`, succeeds for everything else.
        fn stub_with_listing(dir: &Path, listing: &str) -> Offsite {
            std::fs::write(dir.join("listing.txt"), listing).unwrap();
            let body = format!(
                "case \"$1\" in lsf) cat '{}';; esac",
                dir.join("listing.txt").display()
            );
            target(write_stub(dir, &body))
        }

        fn local_file(dir: &Path, bytes: &[u8]) -> PathBuf {
            let p = dir.join("local.age");
            std::fs::write(&p, bytes).unwrap();
            p
        }

        #[test]
        fn the_timeout_is_thirty_minutes() {
            assert_eq!(RCLONE_TIMEOUT, Duration::from_secs(1800));
        }

        #[tokio::test]
        async fn put_copies_then_verifies_the_size_with_exact_arguments() {
            let dir = tempfile::tempdir().unwrap();
            let local = local_file(dir.path(), b"0123456789");
            let t = stub_with_listing(dir.path(), &format!("{A1};10\nother.txt;3\n"));

            t.put(&local, A1).await.unwrap();

            assert_eq!(
                calls(dir.path()),
                vec![
                    vec![
                        "copyto".to_string(),
                        local.display().to_string(),
                        format!("{TARGET}/{A1}"),
                    ],
                    strings(&["lsf", "--files-only", "--format", "ps", TARGET]),
                ]
            );
        }

        #[tokio::test]
        async fn put_fails_when_the_remote_size_differs() {
            let dir = tempfile::tempdir().unwrap();
            let local = local_file(dir.path(), b"0123456789");
            let t = stub_with_listing(dir.path(), &format!("{A1};7\n"));
            match t.put(&local, A1).await {
                Err(BackupError::Offsite(m)) => {
                    assert!(m.contains("10") && m.contains('7'), "{m}");
                    assert!(m.contains(A1), "{m}");
                }
                other => panic!("unexpected: {other:?}"),
            }
        }

        #[tokio::test]
        async fn put_fails_when_the_file_is_missing_after_the_upload() {
            let dir = tempfile::tempdir().unwrap();
            let local = local_file(dir.path(), b"0123456789");
            let t = stub_with_listing(dir.path(), "erp-20260101T000000Z.dump.age;10\n");
            let r = t.put(&local, A1).await;
            assert!(matches!(r, Err(BackupError::Offsite(_))), "{r:?}");
        }

        #[tokio::test]
        async fn put_with_a_missing_local_file_never_calls_rclone() {
            let dir = tempfile::tempdir().unwrap();
            let t = stub_with_listing(dir.path(), "");
            let r = t.put(&dir.path().join("absent"), A1).await;
            assert!(matches!(r, Err(BackupError::Io(_))), "{r:?}");
            assert!(calls(dir.path()).is_empty());
        }

        #[tokio::test]
        async fn bad_names_are_rejected_before_rclone_is_run() {
            let dir = tempfile::tempdir().unwrap();
            let local = local_file(dir.path(), b"x");
            let t = stub_with_listing(dir.path(), "");
            for bad in [
                "-x",
                "--config=/etc/passwd",
                "a/b",
                "erp-20261201T023000Z.dump.age.tmp",
                "",
            ] {
                let r = t.put(&local, bad).await;
                assert!(
                    matches!(r, Err(BackupError::Config(_))),
                    "put {bad:?}: {r:?}"
                );
                let r = t.delete(bad).await;
                assert!(
                    matches!(r, Err(BackupError::Config(_))),
                    "delete {bad:?}: {r:?}"
                );
            }
            assert!(calls(dir.path()).is_empty());
        }

        #[test]
        fn local_paths_handed_to_rclone_cannot_look_like_options() {
            for p in ["-x", "--config=/evil", "sub/-x", "plain.age"] {
                let arg = local_arg(Path::new(p)).unwrap();
                assert!(arg.is_absolute(), "{arg:?}");
                assert!(!arg.to_string_lossy().starts_with('-'), "{arg:?}");
            }
        }

        #[tokio::test]
        async fn list_returns_only_backup_names_sorted_with_exact_arguments() {
            let dir = tempfile::tempdir().unwrap();
            let t = stub_with_listing(
                dir.path(),
                &format!(
                    "{A2};300\n{A1};100\nnotes.txt;5\n{M1};9\nerp-20261201T023000Z.dump.age.tmp;1\n\
                     sub/{A1};7\nodd;name;with;semicolons;4\n\n"
                ),
            );
            assert_eq!(t.list().await.unwrap(), vec![A1, M1, A2]);
            assert_eq!(
                calls(dir.path()),
                vec![strings(&["lsf", "--files-only", "--format", "ps", TARGET])]
            );
        }

        #[tokio::test]
        async fn list_of_an_empty_remote_is_empty() {
            let dir = tempfile::tempdir().unwrap();
            let t = stub_with_listing(dir.path(), "");
            assert_eq!(t.list().await.unwrap(), Vec::<String>::new());
        }

        #[tokio::test]
        async fn a_backup_name_with_an_unreadable_size_is_an_offsite_error() {
            let dir = tempfile::tempdir().unwrap();
            let t = stub_with_listing(dir.path(), &format!("{A1};notanumber\n"));
            let r = t.list().await;
            assert!(matches!(r, Err(BackupError::Offsite(_))), "{r:?}");
        }

        #[tokio::test]
        async fn delete_runs_deletefile_on_the_full_remote_path() {
            let dir = tempfile::tempdir().unwrap();
            let t = stub_with_listing(dir.path(), "");
            t.delete(A1).await.unwrap();
            assert_eq!(
                calls(dir.path()),
                vec![vec!["deletefile".to_string(), format!("{TARGET}/{A1}")]]
            );
        }

        #[tokio::test]
        async fn a_failing_rclone_is_an_offsite_error_with_its_stderr() {
            let dir = tempfile::tempdir().unwrap();
            let local = local_file(dir.path(), b"0123456789");
            let t = target(write_stub(
                dir.path(),
                "echo 'Failed to create file system: couldn'\"'\"'t login: no route to host' >&2\nexit 7",
            ));
            for r in [
                t.put(&local, A1).await.map(|_| ()),
                t.list().await.map(|_| ()),
                t.delete(A1).await,
            ] {
                match r {
                    Err(BackupError::Offsite(m)) => {
                        assert!(m.contains("no route to host"), "{m}");
                        assert!(m.contains("exit status 7"), "{m}");
                    }
                    other => panic!("unexpected: {other:?}"),
                }
            }
        }

        #[tokio::test]
        async fn a_failed_copy_stops_before_verification() {
            let dir = tempfile::tempdir().unwrap();
            let local = local_file(dir.path(), b"0123456789");
            let t = target(write_stub(dir.path(), "echo quota exceeded >&2; exit 1"));
            let r = t.put(&local, A1).await;
            assert!(matches!(r, Err(BackupError::Offsite(_))), "{r:?}");
            assert_eq!(calls(dir.path()).len(), 1);
        }

        #[tokio::test]
        async fn a_missing_rclone_binary_is_a_config_error() {
            let dir = tempfile::tempdir().unwrap();
            let t = target(dir.path().join("no-such-rclone"));
            match t.list().await {
                Err(BackupError::Config(m)) => {
                    assert!(m.contains("rclone"), "{m}");
                    assert!(m.contains("no-such-rclone"), "{m}");
                }
                other => panic!("unexpected: {other:?}"),
            }
        }
    }
}
