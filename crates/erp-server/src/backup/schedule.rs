//! The daily backup: when it is due, the loop that starts it, and the cleanup
//! after an interrupted process.
//!
//! Time comes from the database clock only, as unix seconds, and the slot
//! arithmetic is plain integer math (no calendar crate): the daily time is a
//! second of the local day and the offset a fixed number of seconds east of UTC.

use std::time::Duration;

use sqlx::PgPool;
use tokio::time::MissedTickBehavior;

use super::{BackupHandle, clean, execute_run, start_run, sweep_stale};
use crate::error::ApiError;

const DAY_SECS: i64 = 86_400;

/// How often [`run_scheduler`] looks at the clock.
const TICK_EVERY: Duration = Duration::from_secs(60);

/// A run that failed is tried again once its last attempt is this old, until
/// the next slot starts a new day's attempts.
const RETRY_AFTER_SECS: i64 = 1800;

/// The longest offset from UTC, either way: `±14:00`.
const MAX_OFFSET_SECS: u32 = 14 * 3600;

/// When the daily backup is due: a time of day in a fixed UTC offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schedule {
    /// Seconds after local midnight, below 86,400.
    pub time_of_day_secs: u32,
    /// Seconds east of UTC, within ±14 hours.
    pub utc_offset_secs: i32,
}

impl Default for Schedule {
    /// `02:30` at `+03:00`.
    fn default() -> Self {
        Self {
            time_of_day_secs: 2 * 3600 + 30 * 60,
            utc_offset_secs: 3 * 3600,
        }
    }
}

impl Schedule {
    /// `time` is `HH:MM` (`00:00` to `23:59`), `offset` is `±HH:MM` (`-14:00`
    /// to `+14:00`). Errors never repeat the input.
    pub fn parse(time: &str, offset: &str) -> Result<Schedule, String> {
        Ok(Schedule {
            time_of_day_secs: Self::parse_time(time).map_err(|e| format!("time {e}"))?,
            utc_offset_secs: Self::parse_offset(offset).map_err(|e| format!("UTC offset {e}"))?,
        })
    }

    /// `HH:MM` as seconds after midnight.
    pub fn parse_time(time: &str) -> Result<u32, String> {
        match hh_mm(time) {
            Some((h, m)) if h <= 23 && m <= 59 => Ok(h * 3600 + m * 60),
            _ => Err("must be HH:MM, from 00:00 to 23:59".into()),
        }
    }

    /// `±HH:MM` as seconds east of UTC.
    pub fn parse_offset(offset: &str) -> Result<i32, String> {
        let (sign, rest) = match offset.as_bytes().first() {
            Some(b'+') => (1, &offset[1..]),
            Some(b'-') => (-1, &offset[1..]),
            _ => (0, ""),
        };
        match hh_mm(rest) {
            Some((h, m)) if sign != 0 && m <= 59 && h * 3600 + m * 60 <= MAX_OFFSET_SECS => {
                Ok(sign * i32::try_from(h * 3600 + m * 60).expect("at most 14 hours"))
            }
            _ => Err("must be ±HH:MM, from -14:00 to +14:00".into()),
        }
    }
}

/// `HH:MM` made of exactly five ASCII characters.
fn hh_mm(text: &str) -> Option<(u32, u32)> {
    let [h1, h2, b':', m1, m2] = text.as_bytes() else {
        return None;
    };
    let digit = |c: &u8| c.is_ascii_digit().then(|| u32::from(c - b'0'));
    Some((digit(h1)? * 10 + digit(h2)?, digit(m1)? * 10 + digit(m2)?))
}

/// The most recent occurrence of the daily time that is `<= now_unix`, as unix
/// seconds.
pub fn latest_slot(now_unix: i64, s: &Schedule) -> i64 {
    let offset = i64::from(s.utc_offset_secs);
    let local_now = now_unix + offset;
    let mut local_slot = local_now.div_euclid(DAY_SECS) * DAY_SECS + i64::from(s.time_of_day_secs);
    if local_slot > local_now {
        local_slot -= DAY_SECS;
    }
    local_slot - offset
}

/// Whether the backup of the slot starting at `slot` is due at `now`: no
/// success at or after the slot, and either no attempt at or after it or the
/// last attempt is at least `retry_after` seconds old. All unix seconds.
pub fn is_due(
    now: i64,
    slot: i64,
    last_success: Option<i64>,
    last_attempt: Option<i64>,
    retry_after: i64,
) -> bool {
    if last_success.is_some_and(|t| t >= slot) {
        return false;
    }
    match last_attempt {
        Some(attempt) if attempt >= slot => now - attempt >= retry_after,
        _ => true,
    }
}

/// `(now, newest finished_at of a succeeded run, newest attempt)` as unix
/// seconds, on the database clock. An attempt counts from when it ended (from
/// when it started, if it is still running), so a failure after a long run is
/// not retried at the very next tick. The exception is `interrupted`:
/// `sweep_stale` sets its `finished_at` to the time of the sweep (server start,
/// or after a restore), which says nothing about when the attempt ended and
/// must not delay the catch-up backup.
const CLOCK_SQL: &str = r#"
    SELECT floor(extract(epoch FROM now()))::bigint,
           (SELECT floor(extract(epoch FROM max(finished_at)))::bigint
            FROM backup_runs WHERE status = 'succeeded'),
           (SELECT floor(extract(epoch FROM max(
                       CASE WHEN error = 'interrupted' THEN started_at
                            ELSE coalesce(finished_at, started_at) END)))::bigint
            FROM backup_runs)"#;

/// Starts and runs the scheduled backup when it is due; returns whether a run
/// was made (finished or not recorded: see [`execute_run`]). Backups not
/// configured, or another run still going: `Ok(false)`.
pub async fn tick(
    pool: &PgPool,
    handle: &BackupHandle,
    schedule: &Schedule,
) -> Result<bool, ApiError> {
    if !handle.is_configured() {
        return Ok(false);
    }
    let (now, last_success, last_attempt): (i64, Option<i64>, Option<i64>) =
        sqlx::query_as(CLOCK_SQL).fetch_one(pool).await?;
    let slot = latest_slot(now, schedule);
    if !is_due(now, slot, last_success, last_attempt, RETRY_AFTER_SECS) {
        return Ok(false);
    }
    match start_run(pool, handle, "scheduled", None).await {
        Ok(run_id) => {
            execute_run(pool.clone(), handle.clone(), run_id).await;
            Ok(true)
        }
        Err(ApiError::Conflict(_)) => Ok(false),
        Err(err) => Err(err),
    }
}

/// Calls [`tick`] every minute, forever; every error is logged and the loop
/// goes on.
pub async fn run_scheduler(pool: PgPool, handle: BackupHandle, schedule: Schedule) {
    let mut interval = tokio::time::interval(TICK_EVERY);
    // A run can take hours: do not fire the ticks it swallowed in a burst.
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        let (pool, handle) = (pool.clone(), handle.clone());
        // Its own task, so a panic cannot end the scheduler.
        let task = tokio::spawn(async move { tick(&pool, &handle, &schedule).await });
        match task.await {
            Ok(Ok(true)) => tracing::info!("scheduled backup run finished"),
            Ok(Ok(false)) => {}
            Ok(Err(err)) => tracing::error!(?err, "scheduled backup check failed"),
            Err(_) => tracing::error!("the scheduled backup task stopped unexpectedly"),
        }
    }
}

/// What a server start must do before it takes requests or runs a backup: fail
/// the runs a stopped process left `running`, and remove its temporary backup
/// directories. Failures are logged, not fatal.
pub async fn startup_sweep(pool: &PgPool, handle: &BackupHandle) {
    match sweep_stale(pool).await {
        Ok(0) => {}
        Ok(runs) => tracing::warn!(runs, "backup runs left running were marked interrupted"),
        Err(err) => tracing::error!(
            ?err,
            "failing the backup runs left running did not work; \
             scheduled backups stay blocked until it does at a later start"
        ),
    }
    let Some(settings) = handle.0.clone() else {
        return;
    };
    let dir = settings.config.dir.clone();
    match tokio::task::spawn_blocking(move || erp_backup::sweep_temp(&dir)).await {
        Ok(Ok(0)) => {}
        Ok(Ok(dirs)) => tracing::warn!(dirs, "removed temporary backup directories left behind"),
        Ok(Err(err)) => tracing::error!(
            reason = %clean(&err.to_string(), &settings.config),
            "removing temporary backup directories failed"
        ),
        Err(_) => tracing::error!("removing temporary backup directories stopped unexpectedly"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: i64 = 20_000; // a day number: unix day 20000 is 2024-10-04

    /// Unix seconds of `hh:mm` UTC on day `D + day`.
    fn at(day: i64, hh: i64, mm: i64) -> i64 {
        (D + day) * DAY_SECS + hh * 3600 + mm * 60
    }

    fn sched(time: &str, offset: &str) -> Schedule {
        Schedule::parse(time, offset).unwrap()
    }

    #[test]
    fn default_is_0230_at_plus_0300() {
        assert_eq!(Schedule::default(), sched("02:30", "+03:00"));
    }

    #[test]
    fn parse_accepts_the_valid_forms() {
        let ok = |t, o, secs, off| {
            assert_eq!(
                Schedule::parse(t, o),
                Ok(Schedule {
                    time_of_day_secs: secs,
                    utc_offset_secs: off
                }),
                "{t} {o}"
            );
        };
        ok("02:30", "+03:00", 9000, 10_800);
        ok("00:00", "+00:00", 0, 0);
        ok("00:00", "-00:00", 0, 0);
        ok("23:59", "-12:00", 86_340, -43_200);
        ok("12:00", "+14:00", 43_200, 50_400);
        ok("12:00", "-14:00", 43_200, -50_400);
        ok("09:05", "+05:30", 32_700, 19_800);
    }

    #[test]
    fn parse_rejects_bad_times() {
        for bad in [
            "24:00",
            "2:5",
            "",
            "12:60",
            "02:30:00",
            " 02:30",
            "02:30 ",
            "0230",
            "02-30",
            "ab:cd",
            "+2:30",
            "-1:00",
            "٠٢:٣٠", // Arabic-Indic digits
            "02:3٠",
        ] {
            assert!(Schedule::parse_time(bad).is_err(), "{bad:?}");
            assert!(Schedule::parse(bad, "+03:00").is_err(), "{bad:?}");
        }
    }

    #[test]
    fn parse_rejects_bad_offsets() {
        for bad in [
            "+3:00",
            "+15:00",
            "-15:00",
            "+14:01",
            "+14:30",
            "-14:30",
            "03:00",
            "",
            "+",
            "+03:60",
            "+0300",
            "+03-00",
            "+03:00 ",
            " +03:00",
            "+٠٣:٠٠",
            "Z",
        ] {
            assert!(Schedule::parse_offset(bad).is_err(), "{bad:?}");
            assert!(Schedule::parse("02:30", bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn parse_errors_do_not_repeat_the_input() {
        let err = Schedule::parse("zz:top", "+03:00").unwrap_err();
        assert!(!err.contains("zz"), "{err}");
        let err = Schedule::parse("02:30", "qq:rr").unwrap_err();
        assert!(!err.contains("qq"), "{err}");
    }

    #[test]
    fn slot_of_0230_plus_0300_is_2330_utc() {
        let s = sched("02:30", "+03:00");
        // Just before, at and just after the slot, and across midnight UTC.
        assert_eq!(latest_slot(at(1, 23, 29) + 59, &s), at(0, 23, 30));
        assert_eq!(latest_slot(at(1, 23, 30), &s), at(1, 23, 30));
        assert_eq!(latest_slot(at(1, 23, 30) + 1, &s), at(1, 23, 30));
        assert_eq!(latest_slot(at(2, 0, 0), &s), at(1, 23, 30));
        assert_eq!(latest_slot(at(2, 0, 0) - 1, &s), at(1, 23, 30));
        assert_eq!(latest_slot(at(2, 12, 0), &s), at(1, 23, 30));
        assert_eq!(latest_slot(at(2, 23, 29), &s), at(1, 23, 30));
    }

    #[test]
    fn slots_with_the_extreme_offsets() {
        // +14:00, 00:00 local: 10:00 UTC the day before.
        let plus = sched("00:00", "+14:00");
        assert_eq!(latest_slot(at(1, 9, 59) + 59, &plus), at(0, 10, 0));
        assert_eq!(latest_slot(at(1, 10, 0), &plus), at(1, 10, 0));
        assert_eq!(latest_slot(at(1, 0, 0), &plus), at(0, 10, 0));
        // +14:00, 23:59 local: 09:59 UTC the same day.
        let late = sched("23:59", "+14:00");
        assert_eq!(latest_slot(at(1, 9, 59), &late), at(1, 9, 59));
        assert_eq!(latest_slot(at(1, 9, 58), &late), at(0, 9, 59));
        // -12:00, 23:59 local: 11:59 UTC the next day.
        let minus = sched("23:59", "-12:00");
        assert_eq!(latest_slot(at(2, 11, 58), &minus), at(1, 11, 59));
        assert_eq!(latest_slot(at(2, 11, 59), &minus), at(2, 11, 59));
        // -12:00, 00:00 local: 12:00 UTC the same day.
        let early = sched("00:00", "-12:00");
        assert_eq!(latest_slot(at(1, 11, 59), &early), at(0, 12, 0));
        assert_eq!(latest_slot(at(1, 12, 0), &early), at(1, 12, 0));
        // -14:00 and UTC itself.
        assert_eq!(
            latest_slot(at(1, 0, 0), &sched("12:00", "-14:00")),
            at(0, 2, 0)
        );
        assert_eq!(
            latest_slot(at(1, 5, 0), &sched("06:00", "+00:00")),
            at(0, 6, 0)
        );
    }

    #[test]
    fn slots_before_the_unix_epoch() {
        let s = sched("02:30", "+03:00");
        assert_eq!(latest_slot(0, &s), -1800); // 1969-12-31 23:30 UTC
        assert_eq!(latest_slot(-1, &s), -1800);
        assert_eq!(latest_slot(-1800, &s), -1800);
        assert_eq!(latest_slot(-1801, &s), -1800 - DAY_SECS);
        assert_eq!(latest_slot(-DAY_SECS, &sched("00:00", "+00:00")), -DAY_SECS);
    }

    #[test]
    fn the_slot_is_the_latest_one_at_or_before_now_for_every_offset() {
        let mut offsets: Vec<i32> = (-56..=56).map(|q| q * 900).collect();
        offsets.push(1); // not a multiple of a minute: the math does not care
        let nows = [
            0,
            -1,
            1,
            -DAY_SECS,
            -5_000_000_007,
            1_000_000_000,
            1_700_000_123,
            at(1, 23, 59) + 59,
        ];
        for &off in &offsets {
            for t in [0u32, 1, 9000, 43_200, 86_399] {
                let s = Schedule {
                    time_of_day_secs: t,
                    utc_offset_secs: off,
                };
                for now in nows {
                    let slot = latest_slot(now, &s);
                    assert!(slot <= now, "{s:?} now={now} slot={slot}");
                    assert!(now - slot < DAY_SECS, "{s:?} now={now} slot={slot}");
                    let local = slot + i64::from(off);
                    assert_eq!(
                        local.rem_euclid(DAY_SECS),
                        i64::from(t),
                        "{s:?} now={now} slot={slot}"
                    );
                    // The boundary: the slot itself, and one second before it.
                    assert_eq!(latest_slot(slot, &s), slot);
                    assert_eq!(latest_slot(slot - 1, &s), slot - DAY_SECS);
                }
            }
        }
    }

    #[test]
    fn is_due_table() {
        const RETRY: i64 = 1800;
        let slot = 1_000_000;
        let due = |now: i64, success: Option<i64>, attempt: Option<i64>| {
            is_due(now, slot, success, attempt, RETRY)
        };
        // Never ran.
        assert!(due(slot, None, None));
        assert!(due(slot + 5, None, None));
        // A success at or after the slot.
        assert!(!due(slot + 4000, Some(slot), Some(slot)));
        assert!(!due(slot + 4000, Some(slot + 10), Some(slot + 10)));
        assert!(!due(slot + 99_000, Some(slot + 10), Some(slot + 10)));
        // A failure 10 minutes ago waits; 31 minutes ago (or exactly 30) retries.
        let now = slot + 7200;
        assert!(!due(now, None, Some(now - 600)));
        assert!(!due(now, None, Some(now - 1799)));
        assert!(due(now, None, Some(now - 1800)));
        assert!(due(now, None, Some(now - 31 * 60)));
        // The slot itself is "at or after".
        assert!(!due(slot + 100, None, Some(slot)));
        assert!(due(slot + 1800, None, Some(slot)));
        // A success before the slot and a failed attempt after it long ago.
        assert!(due(slot + 5000, Some(slot - DAY_SECS), Some(slot + 100)));
        // ... and a recent one.
        assert!(!due(slot + 5000, Some(slot - DAY_SECS), Some(slot + 4900)));
        // The server was down across the slot and is started: due at once.
        assert!(due(
            slot + 4 * 3600,
            Some(slot - DAY_SECS - 100),
            Some(slot - DAY_SECS - 100)
        ));
        // A failure before the slot is yesterday's: today's is due at once.
        assert!(due(slot + 1, None, Some(slot - 1)));
        assert!(due(slot + 1, Some(slot - 5000), Some(slot - 1)));
        // A success in the slot after an older failure.
        assert!(!due(slot + 9000, Some(slot + 8000), Some(slot + 8000)));
    }
}
