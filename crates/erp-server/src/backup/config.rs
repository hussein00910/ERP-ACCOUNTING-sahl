//! Backup settings from the environment.
//!
//! Errors name the variable and what is wrong with it, never its value: the
//! recipient, the off-machine target (an `rclone` remote can carry a secret)
//! and the database URL (it carries the password) stay out of every message.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use erp_backup::{BackupConfig, Offsite, PgConn, PgTools, Retention, check_recipient};

use super::schedule::Schedule;
use super::{BackupHandle, BackupSettings};

const DIR: &str = "ERP_BACKUP_DIR";
const RECIPIENT: &str = "ERP_BACKUP_RECIPIENT";
const OFFSITE: &str = "ERP_BACKUP_OFFSITE";
const TIME: &str = "ERP_BACKUP_TIME";
const UTC_OFFSET: &str = "ERP_BACKUP_UTC_OFFSET";
const KEEP_RECENT: &str = "ERP_BACKUP_KEEP_RECENT";
const KEEP_MONTHS: &str = "ERP_BACKUP_KEEP_MONTHS";
const PG_BIN_DIR: &str = "ERP_PG_BIN_DIR";
const RCLONE_BIN: &str = "ERP_RCLONE_BIN";
const TIMEOUT_MINUTES: &str = "ERP_BACKUP_TIMEOUT_MINUTES";
const DEFAULT_TIMEOUT_MINUTES: u64 = 120;

/// Reads the backup settings. `get` returns a variable's value (production:
/// `std::env::var`); an empty or blank value counts as not set, other values
/// are trimmed.
///
/// - `ERP_BACKUP_DIR` (an absolute path) and `ERP_BACKUP_RECIPIENT` (an `age`
///   public key) switch backups on; neither set means backups are off
///   (`BackupHandle::unconfigured` and the default schedule), only one of them
///   is an error.
/// - `ERP_BACKUP_OFFSITE`: `dir:<absolute path>` or `rclone:<remote>:<path>`;
///   unset for no off-machine copy. `ERP_RCLONE_BIN` (default `rclone`) runs
///   the latter.
/// - `ERP_BACKUP_TIME` (`HH:MM`, default `02:30`) and `ERP_BACKUP_UTC_OFFSET`
///   (`±HH:MM`, default `+03:00`): when the daily backup is due.
/// - `ERP_BACKUP_KEEP_RECENT` (7) and `ERP_BACKUP_KEEP_MONTHS` (12): positive
///   whole numbers, see `Retention`.
/// - `ERP_PG_BIN_DIR`: where `pg_dump` and `pg_restore` live; unset for `PATH`.
/// - `ERP_BACKUP_TIMEOUT_MINUTES` (default 120): the longest `pg_dump` may run.
///
/// `database_url` is what is dumped; it is only read when backups are on.
pub fn backup_from_env(
    database_url: &str,
    get: impl Fn(&str) -> Option<String>,
) -> Result<(BackupHandle, Schedule), String> {
    let (dir, recipient) = match (var(&get, DIR)?, var(&get, RECIPIENT)?) {
        (None, None) => return Ok((BackupHandle::unconfigured(), Schedule::default())),
        (Some(dir), Some(recipient)) => (dir, recipient),
        (Some(_), None) => return Err(format!("{RECIPIENT} is not set, but {DIR} is")),
        (None, Some(_)) => return Err(format!("{DIR} is not set, but {RECIPIENT} is")),
    };
    // A relative directory would follow the server's working directory.
    if !Path::new(&dir).is_absolute() {
        return Err(format!("{DIR} must be an absolute path"));
    }
    check_recipient(&recipient)
        .map_err(|_| format!("{RECIPIENT} is not an age public key (it starts with age1)"))?;

    let defaults = Schedule::default();
    let schedule = Schedule {
        time_of_day_secs: match var(&get, TIME)? {
            Some(time) => Schedule::parse_time(&time).map_err(|e| format!("{TIME} {e}"))?,
            None => defaults.time_of_day_secs,
        },
        utc_offset_secs: match var(&get, UTC_OFFSET)? {
            Some(offset) => {
                Schedule::parse_offset(&offset).map_err(|e| format!("{UTC_OFFSET} {e}"))?
            }
            None => defaults.utc_offset_secs,
        },
    };

    let rclone_bin = var(&get, RCLONE_BIN)?.unwrap_or_else(|| "rclone".into());
    let offsite = var(&get, OFFSITE)?
        .map(|spec| {
            let offsite = Offsite::parse(&spec, Path::new(&rclone_bin))
                .map_err(|_| format!("{OFFSITE} must be dir:<path> or rclone:<remote>:<path>"))?;
            match &offsite {
                Offsite::Dir(dir) if !dir.is_absolute() => {
                    Err(format!("{OFFSITE} dir:<path> must be an absolute path"))
                }
                _ => Ok(offsite),
            }
        })
        .transpose()?;
    let minutes: u64 = positive(&get, TIMEOUT_MINUTES, DEFAULT_TIMEOUT_MINUTES)?;
    let dump_timeout = minutes
        .checked_mul(60)
        .map(Duration::from_secs)
        .ok_or_else(|| format!("{TIMEOUT_MINUTES} is too large"))?;
    let retention = Retention {
        keep_recent: positive(&get, KEEP_RECENT, Retention::default().keep_recent)?,
        keep_months: positive(&get, KEEP_MONTHS, Retention::default().keep_months)?,
    };
    // The library promises its URL errors carry no password or parameter value.
    let conn = PgConn::from_url(database_url)
        .map_err(|e| format!("DATABASE_URL cannot be used for backups: {e}"))?;

    let config = BackupConfig {
        dir: PathBuf::from(dir),
        recipient,
        conn,
        pg: PgTools {
            bin_dir: var(&get, PG_BIN_DIR)?.map(PathBuf::from),
        },
        offsite,
        retention,
        dump_timeout,
    };
    Ok((BackupHandle::new(BackupSettings { config }), schedule))
}

/// The trimmed value of `name`; `None` when it is not set or blank. A value
/// with U+FFFD came from bytes that are not UTF-8 (`to_string_lossy`).
fn var(get: &impl Fn(&str) -> Option<String>, name: &str) -> Result<Option<String>, String> {
    let Some(raw) = get(name) else {
        return Ok(None);
    };
    if raw.contains('\u{FFFD}') {
        return Err(format!("{name} is not valid UTF-8"));
    }
    let value = raw.trim();
    Ok((!value.is_empty()).then(|| value.to_owned()))
}

/// `name` as a whole number above zero, or `default` when it is not set.
fn positive<T: FromStr + Default + PartialEq>(
    get: &impl Fn(&str) -> Option<String>,
    name: &str,
    default: T,
) -> Result<T, String> {
    match var(get, name)? {
        None => Ok(default),
        Some(text) => text
            .parse::<T>()
            .ok()
            .filter(|n| *n != T::default())
            .ok_or_else(|| format!("{name} must be a whole number above zero")),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::time::Duration;

    use erp_backup::{BackupConfig, Offsite, Retention, generate_identity};

    use super::*;

    const DB_URL: &str = "postgres://erp:Sup3rS3cret@db.local:5432/erp_prod";

    fn recipient() -> String {
        generate_identity().1
    }

    /// `backup_from_env` over fixed variables.
    fn load(vars: &[(&str, &str)]) -> Result<(BackupHandle, Schedule), String> {
        load_url(DB_URL, vars)
    }

    fn load_url(url: &str, vars: &[(&str, &str)]) -> Result<(BackupHandle, Schedule), String> {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        backup_from_env(url, |name| map.get(name).cloned())
    }

    /// The settings of a configured handle.
    fn config_of(handle: &BackupHandle) -> BackupConfig {
        handle.0.as_ref().expect("configured").config.clone()
    }

    fn base(recipient: &str) -> Vec<(&str, &str)> {
        vec![
            ("ERP_BACKUP_DIR", "/srv/erp/backups"),
            ("ERP_BACKUP_RECIPIENT", recipient),
        ]
    }

    #[test]
    fn nothing_set_is_unconfigured_with_the_default_schedule() {
        let (handle, schedule) = load(&[]).unwrap();
        assert!(!handle.is_configured());
        assert!(!handle.offsite_configured());
        assert_eq!(schedule, Schedule::default());
    }

    #[test]
    fn other_variables_alone_do_not_switch_backups_on_and_the_url_is_not_read() {
        let vars = [
            ("ERP_BACKUP_OFFSITE", "dir:/mnt/x"),
            ("ERP_BACKUP_TIME", "04:00"),
        ];
        let (handle, _) = load_url("not a url at all", &vars).unwrap();
        assert!(!handle.is_configured());
    }

    #[test]
    fn empty_and_blank_values_count_as_not_set() {
        let (handle, schedule) = load(&[
            ("ERP_BACKUP_DIR", ""),
            ("ERP_BACKUP_RECIPIENT", "  \n"),
            ("ERP_BACKUP_TIME", ""),
        ])
        .unwrap();
        assert!(!handle.is_configured());
        assert_eq!(schedule, Schedule::default());

        // An empty optional variable is its default.
        let r = recipient();
        let mut vars = base(&r);
        vars.extend([
            ("ERP_BACKUP_OFFSITE", ""),
            ("ERP_PG_BIN_DIR", ""),
            ("ERP_BACKUP_TIME", " "),
            ("ERP_BACKUP_KEEP_RECENT", ""),
        ]);
        let (handle, schedule) = load(&vars).unwrap();
        let cfg = config_of(&handle);
        assert!(cfg.offsite.is_none());
        assert_eq!(cfg.pg.bin_dir, None);
        assert_eq!(cfg.retention, Retention::default());
        assert_eq!(schedule, Schedule::default());
    }

    #[test]
    fn only_one_of_dir_and_recipient_is_an_error_naming_the_missing_one() {
        let err = load(&[("ERP_BACKUP_DIR", "/srv/b")]).err().unwrap();
        assert!(err.contains("ERP_BACKUP_RECIPIENT"), "{err}");
        assert!(!err.contains("/srv/b"), "{err}");

        let r = recipient();
        let err = load(&[("ERP_BACKUP_RECIPIENT", &r)]).err().unwrap();
        assert!(err.contains("ERP_BACKUP_DIR"), "{err}");
        assert!(!err.contains(&r), "{err}");
    }

    #[test]
    fn a_full_set_is_configured_with_the_defaults_filled_in() {
        let r = recipient();
        let (handle, schedule) = load(&base(&r)).unwrap();
        assert!(handle.is_configured());
        assert!(!handle.offsite_configured());
        assert_eq!(schedule, Schedule::default());
        let cfg = config_of(&handle);
        assert_eq!(cfg.dir, PathBuf::from("/srv/erp/backups"));
        assert_eq!(cfg.recipient, r);
        assert_eq!(cfg.conn.database, "erp_prod");
        assert_eq!(cfg.conn.user, "erp");
        assert_eq!(cfg.conn.password.as_deref(), Some("Sup3rS3cret"));
        assert_eq!(cfg.pg.bin_dir, None);
        assert!(cfg.offsite.is_none());
        assert_eq!(cfg.retention.keep_recent, 7);
        assert_eq!(cfg.retention.keep_months, 12);
        assert_eq!(cfg.dump_timeout, Duration::from_secs(120 * 60));
    }

    #[test]
    fn every_variable_is_applied() {
        let r = recipient();
        let mut vars = base(&r);
        vars.extend([
            ("ERP_BACKUP_OFFSITE", "dir:/mnt/offsite"),
            ("ERP_BACKUP_TIME", "23:15"),
            ("ERP_BACKUP_UTC_OFFSET", "-05:30"),
            ("ERP_BACKUP_KEEP_RECENT", "3"),
            ("ERP_BACKUP_KEEP_MONTHS", "24"),
            ("ERP_PG_BIN_DIR", "/usr/lib/postgresql/16/bin"),
            ("ERP_BACKUP_TIMEOUT_MINUTES", "45"),
        ]);
        let (handle, schedule) = load(&vars).unwrap();
        assert!(handle.offsite_configured());
        assert_eq!(
            schedule,
            Schedule {
                time_of_day_secs: 23 * 3600 + 15 * 60,
                utc_offset_secs: -(5 * 3600 + 30 * 60),
            }
        );
        let cfg = config_of(&handle);
        assert_eq!(
            cfg.offsite,
            Some(Offsite::Dir(PathBuf::from("/mnt/offsite")))
        );
        assert_eq!(
            cfg.pg.bin_dir,
            Some(PathBuf::from("/usr/lib/postgresql/16/bin"))
        );
        assert_eq!(cfg.retention.keep_recent, 3);
        assert_eq!(cfg.retention.keep_months, 24);
        assert_eq!(cfg.dump_timeout, Duration::from_secs(45 * 60));
    }

    #[test]
    fn rclone_offsite_uses_the_rclone_binary_setting() {
        let r = recipient();
        let mut vars = base(&r);
        vars.push(("ERP_BACKUP_OFFSITE", "rclone:mega:erp-backups"));
        let (handle, _) = load(&vars).unwrap();
        assert_eq!(
            config_of(&handle).offsite,
            Some(Offsite::Rclone {
                remote: "mega:erp-backups".into(),
                bin: PathBuf::from("rclone"),
            })
        );

        vars.push(("ERP_RCLONE_BIN", "/opt/rclone/rclone"));
        let (handle, _) = load(&vars).unwrap();
        assert_eq!(
            config_of(&handle).offsite,
            Some(Offsite::Rclone {
                remote: "mega:erp-backups".into(),
                bin: PathBuf::from("/opt/rclone/rclone"),
            })
        );
    }

    #[test]
    fn values_are_trimmed() {
        let r = recipient();
        let padded = format!("  {r}\n");
        let mut vars = base(&padded);
        vars.push(("ERP_BACKUP_TIME", " 04:05 \n"));
        let (handle, schedule) = load(&vars).unwrap();
        assert_eq!(config_of(&handle).recipient, r);
        assert_eq!(schedule.time_of_day_secs, 4 * 3600 + 5 * 60);
    }

    /// Runs `load` with `name` set to `value` on top of a valid configuration
    /// and returns the error.
    fn error_with(name: &'static str, value: &'static str) -> String {
        let r = recipient();
        let mut vars = base(&r);
        vars.retain(|(k, _)| *k != name);
        vars.push((name, value));
        let err = load(&vars).err().unwrap_or_else(|| {
            panic!("{name}={value:?} must be rejected");
        });
        assert!(err.contains(name), "{name}={value:?}: {err}");
        assert!(!err.contains(&r), "recipient in {err}");
        assert!(!err.contains("Sup3rS3cret"), "password in {err}");
        assert!(!err.contains("erp_prod"), "database in {err}");
        assert!(!err.contains("db.local"), "host in {err}");
        err
    }

    #[test]
    fn a_bad_recipient_names_the_variable_and_never_echoes_it() {
        let (secret_identity, _) = generate_identity();
        for bad in ["age1notakey", "hello", "not-a-key-SECRETVALUE"] {
            let err = error_with("ERP_BACKUP_RECIPIENT", bad);
            assert!(!err.contains(bad), "{err}");
        }
        // Pasting the private identity by mistake must not print it either.
        let err = load(&[
            ("ERP_BACKUP_DIR", "/srv/b"),
            ("ERP_BACKUP_RECIPIENT", &secret_identity),
        ])
        .err()
        .unwrap();
        assert!(err.contains("ERP_BACKUP_RECIPIENT"), "{err}");
        assert!(!err.contains(secret_identity.trim()), "{err}");
    }

    #[test]
    fn a_bad_time_or_offset_names_the_variable() {
        for bad in ["24:00", "2:5", "99", "12:60", "٠٢:٣٠"] {
            error_with("ERP_BACKUP_TIME", bad);
        }
        for bad in ["+3:00", "+15:00", "03:00", "-14:30", "UTC"] {
            error_with("ERP_BACKUP_UTC_OFFSET", bad);
        }
    }

    #[test]
    fn keep_counts_and_the_timeout_must_be_positive_whole_numbers() {
        for name in [
            "ERP_BACKUP_KEEP_RECENT",
            "ERP_BACKUP_KEEP_MONTHS",
            "ERP_BACKUP_TIMEOUT_MINUTES",
        ] {
            for bad in ["0", "abc", "-1", "1.5", "7 days", "99999999999999999999999"] {
                error_with(name, bad);
            }
        }
        // A timeout whose seconds do not fit.
        error_with("ERP_BACKUP_TIMEOUT_MINUTES", "18446744073709551615");
    }

    #[test]
    fn a_bad_offsite_names_the_variable_and_never_echoes_it() {
        for bad in [
            "ftp://SECRETHOST/x",
            "dir:",
            "rclone:SECRETREMOTE",
            "rclone:-SECRETREMOTE:x",
            "rclone::path",
            "rclone:remote:",
            "SECRETREMOTE:path",
        ] {
            let err = error_with("ERP_BACKUP_OFFSITE", bad);
            assert!(!err.contains("SECRET"), "{err}");
        }
    }

    #[test]
    fn a_relative_backup_dir_is_refused_without_echoing_it() {
        for bad in [
            "relative/SECRETDIR",
            "SECRETDIR",
            ".",
            "./SECRETDIR",
            "../SECRETDIR",
        ] {
            let err = error_with("ERP_BACKUP_DIR", bad);
            assert!(err.contains("absolute"), "{bad}: {err}");
            assert!(!err.contains("SECRETDIR"), "{err}");
            assert!(!err.contains(bad), "{err}");
        }
        let r = recipient();
        let (handle, _) = load(&base(&r)).unwrap();
        assert_eq!(config_of(&handle).dir, PathBuf::from("/srv/erp/backups"));
    }

    #[test]
    fn a_relative_offsite_dir_is_refused_without_echoing_it() {
        for bad in [
            "dir:relative/SECRETDIR",
            "dir:SECRETDIR",
            "dir:.",
            "dir:../SECRETDIR",
        ] {
            let err = error_with("ERP_BACKUP_OFFSITE", bad);
            assert!(err.contains("absolute"), "{bad}: {err}");
            assert!(!err.contains("SECRETDIR"), "{err}");
        }
        let r = recipient();
        let mut vars = base(&r);
        vars.push(("ERP_BACKUP_OFFSITE", "dir:/mnt/offsite"));
        let (handle, _) = load(&vars).unwrap();
        assert_eq!(
            config_of(&handle).offsite,
            Some(Offsite::Dir(PathBuf::from("/mnt/offsite")))
        );
        // An rclone path is a path on the remote, not on this machine.
        vars.retain(|(k, _)| *k != "ERP_BACKUP_OFFSITE");
        vars.push(("ERP_BACKUP_OFFSITE", "rclone:mega:erp-backups"));
        load(&vars).unwrap();
    }

    #[test]
    fn a_bad_database_url_names_the_variable_and_never_echoes_it() {
        let r = recipient();
        for url in [
            "postgres://erp:Sup3rS3cret@db.local/erp_prod?options=-csecret",
            "mysql://erp:Sup3rS3cret@db.local/erp_prod",
            "postgres://erp:Sup3rS3cret@db.local:99999/erp_prod",
            "postgres://erp:Sup3rS3cret@db.local/",
            "Sup3rS3cret",
        ] {
            let err = load_url(url, &base(&r)).err().unwrap();
            assert!(err.contains("DATABASE_URL"), "{url}: {err}");
            assert!(!err.contains("Sup3rS3cret"), "{url}: {err}");
            assert!(!err.contains("secret"), "{url}: {err}");
            assert!(!err.contains(url), "{url}: {err}");
            assert!(!err.contains(&r), "{url}: {err}");
        }
    }

    #[test]
    fn a_value_that_is_not_valid_utf8_is_refused() {
        // `std::env::var_os(..).to_string_lossy()` turns invalid bytes into U+FFFD.
        let r = recipient();
        let mut vars = base(&r);
        vars.retain(|(k, _)| *k != "ERP_BACKUP_DIR");
        vars.push(("ERP_BACKUP_DIR", "/srv/\u{FFFD}b"));
        let err = load(&vars).err().unwrap();
        assert!(err.contains("ERP_BACKUP_DIR"), "{err}");
        assert!(err.contains("UTF-8"), "{err}");
    }
}
