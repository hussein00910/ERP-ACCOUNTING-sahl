//! Thin wrappers around the PostgreSQL client tools (`pg_dump`, `pg_restore`,
//! `psql`).
//!
//! The database password is handed to the tools only through the `PGPASSWORD`
//! variable of the child process: never in argv, logs or error text. Every
//! child starts without the ambient `PG*` variables of this process (they could
//! redirect it to another server, service file or option set), so the target is
//! always the one in the [`PgConn`] given explicitly.

use crate::error::{BackupError, Result};
use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use url::{Host, Url};

/// How much of a tool's stderr is kept (the tail is what explains a failure).
const STDERR_KEEP: usize = 4096;
/// `pg_restore --list` only reads the archive's table of contents.
const TOC_TIMEOUT: Duration = Duration::from_secs(300);
/// The emptiness check is a single catalogue query.
const PSQL_TIMEOUT: Duration = Duration::from_secs(60);

const SSL_MODES: [&str; 6] = [
    "disable",
    "allow",
    "prefer",
    "require",
    "verify-ca",
    "verify-full",
];

/// Everything needed to reach one database. The password is secret: `Debug`
/// masks it.
#[derive(Clone)]
pub struct PgConn {
    pub host: Option<String>,
    pub port: Option<u16>,
    pub user: String,
    pub password: Option<String>,
    pub database: String,
    pub sslmode: Option<String>,
}

impl fmt::Debug for PgConn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgConn")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("database", &self.database)
            .field("sslmode", &self.sslmode)
            .finish()
    }
}

fn config(message: impl Into<String>) -> BackupError {
    BackupError::Config(message.into())
}

fn hex_value(byte: u8) -> Option<u8> {
    char::from(byte).to_digit(16).map(|d| d as u8)
}

/// Decodes `%XX` escapes (and nothing else: `+` stays `+`). Errors never echo
/// the input, which may be a password.
fn percent_decode(raw: &str, what: &str) -> Result<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let pair = bytes.get(i + 1).zip(bytes.get(i + 2));
            let decoded = pair
                .and_then(|(&h, &l)| Some(hex_value(h)? * 16 + hex_value(l)?))
                .ok_or_else(|| config(format!("database URL {what} has an invalid % escape")))?;
            out.push(decoded);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| {
        config(format!(
            "database URL {what} is not valid UTF-8 after decoding"
        ))
    })
}

/// If the URL has credentials but an empty host, inserts a placeholder host so
/// that it parses; the flag says the host must then be treated as absent.
fn with_placeholder_host(url: &str) -> (Cow<'_, str>, bool) {
    let Some(start) = url.find("://").map(|i| i + 3) else {
        return (Cow::Borrowed(url), false);
    };
    let rest = &url[start..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    match authority.rfind('@') {
        Some(at) if authority[at + 1..].is_empty() || authority[at + 1..].starts_with(':') => {
            let insert = start + at + 1;
            (
                Cow::Owned(format!("{}placeholder{}", &url[..insert], &url[insert..])),
                true,
            )
        }
        _ => (Cow::Borrowed(url), false),
    }
}

impl PgConn {
    /// Parses `postgres://user[:password]@[host][:port]/database[?sslmode=…]`.
    /// User, password and database are percent-decoded. Query parameters other
    /// than `sslmode` and `application_name` (ignored) are rejected. Errors
    /// never contain the password or any parameter value.
    pub fn from_url(url: &str) -> Result<PgConn> {
        // The `url` crate refuses an empty host next to credentials, but
        // `postgres://user@/db` (the default socket) is valid for PostgreSQL.
        let (url, no_host) = with_placeholder_host(url);
        let parsed = Url::parse(&url).map_err(|e| config(format!("invalid database URL: {e}")))?;
        if !matches!(parsed.scheme(), "postgres" | "postgresql") {
            return Err(config("database URL scheme must be postgres or postgresql"));
        }

        let user = percent_decode(parsed.username(), "user")?;
        if user.is_empty() {
            return Err(config("database URL has no user name"));
        }
        let password = match parsed.password() {
            Some(raw) if !raw.is_empty() => Some(percent_decode(raw, "password")?),
            _ => None,
        };
        let host = match parsed.host() {
            _ if no_host => None,
            None => None,
            Some(Host::Domain("")) => None,
            Some(Host::Domain(name)) => Some(percent_decode(name, "host")?),
            Some(Host::Ipv4(ip)) => Some(ip.to_string()),
            Some(Host::Ipv6(ip)) => Some(ip.to_string()),
        };

        let raw_database = parsed.path().strip_prefix('/').unwrap_or(parsed.path());
        if raw_database.contains('/') {
            return Err(config("database URL path must be a single database name"));
        }
        let database = percent_decode(raw_database, "database name")?;
        if database.is_empty() {
            return Err(config("database URL has no database name"));
        }

        // Anything else (`host`, `port`, `dbname`, …) would silently change
        // where the connection goes, so it is refused; only the key is named.
        let mut sslmode = None;
        for (key, value) in parsed.query_pairs() {
            match key.as_ref() {
                "sslmode" => sslmode = sslmode.or_else(|| Some(value.into_owned())),
                "application_name" => {}
                other => {
                    return Err(config(format!(
                        "database URL parameter `{other}` is not supported \
                         (only sslmode and application_name)"
                    )));
                }
            }
        }
        if let Some(mode) = &sslmode
            && !SSL_MODES.contains(&mode.as_str())
        {
            return Err(config("database URL has an unsupported sslmode"));
        }

        Ok(PgConn {
            host,
            port: parsed.port(),
            user,
            password,
            database,
            sslmode,
        })
    }

    pub fn with_database(&self, db: &str) -> PgConn {
        PgConn {
            database: db.to_string(),
            ..self.clone()
        }
    }

    /// The `PG*` variables that carry this connection to a child process
    /// (only those that are set). This is the only place the password leaves
    /// the struct.
    pub fn env(&self) -> Vec<(&'static str, String)> {
        let mut env = Vec::new();
        if let Some(host) = &self.host {
            env.push(("PGHOST", host.clone()));
        }
        if let Some(port) = self.port {
            env.push(("PGPORT", port.to_string()));
        }
        env.push(("PGUSER", self.user.clone()));
        if let Some(password) = &self.password {
            env.push(("PGPASSWORD", password.clone()));
        }
        env.push(("PGDATABASE", self.database.clone()));
        if let Some(mode) = &self.sslmode {
            env.push(("PGSSLMODE", mode.clone()));
        }
        env
    }
}

/// A `dbname='…'` conninfo string. `pg_restore --dbname` takes a bare name
/// unless it contains `=`, in which case it is parsed as conninfo: quoting the
/// name makes sure a database name can never smuggle in other connection
/// parameters.
fn dbname_conninfo(db: &str) -> String {
    let mut quoted = String::with_capacity(db.len() + 10);
    quoted.push_str("dbname='");
    for c in db.chars() {
        if matches!(c, '\\' | '\'') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted.push('\'');
    quoted
}

fn is_pg_variable(name: &OsStr) -> bool {
    name.to_string_lossy()
        .to_ascii_uppercase()
        .starts_with("PG")
}

/// Builds the child command: ambient `PG*` variables are removed first, then
/// `env` is applied, so nothing but the explicit connection reaches the tool.
fn build_command(
    program: PathBuf,
    args: &[OsString],
    env: &[(&'static str, String)],
    ambient: impl Iterator<Item = OsString>,
) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args);
    for name in ambient {
        if is_pg_variable(&name) {
            cmd.env_remove(&name);
        }
    }
    for (name, value) in env {
        cmd.env(name, value);
    }
    cmd.stdin(Stdio::null()).kill_on_drop(true);
    cmd
}

async fn read_stdout(pipe: Option<impl AsyncRead + Unpin>) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(mut pipe) = pipe {
        // A read error just ends the capture; the exit status tells the story.
        let _ = pipe.read_to_end(&mut out).await;
    }
    out
}

/// Drains the pipe to the end (so the child never blocks on a full pipe) and
/// keeps only the last `STDERR_KEEP` bytes.
async fn read_stderr_tail(pipe: Option<impl AsyncRead + Unpin>) -> String {
    let mut tail: Vec<u8> = Vec::new();
    if let Some(mut pipe) = pipe {
        let mut buf = [0u8; 8192];
        while let Ok(n) = pipe.read(&mut buf).await {
            if n == 0 {
                break;
            }
            tail.extend_from_slice(&buf[..n]);
            if tail.len() > STDERR_KEEP {
                tail.drain(..tail.len() - STDERR_KEEP);
            }
        }
    }
    String::from_utf8_lossy(&tail).into_owned()
}

/// Runs a prepared command to completion and returns its stdout. Stdin is
/// closed; stdout and stderr are drained concurrently with the wait (a chatty
/// child can never block on a full pipe) and only the tail of stderr is kept.
/// The whole run is bounded by `limit`: on expiry the child is killed and
/// reaped. Dropping the returned future also kills it (`kill_on_drop`).
/// `not_found` builds the error for a program that does not exist.
pub(crate) async fn run_command(
    mut cmd: Command,
    tool: &'static str,
    limit: Duration,
    not_found: impl FnOnce() -> BackupError,
) -> Result<Vec<u8>> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            not_found()
        } else {
            BackupError::Io(format!("cannot run {tool}: {e}"))
        }
    })?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let finished = tokio::time::timeout(limit, async {
        tokio::join!(child.wait(), read_stdout(stdout), read_stderr_tail(stderr))
    })
    .await;
    let (status, stdout, stderr) = match finished {
        Ok(done) => done,
        Err(_) => {
            // Kill and reap, so no zombie or running child is left behind.
            let _ = child.kill().await;
            return Err(BackupError::Timeout(tool));
        }
    };

    let status = status.map_err(|e| BackupError::Io(format!("cannot wait for {tool}: {e}")))?;
    if status.success() {
        Ok(stdout)
    } else {
        Err(BackupError::Tool {
            tool,
            status: status.code(),
            stderr,
        })
    }
}

/// Where the PostgreSQL client tools live: `bin_dir/<tool>` or `<tool>` on `PATH`.
#[derive(Debug, Clone, Default)]
pub struct PgTools {
    pub bin_dir: Option<PathBuf>,
}

impl PgTools {
    fn program(&self, tool: &str) -> PathBuf {
        match &self.bin_dir {
            Some(dir) => dir.join(tool),
            None => PathBuf::from(tool),
        }
    }

    fn not_found(&self, tool: &str) -> BackupError {
        match &self.bin_dir {
            Some(dir) => config(format!("{tool} not found in {}", dir.display())),
            None => config(format!("{tool} not found on PATH")),
        }
    }

    /// Runs one tool to completion and returns its stdout. The whole run is
    /// bounded by `limit`: on expiry the child is killed and reaped. Dropping
    /// the returned future also kills it (`kill_on_drop`).
    async fn run(
        &self,
        tool: &'static str,
        args: Vec<OsString>,
        env: &[(&'static str, String)],
        limit: Duration,
    ) -> Result<Vec<u8>> {
        let cmd = build_command(
            self.program(tool),
            &args,
            env,
            std::env::vars_os().map(|(name, _)| name),
        );
        run_command(cmd, tool, limit, || self.not_found(tool)).await
    }

    /// Dumps the database in custom format to `out` and returns the
    /// `pg_dump --version` line. A failed or timed-out dump leaves no partial
    /// file behind.
    pub async fn dump(&self, conn: &PgConn, out: &Path, timeout: Duration) -> Result<String> {
        let started = Instant::now();
        let version = self
            .run("pg_dump", vec!["--version".into()], &[], timeout)
            .await?;
        let version = String::from_utf8_lossy(&version).trim().to_string();
        if version.is_empty() {
            return Err(BackupError::Io("pg_dump --version printed nothing".into()));
        }

        let args = vec![
            "--format=custom".into(),
            "--no-password".into(),
            "--file".into(),
            out.as_os_str().to_owned(),
        ];
        let remaining = timeout.saturating_sub(started.elapsed());
        match self.run("pg_dump", args, &conn.env(), remaining).await {
            Ok(_) => Ok(version),
            Err(e) => {
                let _ = tokio::fs::remove_file(out).await;
                Err(e)
            }
        }
    }

    /// Number of entries in the dump's table of contents (`pg_restore --list`);
    /// a dump without any is an [`BackupError::Integrity`] error.
    pub async fn toc_entries(&self, dump: &Path) -> Result<usize> {
        let args = vec!["--list".into(), "--".into(), dump.as_os_str().to_owned()];
        let listing = self.run("pg_restore", args, &[], TOC_TIMEOUT).await?;
        let entries = String::from_utf8_lossy(&listing)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with(';'))
            .count();
        if entries == 0 {
            return Err(BackupError::Integrity(format!(
                "{} has no entries in its table of contents",
                dump.display()
            )));
        }
        Ok(entries)
    }

    /// Fails with [`BackupError::TargetNotEmpty`] unless the database has no
    /// objects (relations, functions, types, extra schemas) outside the system
    /// schemas `pg_catalog`, `information_schema`, `pg_toast*` and `pg_temp_*`.
    /// A fresh database, whose `public` schema is empty, passes.
    pub async fn ensure_empty(&self, conn: &PgConn) -> Result<()> {
        // Counts every object in a non-system schema: relations (including
        // standalone composite types), functions/procedures (this includes
        // extension-owned ones), types without a relation (enums, domains,
        // base and range types; array types follow their element type and are
        // skipped), and user schemas other than the default `public`.
        const SQL: &str = "WITH ns AS (SELECT oid, nspname FROM pg_namespace \
            WHERE nspname NOT IN ('pg_catalog','information_schema') \
            AND nspname NOT LIKE 'pg\\_toast%' \
            AND nspname NOT LIKE 'pg\\_temp\\_%') \
            SELECT \
            (SELECT count(*) FROM pg_class c JOIN ns ON ns.oid = c.relnamespace \
              WHERE c.relkind IN ('r','p','v','m','S','f','c')) \
            + (SELECT count(*) FROM pg_proc p JOIN ns ON ns.oid = p.pronamespace) \
            + (SELECT count(*) FROM pg_type t JOIN ns ON ns.oid = t.typnamespace \
              WHERE t.typrelid = 0 AND t.typcategory <> 'A') \
            + (SELECT count(*) FROM ns WHERE nspname <> 'public')";
        let args = [
            "-X",
            "-q",
            "-t",
            "-A",
            "-v",
            "ON_ERROR_STOP=1",
            "--no-password",
            "-c",
            SQL,
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        let output = self.run("psql", args, &conn.env(), PSQL_TIMEOUT).await?;
        let text = String::from_utf8_lossy(&output);
        match text.trim().parse::<u64>() {
            Ok(0) => Ok(()),
            Ok(_) => Err(BackupError::TargetNotEmpty),
            Err(_) => Err(BackupError::Io(
                "psql returned an unexpected answer to the emptiness check".into(),
            )),
        }
    }

    /// Restores `dump` into the database in `conn`, which must be empty
    /// ([`ensure_empty`](Self::ensure_empty) runs first and nothing is changed
    /// if it fails). The restore is one transaction that stops at the first error.
    pub async fn restore_into_empty(
        &self,
        conn: &PgConn,
        dump: &Path,
        timeout: Duration,
    ) -> Result<()> {
        self.ensure_empty(conn).await?;
        let args = vec![
            "--no-password".into(),
            "--no-owner".into(),
            "--no-privileges".into(),
            "--exit-on-error".into(),
            "--single-transaction".into(),
            "--dbname".into(),
            dbname_conninfo(&conn.database).into(),
            "--".into(),
            dump.as_os_str().to_owned(),
        ];
        self.run("pg_restore", args, &conn.env(), timeout)
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    const PASSWORD: &str = "p@ss:w/rd%#1 x";
    const ENCODED: &str = "p%40ss%3Aw%2Frd%25%231%20x";

    fn full_url() -> String {
        format!("postgres://erp%20user:{ENCODED}@db.example:5433/erp%5Fdb?sslmode=require")
    }

    fn conn() -> PgConn {
        PgConn::from_url(&full_url()).unwrap()
    }

    fn config_message(r: Result<PgConn>) -> String {
        match r {
            Err(BackupError::Config(m)) => m,
            Err(e) => panic!("expected Config, got {e}"),
            Ok(_) => panic!("expected Config, got Ok"),
        }
    }

    #[test]
    fn from_url_percent_decodes_user_password_and_database() {
        let c = conn();
        assert_eq!(c.user, "erp user");
        assert_eq!(c.password.as_deref(), Some(PASSWORD));
        assert_eq!(c.database, "erp_db");
        assert_eq!(c.host.as_deref(), Some("db.example"));
        assert_eq!(c.port, Some(5433));
        assert_eq!(c.sslmode.as_deref(), Some("require"));
    }

    #[test]
    fn from_url_accepts_postgresql_scheme_and_missing_host() {
        let c = PgConn::from_url("postgresql://u@/db").unwrap();
        assert_eq!(c.host, None);
        assert_eq!(c.port, None);
        assert_eq!(c.password, None);
        assert_eq!(c.sslmode, None);
        assert_eq!((c.user.as_str(), c.database.as_str()), ("u", "db"));
        let c = PgConn::from_url("postgres://u@/db").unwrap();
        assert_eq!(c.host, None);
    }

    #[test]
    fn from_url_unwraps_ipv6_hosts() {
        let c = PgConn::from_url("postgres://u@[::1]:5544/db").unwrap();
        assert_eq!(c.host.as_deref(), Some("::1"));
        assert_eq!(c.port, Some(5544));
    }

    #[test]
    fn from_url_rejects_bad_input_without_leaking_the_password() {
        let secret = format!("postgres://u:{ENCODED}@h");
        for bad in [
            secret.clone(),
            format!("{secret}/"),
            format!("mysql://u:{ENCODED}@h/db"),
            format!("postgres://:{ENCODED}@h/db"),
            "postgres://h/db".to_string(),
            format!("postgres://u:{ENCODED}@h/db?sslmode=bogus"),
            "postgres://u:%zz@h/db".to_string(),
            "postgres://u:%ff@h/db".to_string(),
            "not a url".to_string(),
        ] {
            let m = config_message(PgConn::from_url(&bad));
            assert!(!m.contains(PASSWORD) && !m.contains(ENCODED), "{m}");
        }
    }

    #[test]
    fn from_url_accepts_application_name_and_sslmode_only() {
        let c = PgConn::from_url("postgres://u@h/db?application_name=x&sslmode=require").unwrap();
        assert_eq!(c.sslmode.as_deref(), Some("require"));
        let c = PgConn::from_url("postgres://u@h/db?application_name=erp+backup").unwrap();
        assert_eq!(c.sslmode, None);
    }

    #[test]
    fn from_url_rejects_other_parameters_naming_only_the_key() {
        // Silently dropping `host` & co. would retarget the connection.
        for key in [
            "host",
            "port",
            "dbname",
            "user",
            "password",
            "sslrootcert",
            "options",
        ] {
            let url = format!("postgres://u@h/db?sslmode=require&{key}=sekrit-{PASSWORD}");
            let m = config_message(PgConn::from_url(&url));
            assert!(m.contains(key), "{m}");
            assert!(!m.contains("sekrit") && !m.contains(PASSWORD), "{m}");
        }
        let m = config_message(PgConn::from_url(
            "postgres://u@h/db?host=/var/run/postgresql",
        ));
        assert!(m.contains("host") && !m.contains("/var/run"), "{m}");
        let m = config_message(PgConn::from_url("postgres://u@h/db?port=5555"));
        assert!(m.contains("port") && !m.contains("5555"), "{m}");
    }

    #[test]
    fn debug_masks_the_password() {
        let shown = format!("{:?}", conn());
        assert!(!shown.contains(PASSWORD), "{shown}");
        assert!(!shown.contains(ENCODED), "{shown}");
        assert!(shown.contains(r#"password: Some("***")"#), "{shown}");
        assert!(
            format!("{:?}", PgConn::from_url("postgres://u@/db").unwrap())
                .contains("password: None")
        );
    }

    #[test]
    fn env_maps_only_the_set_fields() {
        let env = conn().env();
        let get = |k: &str| env.iter().find(|(n, _)| *n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("PGHOST"), Some("db.example"));
        assert_eq!(get("PGPORT"), Some("5433"));
        assert_eq!(get("PGUSER"), Some("erp user"));
        assert_eq!(get("PGPASSWORD"), Some(PASSWORD));
        assert_eq!(get("PGDATABASE"), Some("erp_db"));
        assert_eq!(get("PGSSLMODE"), Some("require"));

        let env = PgConn::from_url("postgres://u@/db").unwrap().env();
        let names: Vec<_> = env.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, ["PGUSER", "PGDATABASE"]);
    }

    #[test]
    fn with_database_changes_only_the_database() {
        let c = conn().with_database("other");
        assert_eq!(c.database, "other");
        assert_eq!(c.password.as_deref(), Some(PASSWORD));
        assert_eq!(c.host.as_deref(), Some("db.example"));
    }

    #[test]
    fn ambient_pg_variables_are_removed_and_ours_win() {
        let ambient = ["PGHOST", "PGOPTIONS", "pgservice", "HOME", "PATH"]
            .into_iter()
            .map(OsString::from);
        let cmd = build_command(
            PathBuf::from("pg_dump"),
            &[OsString::from("--version")],
            &[("PGHOST", "mine".to_string())],
            ambient,
        );
        let envs: Vec<_> = cmd
            .as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        let get = |k: &str| envs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(get("PGHOST"), Some(Some("mine".to_string())));
        assert_eq!(get("PGOPTIONS"), Some(None));
        assert_eq!(get("pgservice"), Some(None));
        assert_eq!(get("HOME"), None);
        assert_eq!(get("PATH"), None);
    }

    #[test]
    fn dbname_conninfo_is_quoted() {
        assert_eq!(dbname_conninfo("erp_db"), "dbname='erp_db'");
        assert_eq!(
            dbname_conninfo(r"a b'c\d host=evil"),
            r"dbname='a b\'c\\d host=evil'"
        );
    }

    #[cfg(unix)]
    mod stubbed {
        use super::*;
        use std::os::unix::fs::PermissionsExt;
        use std::time::Instant;

        fn write_stub(dir: &Path, name: &str, body: &str) {
            let path = dir.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn tools(dir: &Path) -> PgTools {
            PgTools {
                bin_dir: Some(dir.to_path_buf()),
            }
        }

        const VERSION: &str =
            r#"if [ "$1" = "--version" ]; then echo "pg_dump (PostgreSQL) 16.99"; exit 0; fi"#;
        const SECS: Duration = Duration::from_secs(20);

        fn proc_alive(pid: &str) -> bool {
            std::process::Command::new("kill")
                .args(["-0", pid])
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        }

        #[tokio::test]
        async fn password_reaches_the_tool_only_through_pgpassword() {
            let bin = tempfile::tempdir().unwrap();
            let rec = tempfile::tempdir().unwrap();
            let r = rec.path().display();
            write_stub(
                bin.path(),
                "pg_dump",
                &format!("{VERSION}\nprintf '%s\\n' \"$@\" > {r}/args\nenv > {r}/env"),
            );
            let out = rec.path().join("out.dump");
            let version = tools(bin.path()).dump(&conn(), &out, SECS).await.unwrap();
            assert_eq!(version, "pg_dump (PostgreSQL) 16.99");

            let args = std::fs::read_to_string(rec.path().join("args")).unwrap();
            let env = std::fs::read_to_string(rec.path().join("env")).unwrap();
            assert!(
                !args.contains(PASSWORD) && !args.contains(ENCODED),
                "password in argv"
            );
            let lines: Vec<_> = args.lines().collect();
            assert_eq!(
                lines,
                [
                    "--format=custom",
                    "--no-password",
                    "--file",
                    out.to_str().unwrap()
                ]
            );
            assert_eq!(
                env.matches(PASSWORD).count(),
                1,
                "password must appear once, in PGPASSWORD"
            );
            assert!(env.lines().any(|l| l == format!("PGPASSWORD={PASSWORD}")));
            assert!(env.lines().any(|l| l == "PGUSER=erp user"));
            assert!(env.lines().any(|l| l == "PGDATABASE=erp_db"));
            assert!(env.lines().any(|l| l == "PGHOST=db.example"));
        }

        #[tokio::test]
        async fn nonzero_exit_carries_status_and_stderr() {
            let bin = tempfile::tempdir().unwrap();
            write_stub(
                bin.path(),
                "pg_dump",
                &format!("{VERSION}\necho 'pg_dump: error: boom' >&2\nexit 1"),
            );
            let out = bin.path().join("out.dump");
            std::fs::write(&out, b"partial").unwrap();
            match tools(bin.path()).dump(&conn(), &out, SECS).await {
                Err(BackupError::Tool {
                    tool,
                    status,
                    stderr,
                }) => {
                    assert_eq!((tool, status), ("pg_dump", Some(1)));
                    assert!(stderr.contains("pg_dump: error: boom"), "{stderr}");
                }
                other => panic!("unexpected: {other:?}"),
            }
            assert!(!out.exists(), "a failed dump must not leave a partial file");
        }

        #[tokio::test]
        async fn huge_stderr_does_not_deadlock_and_keeps_the_tail() {
            let bin = tempfile::tempdir().unwrap();
            write_stub(
                bin.path(),
                "pg_dump",
                &format!(
                    "{VERSION}\nhead -c 300000 /dev/zero | tr '\\0' 'a' >&2\necho TAIL-MARKER >&2\nexit 1"
                ),
            );
            let out = bin.path().join("out.dump");
            match tools(bin.path()).dump(&conn(), &out, SECS).await {
                Err(BackupError::Tool { status, stderr, .. }) => {
                    assert_eq!(status, Some(1));
                    assert!(stderr.len() <= 4096, "{}", stderr.len());
                    assert!(stderr.trim_end().ends_with("TAIL-MARKER"));
                }
                other => panic!("unexpected: {other:?}"),
            }
        }

        #[tokio::test]
        async fn death_by_signal_has_no_status() {
            let bin = tempfile::tempdir().unwrap();
            write_stub(bin.path(), "pg_dump", &format!("{VERSION}\nkill -9 $$"));
            let out = bin.path().join("out.dump");
            match tools(bin.path()).dump(&conn(), &out, SECS).await {
                Err(BackupError::Tool { status, .. }) => assert_eq!(status, None),
                other => panic!("unexpected: {other:?}"),
            }
        }

        #[tokio::test]
        async fn a_hung_tool_is_killed_on_timeout() {
            let bin = tempfile::tempdir().unwrap();
            let rec = tempfile::tempdir().unwrap();
            let pidfile = rec.path().join("pid");
            // `exec` makes the shell's PID the sleeper's PID.
            write_stub(
                bin.path(),
                "pg_dump",
                &format!("{VERSION}\necho $$ > {}\nexec sleep 60", pidfile.display()),
            );
            let out = rec.path().join("out.dump");
            let started = Instant::now();
            let r = tools(bin.path())
                .dump(&conn(), &out, Duration::from_secs(2))
                .await;
            assert!(matches!(r, Err(BackupError::Timeout("pg_dump"))), "{r:?}");
            assert!(started.elapsed() < Duration::from_secs(30));
            let pid = std::fs::read_to_string(&pidfile).expect("stub must have started");
            assert!(
                !proc_alive(pid.trim()),
                "pg_dump child {pid} survived the timeout"
            );
            assert!(!out.exists());
        }

        #[tokio::test]
        async fn dropping_the_future_kills_the_child() {
            let bin = tempfile::tempdir().unwrap();
            let rec = tempfile::tempdir().unwrap();
            let pidfile = rec.path().join("pid");
            write_stub(
                bin.path(),
                "psql",
                &format!("echo $$ > {}\nexec sleep 60", pidfile.display()),
            );
            let t = tools(bin.path());
            let c = conn();
            let r = tokio::time::timeout(Duration::from_secs(2), t.ensure_empty(&c)).await;
            assert!(r.is_err(), "the stub never finishes");
            tokio::time::sleep(Duration::from_millis(300)).await;
            let pid = std::fs::read_to_string(&pidfile).expect("stub must have started");
            assert!(
                !proc_alive(pid.trim()),
                "psql child {pid} survived the drop"
            );
        }

        #[tokio::test]
        async fn missing_tool_is_a_config_error_naming_the_tool() {
            let bin = tempfile::tempdir().unwrap();
            let out = bin.path().join("out.dump");
            match tools(bin.path()).dump(&conn(), &out, SECS).await {
                Err(BackupError::Config(m)) => {
                    assert!(m.starts_with("pg_dump not found"), "{m}");
                    assert!(m.contains(&bin.path().display().to_string()), "{m}");
                    assert!(!m.contains(PASSWORD) && !m.contains(ENCODED));
                }
                other => panic!("unexpected: {other:?}"),
            }
        }

        #[tokio::test]
        async fn toc_entries_counts_non_comment_lines() {
            let bin = tempfile::tempdir().unwrap();
            write_stub(
                bin.path(),
                "pg_restore",
                "printf ';\\n; Archive created at now\\n\\n1; 1 2 TABLE public a x\\n2; 3 4 TABLE public b x\\n\\n'",
            );
            let n = tools(bin.path())
                .toc_entries(Path::new("d.dump"))
                .await
                .unwrap();
            assert_eq!(n, 2);
        }

        #[tokio::test]
        async fn toc_with_no_entries_is_an_integrity_error() {
            let bin = tempfile::tempdir().unwrap();
            write_stub(bin.path(), "pg_restore", "printf ';\\n; only comments\\n'");
            let r = tools(bin.path()).toc_entries(Path::new("d.dump")).await;
            assert!(matches!(r, Err(BackupError::Integrity(_))), "{r:?}");
        }

        #[tokio::test]
        async fn toc_failure_is_a_tool_error() {
            let bin = tempfile::tempdir().unwrap();
            write_stub(bin.path(), "pg_restore", "echo 'not a dump' >&2\nexit 1");
            match tools(bin.path()).toc_entries(Path::new("d.dump")).await {
                Err(BackupError::Tool {
                    tool,
                    status,
                    stderr,
                }) => {
                    assert_eq!((tool, status), ("pg_restore", Some(1)));
                    assert!(stderr.contains("not a dump"));
                }
                other => panic!("unexpected: {other:?}"),
            }
        }

        #[tokio::test]
        async fn ensure_empty_interprets_the_count() {
            let bin = tempfile::tempdir().unwrap();
            let rec = tempfile::tempdir().unwrap();
            let r = rec.path().display();
            write_stub(
                bin.path(),
                "psql",
                &format!("printf '%s\\n' \"$@\" > {r}/args\nenv > {r}/env\ncat {r}/answer"),
            );
            let t = tools(bin.path());
            let answer = rec.path().join("answer");

            std::fs::write(&answer, " 0\n").unwrap();
            t.ensure_empty(&conn()).await.unwrap();

            let args = std::fs::read_to_string(rec.path().join("args")).unwrap();
            let env = std::fs::read_to_string(rec.path().join("env")).unwrap();
            assert!(!args.contains(PASSWORD) && !args.contains(ENCODED));
            assert!(!args.contains("erp_db"), "the database goes via PGDATABASE");
            assert!(env.lines().any(|l| l == format!("PGPASSWORD={PASSWORD}")));
            let lines: Vec<_> = args.lines().collect();
            assert_eq!(
                &lines[..9],
                [
                    "-X",
                    "-q",
                    "-t",
                    "-A",
                    "-v",
                    "ON_ERROR_STOP=1",
                    "--no-password",
                    "-c",
                    lines[8]
                ]
            );
            assert!(lines[8].contains("pg_class") && lines[8].contains("'r','p','v','m','S','f'"));
            assert!(lines[8].contains("pg_catalog") && lines[8].contains("information_schema"));
            assert!(lines[8].contains(r"'pg\_toast%'") && lines[8].contains(r"'pg\_temp\_%'"));
            // Functions, types and schemas count too, not only relations.
            assert!(lines[8].contains("pg_proc") && lines[8].contains("pg_type"));
            assert!(lines[8].contains("pg_namespace") && lines[8].contains("'public'"));

            std::fs::write(&answer, "3\n").unwrap();
            assert!(matches!(
                t.ensure_empty(&conn()).await,
                Err(BackupError::TargetNotEmpty)
            ));

            std::fs::write(&answer, "what\n").unwrap();
            assert!(matches!(
                t.ensure_empty(&conn()).await,
                Err(BackupError::Io(_))
            ));
            std::fs::write(&answer, "").unwrap();
            assert!(matches!(
                t.ensure_empty(&conn()).await,
                Err(BackupError::Io(_))
            ));
        }

        #[tokio::test]
        async fn ensure_empty_reports_psql_failure() {
            let bin = tempfile::tempdir().unwrap();
            write_stub(
                bin.path(),
                "psql",
                "echo 'psql: error: connection refused' >&2\nexit 2",
            );
            match tools(bin.path()).ensure_empty(&conn()).await {
                Err(BackupError::Tool {
                    tool,
                    status,
                    stderr,
                }) => {
                    assert_eq!((tool, status), ("psql", Some(2)));
                    assert!(stderr.contains("connection refused"));
                }
                other => panic!("unexpected: {other:?}"),
            }
        }

        #[tokio::test]
        async fn restore_is_refused_before_pg_restore_runs_when_target_has_objects() {
            let bin = tempfile::tempdir().unwrap();
            let rec = tempfile::tempdir().unwrap();
            let marker = rec.path().join("restore-ran");
            write_stub(bin.path(), "psql", "echo 5");
            write_stub(
                bin.path(),
                "pg_restore",
                &format!("touch {}", marker.display()),
            );
            let r = tools(bin.path())
                .restore_into_empty(&conn(), Path::new("d.dump"), SECS)
                .await;
            assert!(matches!(r, Err(BackupError::TargetNotEmpty)), "{r:?}");
            assert!(
                !marker.exists(),
                "pg_restore must not run against a non-empty database"
            );
        }

        #[tokio::test]
        async fn restore_runs_with_the_expected_arguments_and_environment() {
            let bin = tempfile::tempdir().unwrap();
            let rec = tempfile::tempdir().unwrap();
            let r = rec.path().display();
            write_stub(bin.path(), "psql", "echo 0");
            write_stub(
                bin.path(),
                "pg_restore",
                &format!("printf '%s\\n' \"$@\" > {r}/args\nenv > {r}/env"),
            );
            let dump = Path::new("/backups/erp.dump");
            tools(bin.path())
                .restore_into_empty(&conn().with_database("target db"), dump, SECS)
                .await
                .unwrap();
            let args = std::fs::read_to_string(rec.path().join("args")).unwrap();
            let env = std::fs::read_to_string(rec.path().join("env")).unwrap();
            assert!(!args.contains(PASSWORD) && !args.contains(ENCODED));
            assert!(env.lines().any(|l| l == format!("PGPASSWORD={PASSWORD}")));
            assert!(env.lines().any(|l| l == "PGDATABASE=target db"));
            let lines: Vec<_> = args.lines().collect();
            assert_eq!(
                lines,
                [
                    "--no-password",
                    "--no-owner",
                    "--no-privileges",
                    "--exit-on-error",
                    "--single-transaction",
                    "--dbname",
                    "dbname='target db'",
                    "--",
                    "/backups/erp.dump",
                ]
            );
        }

        #[tokio::test]
        async fn restore_timeout_kills_pg_restore() {
            let bin = tempfile::tempdir().unwrap();
            let rec = tempfile::tempdir().unwrap();
            let pidfile = rec.path().join("pid");
            write_stub(bin.path(), "psql", "echo 0");
            write_stub(
                bin.path(),
                "pg_restore",
                &format!("echo $$ > {}\nexec sleep 60", pidfile.display()),
            );
            let r = tools(bin.path())
                .restore_into_empty(&conn(), Path::new("d.dump"), Duration::from_secs(2))
                .await;
            assert!(
                matches!(r, Err(BackupError::Timeout("pg_restore"))),
                "{r:?}"
            );
            let pid = std::fs::read_to_string(&pidfile).expect("stub must have started");
            assert!(
                !proc_alive(pid.trim()),
                "pg_restore child {pid} survived the timeout"
            );
        }
    }
}
