use crate::error::{BackupError, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

const FORMAT_VERSION: u32 = 1;

/// Describes one backup archive; stored next to it as `erp-<stamp>.manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format_version: u32,
    pub stamp: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub database: String,
    pub pg_dump_version: String,
}

impl Manifest {
    pub fn write(&self, path: &Path) -> Result<()> {
        let json = serde_json::to_vec_pretty(self)
            .map_err(|e| BackupError::Integrity(format!("cannot serialise manifest: {e}")))?;
        std::fs::write(path, json)
            .map_err(|e| BackupError::Io(format!("cannot write {}: {e}", path.display())))
    }

    /// Reads a manifest, rejecting any `format_version` other than 1 and any
    /// `stamp`/`file_name` that is not a valid, matching backup name.
    pub fn read(path: &Path) -> Result<Manifest> {
        let bytes = std::fs::read(path)
            .map_err(|e| BackupError::Io(format!("cannot read {}: {e}", path.display())))?;
        let invalid =
            |e: serde_json::Error| BackupError::Integrity(format!("{}: {e}", path.display()));
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(invalid)?;
        // Check the version before the shape: a newer format may differ entirely.
        match value.get("format_version").and_then(|v| v.as_u64()) {
            Some(v) if v == u64::from(FORMAT_VERSION) => {}
            other => {
                return Err(BackupError::Integrity(format!(
                    "{}: unsupported manifest format_version {}, expected {FORMAT_VERSION}",
                    path.display(),
                    other.map_or_else(|| "(missing)".to_owned(), |v| v.to_string()),
                )));
            }
        }
        let manifest: Manifest = serde_json::from_value(value).map_err(invalid)?;
        // Later steps join `file_name` to a directory, so it must be exactly
        // the archive name of a plausible stamp and nothing else.
        if !is_plausible_stamp(&manifest.stamp)
            || manifest.file_name != archive_name(&manifest.stamp)
        {
            return Err(BackupError::Integrity(format!(
                "{}: stamp {:?} and file_name {:?} are not a valid backup name",
                path.display(),
                manifest.stamp,
                manifest.file_name
            )));
        }
        Ok(manifest)
    }
}

pub fn archive_name(stamp: &str) -> String {
    format!("erp-{stamp}.dump.age")
}

pub fn manifest_name(stamp: &str) -> String {
    format!("erp-{stamp}.manifest.json")
}

/// The stamp of a backup file name, or `None` if `name` is not exactly
/// `erp-<stamp>.dump.age` or `erp-<stamp>.manifest.json` with a plausible
/// `YYYYMMDDTHHMMSSZ` stamp. This is the only gate before a name is listed,
/// pruned or handed to an external tool, so it accepts nothing else.
pub fn parse_stamp(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("erp-")?;
    let stamp = rest
        .strip_suffix(".dump.age")
        .or_else(|| rest.strip_suffix(".manifest.json"))?;
    is_plausible_stamp(stamp).then_some(stamp)
}

fn is_plausible_stamp(stamp: &str) -> bool {
    let b = stamp.as_bytes();
    if b.len() != 16 || b[8] != b'T' || b[15] != b'Z' {
        return false;
    }
    let digits = |range: std::ops::Range<usize>| -> Option<u32> {
        b[range].iter().try_fold(0u32, |acc, &c| {
            c.is_ascii_digit().then(|| acc * 10 + u32::from(c - b'0'))
        })
    };
    let (Some(_year), Some(month), Some(day), Some(hour), Some(minute), Some(second)) = (
        digits(0..4),
        digits(4..6),
        digits(6..8),
        digits(9..11),
        digits(11..13),
        digits(13..15),
    ) else {
        return false;
    };
    (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && hour <= 23
        && minute <= 59
        && second <= 59
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Manifest {
        Manifest {
            format_version: 1,
            stamp: "20261201T023000Z".into(),
            file_name: "erp-20261201T023000Z.dump.age".into(),
            size_bytes: 123_456,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
            database: "erp".into(),
            pg_dump_version: "pg_dump (PostgreSQL) 17.2".into(),
        }
    }

    #[test]
    fn manifest_round_trips_through_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("erp-20261201T023000Z.manifest.json");
        let m = sample();
        m.write(&path).unwrap();
        assert_eq!(Manifest::read(&path).unwrap(), m);
    }

    #[test]
    fn manifest_json_has_the_documented_field_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.json");
        sample().write(&path).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(v["format_version"], 1);
        assert_eq!(v["stamp"], "20261201T023000Z");
        assert_eq!(v["file_name"], "erp-20261201T023000Z.dump.age");
        assert_eq!(v["size_bytes"], 123_456);
        assert_eq!(v["database"], "erp");
        assert!(v["sha256"].is_string() && v["pg_dump_version"].is_string());
    }

    #[test]
    fn manifest_with_another_format_version_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.json");
        let m = Manifest {
            format_version: 2,
            ..sample()
        };
        m.write(&path).unwrap();
        let err = Manifest::read(&path).unwrap_err();
        assert!(matches!(err, BackupError::Integrity(_)), "{err:?}");
        assert!(err.to_string().contains("format_version"), "{err}");
    }

    #[test]
    fn future_manifest_with_unknown_shape_is_rejected_by_version_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.json");
        std::fs::write(&path, br#"{"format_version": 2, "entirely": "different"}"#).unwrap();
        let err = Manifest::read(&path).unwrap_err();
        assert!(matches!(err, BackupError::Integrity(_)), "{err:?}");
        assert!(err.to_string().contains("format_version"), "{err}");
    }

    #[test]
    fn manifest_with_unsafe_or_inconsistent_names_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.json");
        let cases = [
            (
                "file_name ../x",
                Manifest {
                    file_name: "../x".into(),
                    ..sample()
                },
            ),
            (
                "file_name of another stamp",
                Manifest {
                    file_name: archive_name("20261201T033000Z"),
                    ..sample()
                },
            ),
            (
                "implausible stamp",
                Manifest {
                    stamp: "20261301T000000Z".into(),
                    file_name: archive_name("20261301T000000Z"),
                    ..sample()
                },
            ),
            (
                "traversal stamp",
                Manifest {
                    stamp: "../../etc/passwd".into(),
                    file_name: archive_name("../../etc/passwd"),
                    ..sample()
                },
            ),
        ];
        for (what, m) in cases {
            m.write(&path).unwrap();
            let err = Manifest::read(&path).unwrap_err();
            assert!(matches!(err, BackupError::Integrity(_)), "{what}: {err:?}");
        }
    }

    #[test]
    fn malformed_or_missing_manifest_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.json");
        std::fs::write(&bad, b"{ not json").unwrap();
        assert!(matches!(
            Manifest::read(&bad).unwrap_err(),
            BackupError::Integrity(_)
        ));
        let incomplete = dir.path().join("incomplete.json");
        std::fs::write(&incomplete, br#"{"format_version": 1}"#).unwrap();
        assert!(matches!(
            Manifest::read(&incomplete).unwrap_err(),
            BackupError::Integrity(_)
        ));
        assert!(matches!(
            Manifest::read(&dir.path().join("absent.json")).unwrap_err(),
            BackupError::Io(_)
        ));
    }

    #[test]
    fn names_are_built_from_the_stamp() {
        assert_eq!(
            archive_name("20261201T023000Z"),
            "erp-20261201T023000Z.dump.age"
        );
        assert_eq!(
            manifest_name("20261201T023000Z"),
            "erp-20261201T023000Z.manifest.json"
        );
    }

    #[test]
    fn parse_stamp_accepts_both_name_shapes() {
        assert_eq!(
            parse_stamp("erp-20261201T023000Z.dump.age"),
            Some("20261201T023000Z")
        );
        assert_eq!(
            parse_stamp("erp-20261201T023000Z.manifest.json"),
            Some("20261201T023000Z")
        );
        // Boundary values that are still plausible.
        assert_eq!(
            parse_stamp("erp-20260101T000000Z.dump.age"),
            Some("20260101T000000Z")
        );
        assert_eq!(
            parse_stamp("erp-20261231T235959Z.manifest.json"),
            Some("20261231T235959Z")
        );
    }

    #[test]
    fn parse_stamp_round_trips_with_the_builders() {
        let stamp = "20261201T023000Z";
        assert_eq!(parse_stamp(&archive_name(stamp)), Some(stamp));
        assert_eq!(parse_stamp(&manifest_name(stamp)), Some(stamp));
    }

    #[test]
    fn parse_stamp_rejects_everything_else() {
        for bad in [
            "erp-20261301T000000Z.dump.age",          // month 13
            "erp-20260001T000000Z.dump.age",          // month 00
            "erp-20261200T000000Z.dump.age",          // day 00
            "erp-20261232T000000Z.dump.age",          // day 32
            "erp-20261201T240000Z.dump.age",          // hour 24
            "erp-20261201T006000Z.dump.age",          // minute 60
            "erp-20261201T000060Z.manifest.json",     // second 60
            "../erp-20261201T023000Z.dump.age",       // path traversal
            "/erp-20261201T023000Z.dump.age",         // absolute
            "sub/erp-20261201T023000Z.dump.age",      // directory component
            "erp-20261201T023000Z.dump.age.tmp",      // partial upload
            "erp-20261201T023000Z.manifest.json.tmp", // partial upload
            "backup-20261201T023000Z.dump.age",       // other prefix
            "erp-20261201T023000Z.dump",              // other suffix
            "erp-20261201T023000Z.sql.age",           // other suffix
            "erp-20261201t023000Z.dump.age",          // lowercase t
            "erp-20261201T023000z.dump.age",          // lowercase z
            "erp-20261201T023000.dump.age",           // no Z
            "erp-20261201T02300Z.dump.age",           // too short
            "erp-20261201T0230000Z.dump.age",         // too long
            "erp-2026120AT023000Z.dump.age",          // non-digit
            "erp-２０２６1201T023000Z.dump.age",      // non-ASCII digits
            "erp-+0261201T023000Z.dump.age",          // sign character
            "erp-.dump.age",                          // empty stamp
            "",
        ] {
            assert_eq!(parse_stamp(bad), None, "{bad:?}");
        }
    }
}
