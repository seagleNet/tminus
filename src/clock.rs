//! Timekeeping that stays correct across suspend, NTP corrections and DST.
//!
//! * Duration timers count on a monotonic clock that keeps running while the
//!   machine sleeps (`CLOCK_BOOTTIME` on Linux, `CLOCK_MONOTONIC` on macOS), so
//!   "25m" means 25 real minutes.
//! * `--until` timers measure against the wall clock every frame, so they end
//!   at the requested time of day even if the clock is corrected mid-run.

use std::time::{Duration, SystemTime};

use jiff::ZonedDateTime;
use jiff::civil::{Date, DateTime, Time, Weekday};
use jiff::tz::AmbiguousOffset;

/// A point on a monotonic clock that includes time spent suspended.
#[derive(Clone, Copy, Debug)]
pub struct BootInstant(Duration);

impl BootInstant {
    /// Linux: `CLOCK_BOOTTIME`. macOS: `CLOCK_MONOTONIC`, which there (unlike
    /// the clock behind `Instant`) keeps counting while the machine sleeps.
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "ios"))]
    pub fn now() -> Self {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        const CLOCK: libc::clockid_t = libc::CLOCK_BOOTTIME;
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `ts` is a valid, writable timespec and CLOCK a clock this OS has.
        let rc = unsafe { libc::clock_gettime(CLOCK, &raw mut ts) };
        assert_eq!(rc, 0, "clock_gettime failed");
        BootInstant(Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32))
    }

    /// Elsewhere fall back to `Instant` (which may pause during sleep).
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "ios")))]
    pub fn now() -> Self {
        static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        BootInstant(EPOCH.get_or_init(std::time::Instant::now).elapsed())
    }

    pub fn elapsed(self) -> Duration {
        Self::now().0.saturating_sub(self.0)
    }

    /// Time on this clock, which other processes on the machine read the
    /// same way (Linux and macOS), so it can mark a moment for a handover.
    pub fn since_boot(self) -> Duration {
        self.0
    }
}

/// A timer's state as handed from one process to another (`t- ctl attach`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub total: Duration,
    pub elapsed: Duration,
    /// When `elapsed` was read, on the boot clock.
    pub at: Duration,
    pub paused: bool,
    /// An un-paused `--until` timer, which the new process sets up again
    /// from the wall clock instead.
    pub synced: bool,
}

/// A countdown of `total`, measured one of two ways.
pub struct Timer {
    pub total: Duration,
    mode: Mode,
}

enum Mode {
    /// Fixed-length countdown; can be paused.
    Span {
        accumulated: Duration,
        running_since: Option<BootInstant>,
    },
    /// Counting to `started + total` on the wall clock (`--until`).
    Wall { started: SystemTime },
}

impl Timer {
    pub fn new(total: Duration) -> Self {
        Timer {
            total,
            mode: Mode::Span {
                accumulated: Duration::ZERO,
                running_since: Some(BootInstant::now()),
            },
        }
    }

    /// Count down to an absolute wall-clock time.
    pub fn until(target: SystemTime) -> Self {
        let started = SystemTime::now();
        let total = target.duration_since(started).unwrap_or_default();
        Timer {
            total,
            mode: Mode::Wall { started },
        }
    }

    pub fn elapsed(&self) -> Duration {
        match &self.mode {
            Mode::Span {
                accumulated,
                running_since,
            } => *accumulated + running_since.map_or(Duration::ZERO, BootInstant::elapsed),
            // Before `started` only until `follow_step_back` has seen the clock.
            Mode::Wall { started } => SystemTime::now().duration_since(*started).unwrap_or_default(),
        }
    }

    /// If the wall clock was set back to before `started`, count from now
    /// instead, with that much more to go: the target stays the same.
    pub fn follow_step_back(&mut self) {
        if let Mode::Wall { started } = &mut self.mode {
            let now = SystemTime::now();
            if let Ok(back) = started.duration_since(now) {
                self.total += back;
                *started = now;
            }
        }
    }

    /// Pause or resume. Pausing a wall-clock timer turns it into a plain
    /// countdown of whatever was left, since a time of day can't be paused.
    pub fn toggle(&mut self) {
        let elapsed = self.elapsed();
        self.mode = match self.mode {
            Mode::Span {
                running_since: None,
                accumulated,
            } => Mode::Span {
                accumulated,
                running_since: Some(BootInstant::now()),
            },
            Mode::Span {
                running_since: Some(_), ..
            }
            | Mode::Wall { .. } => Mode::Span {
                accumulated: elapsed,
                running_since: None,
            },
        };
    }

    pub fn paused(&self) -> bool {
        matches!(
            self.mode,
            Mode::Span {
                running_since: None,
                ..
            }
        )
    }

    /// True while still tracking the wall clock (an un-paused `--until`).
    pub fn synced(&self) -> bool {
        matches!(self.mode, Mode::Wall { .. })
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            total: self.total,
            elapsed: self.elapsed(),
            at: BootInstant::now().since_boot(),
            paused: self.paused(),
            synced: self.synced(),
        }
    }

    /// Carry on from a snapshot taken by another process: a running timer
    /// also counts the moments since then (the handover itself). A synced
    /// `--until` timer keeps following the wall clock, to the same target.
    pub fn resumed(s: &Snapshot) -> Self {
        let now = BootInstant::now();
        let gap = if s.paused {
            Duration::ZERO
        } else {
            now.since_boot().saturating_sub(s.at)
        };
        let elapsed = s.elapsed.saturating_add(gap);
        let mode = if s.synced {
            let wall = SystemTime::now();
            Mode::Wall {
                started: wall.checked_sub(elapsed).unwrap_or(wall),
            }
        } else {
            Mode::Span {
                accumulated: elapsed,
                running_since: (!s.paused).then_some(now),
            }
        };
        Timer { total: s.total, mode }
    }
}

/// The timer behind `--clock`: a wall-clock countdown to a whole local day a
/// century away (at today's UTC offset). Its seconds then tick over with the
/// time of day, and the marks `--effect-align` ends effects on fall on whole
/// local minutes and hours (a DST change moves them by a whole hour).
pub fn clock_timer() -> Timer {
    const DAY: u64 = 86_400;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let offset = ZonedDateTime::now().offset().seconds();
    let target = ((now / DAY + 36_500) * DAY).saturating_add_signed(-i64::from(offset));
    Timer::until(SystemTime::UNIX_EPOCH + Duration::from_secs(target))
}

/// Parse a `--until` target and return it as an absolute time. Accepts
/// `17:30`, `17:30:15`, `tomorrow 9:00`, `today 18:00`, `fri 17:00`,
/// `friday`, `2026-12-24`, `2026-12-24 18:00` and `2026-12-24T18:00`.
pub fn parse_until(s: &str) -> Result<SystemTime, String> {
    resolve_until(&ZonedDateTime::now(), s).and_then(|at| SystemTime::try_from(at).map_err(|e| e.to_string()))
}

pub fn resolve_until(now: &ZonedDateTime, s: &str) -> Result<ZonedDateTime, String> {
    let bad = || format!("can't understand time {s:?} (try 17:30, tomorrow 9:00, fri 17:00 or 2026-12-24 18:00)");
    let text = s.trim().to_ascii_lowercase();
    // ISO style `2026-12-24T18:00`.
    let text = match text.split_once('t') {
        Some((d, t)) if parse_date(d).is_some() => format!("{d} {t}"),
        _ => text,
    };
    let words: Vec<&str> = text.split_whitespace().collect();
    let (day, time) = match words.as_slice() {
        [one] => match parse_time(one) {
            Some(t) => return next_occurrence(now, t).ok_or_else(bad),
            None => (*one, Time::MIN),
        },
        [day, time] => (*day, parse_time(time).ok_or_else(bad)?),
        _ => return Err(bad()),
    };
    let today = now.date();
    let at = if let Some(date) = parse_date(day) {
        local_at(now, date.to_datetime(time)).ok_or_else(bad)?
    } else if day == "today" || day == "tomorrow" {
        let date = if day == "today" {
            today
        } else {
            today.tomorrow().map_err(|_| bad())?
        };
        local_at(now, date.to_datetime(time)).ok_or_else(bad)?
    } else {
        // A weekday: its next occurrence (today, if that time is still ahead).
        let wd = parse_weekday(day).ok_or_else(bad)?;
        (0..=7)
            .filter_map(|n| today.checked_add(jiff::Span::new().days(n)).ok())
            .filter(|d| d.weekday() == wd)
            .filter_map(|d| local_at(now, d.to_datetime(time)))
            .find(|at| at > now)
            .ok_or_else(bad)?
    };
    if at <= *now {
        return Err(format!("{s:?} is in the past"));
    }
    Ok(at)
}

fn parse_date(s: &str) -> Option<Date> {
    Date::strptime("%Y-%m-%d", s).ok()
}

fn parse_time(s: &str) -> Option<Time> {
    Time::strptime("%H:%M:%S", s)
        .or_else(|_| Time::strptime("%H:%M", s))
        .ok()
}

/// `mon` or `monday`.
fn parse_weekday(s: &str) -> Option<Weekday> {
    use jiff::fmt::strtime::parse;
    parse("%A", s).or_else(|_| parse("%a", s)).ok()?.weekday()
}

/// The instant a clock in `now`'s zone shows `local`. DST edge cases: a time
/// that occurs twice (clocks go back) resolves to the first one still ahead;
/// a time that's skipped (clocks go forward) to the first valid minute after the gap.
fn local_at(now: &ZonedDateTime, local: DateTime) -> Option<ZonedDateTime> {
    let mut local = local;
    // Gaps are at most a few hours.
    for _ in 0..24 * 60 {
        let at = now.time_zone().to_ambiguous_zoned_datetime(local);
        if !matches!(at.offset(), AmbiguousOffset::Gap { .. }) {
            let first = at.clone().earlier().ok()?;
            return if first > *now { Some(first) } else { at.later().ok() };
        }
        local = local.checked_add(jiff::Span::new().minutes(1)).ok()?;
    }
    None
}

/// The first instant after `now` when a clock in `now`'s zone reads `t`.
pub fn next_occurrence(now: &ZonedDateTime, t: Time) -> Option<ZonedDateTime> {
    let today = now.date();
    [today, today.tomorrow().ok()?, today.tomorrow().ok()?.tomorrow().ok()?]
        .into_iter()
        .filter_map(|day| local_at(now, day.to_datetime(t)))
        .find(|at| at > now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::tz::TimeZone;

    /// Europe/Berlin's rule, as a POSIX TZ string so the tests don't depend
    /// on the system's time zone database.
    fn berlin(y: i16, mo: i8, d: i8, h: i8, mi: i8) -> ZonedDateTime {
        let tz = TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        tz.to_ambiguous_zoned_datetime(jiff::civil::date(y, mo, d).at(h, mi, 0, 0))
            .earlier()
            .unwrap()
    }
    fn hm(h: i8, m: i8) -> Time {
        jiff::civil::time(h, m, 0, 0)
    }

    #[test]
    fn later_today_or_tomorrow() {
        let now = berlin(2026, 6, 1, 12, 0);
        assert_eq!(next_occurrence(&now, hm(17, 30)), Some(berlin(2026, 6, 1, 17, 30)));
        assert_eq!(next_occurrence(&now, hm(9, 0)), Some(berlin(2026, 6, 2, 9, 0)));
        // Exactly now means tomorrow, not zero.
        assert_eq!(next_occurrence(&now, hm(12, 0)), Some(berlin(2026, 6, 2, 12, 0)));
    }

    #[test]
    fn spring_forward_gap() {
        // 2026-03-29: Berlin jumps 02:00 -> 03:00, so 02:30 doesn't exist.
        let now = berlin(2026, 3, 28, 22, 0);
        let at = next_occurrence(&now, hm(2, 30)).unwrap();
        assert_eq!(at, berlin(2026, 3, 29, 3, 0));
        // 22:00 -> 03:00 reads as 5h on the wall, but only 4 real hours pass.
        assert_eq!(now.duration_until(&at).as_hours(), 4);
    }

    #[test]
    fn fall_back_ambiguous() {
        // 2026-10-25: Berlin goes 03:00 -> 02:00, so 02:30 happens twice. Take the first.
        let now = berlin(2026, 10, 24, 23, 0);
        let at = next_occurrence(&now, hm(2, 30)).unwrap();
        assert_eq!(at.strftime("%Z").to_string(), "CEST");
        assert_eq!(now.duration_until(&at).as_mins(), 3 * 60 + 30);
        // A target after the change accounts for the extra hour.
        let at = next_occurrence(&now, hm(8, 0)).unwrap();
        assert_eq!(now.duration_until(&at).as_hours(), 10);
    }

    #[test]
    fn a_repeated_time_can_still_be_ahead() {
        // 2026-10-25 in Berlin, the first 02:45 and the second 02:15:
        // the second 02:30 is next.
        let at = |h, m| {
            let tz = TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
            tz.to_ambiguous_zoned_datetime(jiff::civil::date(2026, 10, 25).at(h, m, 0, 0))
        };
        let want = at(2, 30).later().unwrap();
        for now in [at(2, 45).earlier().unwrap(), at(2, 15).later().unwrap()] {
            for s in ["02:30", "today 02:30", "sun 02:30", "2026-10-25 02:30"] {
                assert_eq!(resolve_until(&now, s).as_ref(), Ok(&want), "{s} at {now}");
            }
        }
    }

    #[test]
    fn dates_weekdays_and_relative_days() {
        // Friday 2026-06-05, 12:00.
        let now = berlin(2026, 6, 5, 12, 0);
        let at = |s: &str| resolve_until(&now, s);
        assert_eq!(at("17:30"), Ok(berlin(2026, 6, 5, 17, 30)));
        assert_eq!(at("tomorrow 9:00"), Ok(berlin(2026, 6, 6, 9, 0)));
        assert_eq!(at("today 18:00"), Ok(berlin(2026, 6, 5, 18, 0)));
        assert_eq!(at("fri 17:00"), Ok(berlin(2026, 6, 5, 17, 0))); // later today
        assert_eq!(at("Friday 9:00"), Ok(berlin(2026, 6, 12, 9, 0))); // already passed: next week
        assert_eq!(at("mon"), Ok(berlin(2026, 6, 8, 0, 0)));
        assert_eq!(at("2026-12-24 18:00"), Ok(berlin(2026, 12, 24, 18, 0)));
        assert_eq!(at("2026-12-24T18:00"), Ok(berlin(2026, 12, 24, 18, 0)));
        assert_eq!(at("2026-12-24"), Ok(berlin(2026, 12, 24, 0, 0)));
        assert!(at("today 9:00").unwrap_err().contains("in the past"));
        assert!(at("2020-01-01").unwrap_err().contains("in the past"));
        assert!(at("someday").unwrap_err().contains("can't understand"));
        assert!(at("25:00").is_err());
    }

    #[test]
    fn dates_across_dst() {
        // 2026-03-29 02:30 doesn't exist in Berlin: the first valid minute after.
        let now = berlin(2026, 3, 20, 12, 0);
        assert_eq!(resolve_until(&now, "2026-03-29 02:30"), Ok(berlin(2026, 3, 29, 3, 0)));
    }

    #[test]
    fn resuming_a_wall_timer_keeps_its_target() {
        let t = Timer::until(SystemTime::now() + Duration::from_secs(600));
        let left = |t: &Timer| t.total.saturating_sub(t.elapsed()).as_secs_f32();
        let r = Timer::resumed(&Snapshot {
            elapsed: Duration::from_secs(100),
            ..t.snapshot()
        });
        assert!(r.synced());
        assert!((499.0..=500.0).contains(&left(&r)), "{}", left(&r));
        // Past the target: the overtime carries on too.
        let r = Timer::resumed(&Snapshot {
            elapsed: Duration::from_secs(700),
            ..t.snapshot()
        });
        assert!(r.synced() && r.elapsed() >= Duration::from_secs(700));
    }

    #[test]
    fn a_clock_set_back_before_the_start_keeps_the_target() {
        // Started at what is now an hour from now, with 30m to go: 90m.
        let mut t = Timer {
            total: Duration::from_secs(1800),
            mode: Mode::Wall {
                started: SystemTime::now() + Duration::from_secs(3600),
            },
        };
        t.follow_step_back();
        t.toggle();
        let left = t.total.saturating_sub(t.elapsed()).as_secs_f32();
        assert!((5399.0..=5400.0).contains(&left), "{left}");
    }

    #[test]
    fn pausing_a_wall_timer_keeps_remaining() {
        let mut t = Timer::until(SystemTime::now() + Duration::from_secs(600));
        assert!(t.synced());
        t.toggle();
        assert!(t.paused() && !t.synced());
        let left = t.total.saturating_sub(t.elapsed()).as_secs_f32();
        assert!((599.0..=600.0).contains(&left), "{left}");
    }
}
