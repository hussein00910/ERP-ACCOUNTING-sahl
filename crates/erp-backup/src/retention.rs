//! Which backups to expire: the newest few, plus one per calendar month.

use crate::manifest::{archive_name, manifest_name, parse_stamp};
use std::collections::HashSet;

/// How many backups to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    /// The newest this many archives are kept (at least 1, so the newest
    /// archive is never expired).
    pub keep_recent: usize,
    /// The newest archive of each of this many distinct calendar months
    /// (counting only months that have an archive, newest first) is kept.
    pub keep_months: usize,
}

impl Default for Retention {
    fn default() -> Self {
        Retention {
            keep_recent: 7,
            keep_months: 12,
        }
    }
}

/// The names to delete from `names` (a listing of archives and manifests, in
/// any order) so that only the backups `r` wants are left.
///
/// Only archive names (`erp-<stamp>.dump.age`) are considered; a manifest is
/// returned only as the companion of an expired archive, and a name that is not
/// exactly a backup name is never returned. Kept: the newest `keep_recent`
/// archives (at least one, so the newest archive is never expired) and the
/// newest archive of each of the `keep_months` newest calendar months that
/// have any. The result lists each expired archive followed by its manifest,
/// oldest first.
pub fn select_expired(names: &[String], r: &Retention) -> Vec<String> {
    // Stamps are fixed-width `YYYYMMDDTHHMMSSZ`, so string order is time order.
    let mut stamps: Vec<&str> = names
        .iter()
        .filter(|n| n.ends_with(".dump.age"))
        .filter_map(|n| parse_stamp(n))
        .collect();
    stamps.sort_unstable();
    stamps.dedup();

    let mut kept: HashSet<&str> = HashSet::new();
    kept.extend(stamps.iter().rev().take(r.keep_recent.max(1)));

    // Newest first, the first archive seen in a month is that month's newest.
    let mut months: Vec<&str> = Vec::new();
    for &stamp in stamps.iter().rev() {
        let month = &stamp[..6];
        if months.last() != Some(&month) {
            if months.len() == r.keep_months {
                break;
            }
            months.push(month);
            kept.insert(stamp);
        }
    }

    stamps
        .into_iter()
        .filter(|stamp| !kept.contains(stamp))
        .flat_map(|stamp| [archive_name(stamp), manifest_name(stamp)])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn names<S: AsRef<str>>(stamps: &[S]) -> Vec<String> {
        stamps.iter().map(|s| archive_name(s.as_ref())).collect()
    }

    /// Both file names of every stamp, like a directory listing.
    fn listing<S: AsRef<str>>(stamps: &[S]) -> Vec<String> {
        stamps
            .iter()
            .flat_map(|s| [archive_name(s.as_ref()), manifest_name(s.as_ref())])
            .collect()
    }

    /// 40 archives over 14 months (2025-11 .. 2026-12): the 5th and 20th of
    /// every month, plus the 8th..=19th of December 2026.
    fn forty() -> Vec<String> {
        let mut all: Vec<String> = Vec::new();
        for (y, m) in (2025..=2026).flat_map(|y| (1..=12).map(move |m| (y, m))) {
            if (y, m) < (2025, 11) {
                continue;
            }
            for d in [5, 20] {
                all.push(format!("{y}{m:02}{d:02}T023000Z"));
            }
        }
        for d in 8..=19 {
            all.push(format!("202612{d:02}T023000Z"));
        }
        all.sort();
        all
    }

    #[test]
    fn default_is_7_recent_and_12_months() {
        assert_eq!(
            Retention::default(),
            Retention {
                keep_recent: 7,
                keep_months: 12
            }
        );
    }

    #[test]
    fn forty_archives_over_fourteen_months_keep_7_newest_plus_one_per_month() {
        let stamps = forty();
        assert_eq!(stamps.len(), 40);
        let input = listing(&stamps);
        let expired = select_expired(&input, &Retention::default());

        // The kept set, spelled out: the 7 newest (14th..=20th December) and
        // the newest archive of each of the 12 newest months (the 20th of
        // 2026-01 .. 2026-12; 2025-11 and 2025-12 fall off).
        let expected_kept: BTreeSet<String> = [
            "20260120T023000Z",
            "20260220T023000Z",
            "20260320T023000Z",
            "20260420T023000Z",
            "20260520T023000Z",
            "20260620T023000Z",
            "20260720T023000Z",
            "20260820T023000Z",
            "20260920T023000Z",
            "20261020T023000Z",
            "20261120T023000Z",
            "20261214T023000Z",
            "20261215T023000Z",
            "20261216T023000Z",
            "20261217T023000Z",
            "20261218T023000Z",
            "20261219T023000Z",
            "20261220T023000Z",
        ]
        .iter()
        .map(|s| archive_name(s))
        .collect();
        assert_eq!(expected_kept.len(), 18);

        let expired_archives: BTreeSet<String> = expired
            .iter()
            .filter(|n| n.ends_with(".dump.age"))
            .cloned()
            .collect();
        let all_archives: BTreeSet<String> = names(&stamps).into_iter().collect();
        let kept: BTreeSet<String> = all_archives
            .difference(&expired_archives)
            .cloned()
            .collect();
        assert_eq!(kept, expected_kept);
        assert_eq!(expired_archives.len(), 22);

        // Every expired archive comes with its manifest, nothing else does.
        assert_eq!(expired.len(), 44);
        for a in &expired_archives {
            let stamp = parse_stamp(a).unwrap();
            assert!(expired.contains(&manifest_name(stamp)), "{a}");
        }
        for k in &expected_kept {
            let stamp = parse_stamp(k).unwrap();
            assert!(!expired.contains(&manifest_name(stamp)), "{k}");
        }
    }

    #[test]
    fn result_is_ascending_by_stamp_archive_before_manifest() {
        let stamps = forty();
        let expired = select_expired(&listing(&stamps), &Retention::default());
        let keys: Vec<(String, bool)> = expired
            .iter()
            .map(|n| {
                (
                    parse_stamp(n).unwrap().to_owned(),
                    n.ends_with(".manifest.json"),
                )
            })
            .collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted);
        assert_eq!(expired[0], archive_name("20251105T023000Z"));
        assert_eq!(expired[1], manifest_name("20251105T023000Z"));
    }

    #[test]
    fn input_order_does_not_matter() {
        let stamps = forty();
        let input = listing(&stamps);
        let expected = select_expired(&input, &Retention::default());

        let mut reversed = input.clone();
        reversed.reverse();
        assert_eq!(select_expired(&reversed, &Retention::default()), expected);

        // A deterministic shuffle (multiplicative stride coprime to the length).
        let n = input.len();
        // 80 names and 37 is prime and does not divide 80: a permutation.
        let stride = 37;
        assert_eq!(n, 80);
        let shuffled: Vec<String> = (0..n).map(|i| input[(i * stride) % n].clone()).collect();
        assert_ne!(shuffled, input);
        assert_eq!(select_expired(&shuffled, &Retention::default()), expected);

        // Duplicates change nothing.
        let mut doubled = input.clone();
        doubled.extend(input);
        assert_eq!(select_expired(&doubled, &Retention::default()), expected);
    }

    #[test]
    fn unrecognised_names_and_partial_uploads_are_never_returned() {
        let mut input = listing(&["20261201T023000Z", "20261202T023000Z"]);
        input.extend(
            [
                "notes.txt",
                "erp-20261201T023000Z.dump.age.tmp",
                "erp-20261201T023000Z.manifest.json.tmp",
                ".erp-20261201T023000Z.dump.age.part",
                "../erp-20260101T000000Z.dump.age",
                "erp-20269999T000000Z.dump.age",
                "",
            ]
            .map(String::from),
        );
        let r = Retention {
            keep_recent: 1,
            keep_months: 0,
        };
        let expired = select_expired(&input, &r);
        assert_eq!(
            expired,
            vec![
                archive_name("20261201T023000Z"),
                manifest_name("20261201T023000Z")
            ]
        );
    }

    #[test]
    fn manifests_alone_never_cause_an_expiry() {
        let input: Vec<String> = ["20250101T000000Z", "20260101T000000Z"]
            .iter()
            .map(|s| manifest_name(s))
            .collect();
        let r = Retention {
            keep_recent: 1,
            keep_months: 0,
        };
        assert!(select_expired(&input, &r).is_empty());
    }

    #[test]
    fn a_single_archive_is_never_expired() {
        let one = listing(&["20261201T023000Z"]);
        for (keep_recent, keep_months) in [(0, 0), (1, 0), (0, 1), (7, 12)] {
            let r = Retention {
                keep_recent,
                keep_months,
            };
            assert!(select_expired(&one, &r).is_empty(), "{r:?}");
        }
        assert!(select_expired(&[], &Retention::default()).is_empty());
    }

    #[test]
    fn keep_recent_zero_keeps_one() {
        let input = listing(&["20261201T023000Z", "20261202T023000Z", "20261203T023000Z"]);
        let r = Retention {
            keep_recent: 0,
            keep_months: 0,
        };
        let expired = select_expired(&input, &r);
        assert_eq!(
            expired,
            vec![
                archive_name("20261201T023000Z"),
                manifest_name("20261201T023000Z"),
                archive_name("20261202T023000Z"),
                manifest_name("20261202T023000Z"),
            ]
        );
    }

    #[test]
    fn fewer_months_than_keep_months_keeps_the_newest_of_each() {
        // Two months only, keep_months is 12: both months keep their newest.
        let input = names(&[
            "20261001T000000Z",
            "20261015T000000Z",
            "20261101T000000Z",
            "20261110T000000Z",
            "20261120T000000Z",
        ]);
        let r = Retention {
            keep_recent: 1,
            keep_months: 12,
        };
        let expired = select_expired(&input, &r);
        assert_eq!(
            expired,
            vec![
                archive_name("20261001T000000Z"),
                manifest_name("20261001T000000Z"),
                archive_name("20261101T000000Z"),
                manifest_name("20261101T000000Z"),
                archive_name("20261110T000000Z"),
                manifest_name("20261110T000000Z"),
            ]
        );
    }

    #[test]
    fn months_are_calendar_months_present_in_the_data_not_a_date_range() {
        // A gap year: the "newest 2 months" are the two newest that have data.
        let input = names(&[
            "20240301T000000Z",
            "20240302T000000Z",
            "20250601T000000Z",
            "20250602T000000Z",
            "20261101T000000Z",
            "20261102T000000Z",
        ]);
        let r = Retention {
            keep_recent: 1,
            keep_months: 2,
        };
        let expired: BTreeSet<String> = select_expired(&input, &r).into_iter().collect();
        let expected: BTreeSet<String> = [
            "20240301T000000Z",
            "20240302T000000Z",
            "20250601T000000Z",
            "20261101T000000Z",
        ]
        .iter()
        .flat_map(|s| [archive_name(s), manifest_name(s)])
        .collect();
        assert_eq!(expired, expected);
    }

    #[test]
    fn same_month_of_different_years_are_different_months() {
        let input = names(&["20250610T000000Z", "20260610T000000Z", "20260611T000000Z"]);
        let r = Retention {
            keep_recent: 1,
            keep_months: 2,
        };
        // Newest 2 months: 202606 and 202506 -> keep 20260611 and 20250610.
        assert_eq!(
            select_expired(&input, &r),
            vec![
                archive_name("20260610T000000Z"),
                manifest_name("20260610T000000Z")
            ]
        );
    }

    #[test]
    fn keep_months_zero_keeps_only_the_recent_ones() {
        let input = names(&["20260101T000000Z", "20260201T000000Z", "20260301T000000Z"]);
        let r = Retention {
            keep_recent: 2,
            keep_months: 0,
        };
        assert_eq!(
            select_expired(&input, &r),
            vec![
                archive_name("20260101T000000Z"),
                manifest_name("20260101T000000Z")
            ]
        );
    }
}
