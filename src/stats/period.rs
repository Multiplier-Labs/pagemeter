// SPDX-License-Identifier: MIT OR Apache-2.0

//! Periods, comparison periods and time buckets (SPEC §7.2, §8.2, §8.3).
//!
//! Every date and boundary is interpreted in the **site's time zone**. A
//! day runs from one local midnight to the next, converted to UTC with the
//! time zone database, so days on which daylight saving time starts or ends
//! have 23 or 25 hours (23.5 or 24.5 in `Australia/Lord_Howe`), and nothing
//! is double-counted or lost.
//!
//! A local midnight that doesn't exist (a few zones move their clocks at
//! 00:00) resolves to the first instant after the gap. This is the
//! "compatible" disambiguation of RFC 5545 and Temporal: a time inside a gap
//! is read with the offset in force before the gap. A midnight that occurs
//! twice resolves to the earlier one.
//!
//! All instants are Unix seconds (UTC). Ranges are half-open: `start` is
//! included, `end` and `bucket_end` are excluded.

use std::fmt;
use std::str::FromStr;

use jiff::civil::{Date, Time};
use jiff::tz::{Offset, TimeZone};
use jiff::{Span, Timestamp};

/// The most buckets one time series may have.
pub const MAX_BUCKETS: usize = 10_000;
/// The longest custom period, in years.
pub const MAX_CUSTOM_YEARS: i64 = 10;

/// An error in a period, comparison or granularity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeriodError(pub String);

impl fmt::Display for PeriodError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PeriodError {}

fn err(msg: impl Into<String>) -> PeriodError {
    PeriodError(msg.into())
}

fn jiff_err(e: jiff::Error) -> PeriodError {
    PeriodError(format!("date out of range: {e}"))
}

/// A reporting period (§8.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeriodSpec {
    /// Today so far.
    Today,
    /// Yesterday.
    Yesterday,
    /// The N days ending today, today included (so in progress): `7d`,
    /// `28d`, `30d` and `90d` are accepted from text.
    Days(u32),
    /// The 1st of this month through today (`mtd`).
    MonthToDate,
    /// The previous calendar month (`last_month`).
    LastMonth,
    /// January 1st through today (`ytd`).
    YearToDate,
    /// The 12 months ending today: from today minus 12 months plus one day,
    /// through today (`12mo`).
    TwelveMonths,
    /// From the first day with data (or today, without data) through today.
    All,
    /// From `start` through `end`, both inclusive.
    Custom { start: Date, end: Date },
}

impl PeriodSpec {
    /// A custom period from two `YYYY-MM-DD` dates (inclusive). `end` must
    /// not be before `start`, and the period may span at most 10 years.
    pub fn custom(start: &str, end: &str) -> Result<PeriodSpec, PeriodError> {
        let parse = |s: &str| -> Result<Date, PeriodError> {
            let s = s.trim();
            if s.len() != 10 {
                return Err(err(format!("invalid date {s:?}; expected YYYY-MM-DD")));
            }
            s.parse::<Date>()
                .map_err(|_| err(format!("invalid date {s:?}; expected YYYY-MM-DD")))
        };
        let (start, end) = (parse(start)?, parse(end)?);
        if end < start {
            return Err(err("the end date is before the start date"));
        }
        let limit = start
            .checked_add(Span::new().years(MAX_CUSTOM_YEARS))
            .map_err(jiff_err)?;
        if end >= limit {
            return Err(err(format!(
                "a custom period may span at most {MAX_CUSTOM_YEARS} years"
            )));
        }
        Ok(PeriodSpec::Custom { start, end })
    }
}

impl FromStr for PeriodSpec {
    type Err = PeriodError;

    /// Accepts `today`, `yesterday`, `7d`, `28d`, `30d`, `90d`, `mtd`,
    /// `last_month`, `ytd`, `12mo`, `all`, and `YYYY-MM-DD..YYYY-MM-DD` for a
    /// custom period (the form [`fmt::Display`] produces).
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.trim() {
            "today" => PeriodSpec::Today,
            "yesterday" => PeriodSpec::Yesterday,
            "7d" => PeriodSpec::Days(7),
            "28d" => PeriodSpec::Days(28),
            "30d" => PeriodSpec::Days(30),
            "90d" => PeriodSpec::Days(90),
            "mtd" => PeriodSpec::MonthToDate,
            "last_month" => PeriodSpec::LastMonth,
            "ytd" => PeriodSpec::YearToDate,
            "12mo" => PeriodSpec::TwelveMonths,
            "all" => PeriodSpec::All,
            other => match other.split_once("..") {
                Some((a, b)) => PeriodSpec::custom(a, b)?,
                None => {
                    return Err(err(format!(
                        "unknown period {other:?}; expected today, yesterday, 7d, 28d, 30d, 90d, \
                         mtd, last_month, ytd, 12mo, all or a start and end date"
                    )));
                }
            },
        })
    }
}

impl fmt::Display for PeriodSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PeriodSpec::Today => f.write_str("today"),
            PeriodSpec::Yesterday => f.write_str("yesterday"),
            PeriodSpec::Days(n) => write!(f, "{n}d"),
            PeriodSpec::MonthToDate => f.write_str("mtd"),
            PeriodSpec::LastMonth => f.write_str("last_month"),
            PeriodSpec::YearToDate => f.write_str("ytd"),
            PeriodSpec::TwelveMonths => f.write_str("12mo"),
            PeriodSpec::All => f.write_str("all"),
            PeriodSpec::Custom { start, end } => write!(f, "{start}..{end}"),
        }
    }
}

/// Which period a period is compared with (§8.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompareMode {
    /// The immediately preceding period of the same length in days. Two
    /// exceptions: `last_month` compares with the month before it, and
    /// `ytd` with the same span last year. `all` has no previous period.
    #[default]
    Previous,
    /// The same dates one year earlier (February 29th becomes the 28th).
    Year,
    /// No comparison.
    None,
}

impl FromStr for CompareMode {
    type Err = PeriodError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "previous" => Ok(CompareMode::Previous),
            "year" => Ok(CompareMode::Year),
            "none" => Ok(CompareMode::None),
            other => Err(err(format!(
                "unknown comparison {other:?}; expected previous, year or none"
            ))),
        }
    }
}

impl CompareMode {
    pub fn as_str(self) -> &'static str {
        match self {
            CompareMode::Previous => "previous",
            CompareMode::Year => "year",
            CompareMode::None => "none",
        }
    }
}

/// A resolved period: whole local days from `start_date` to `end_date`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    /// Local midnight at the start of `start_date`.
    pub start: i64,
    /// Data cutoff (exclusive): `bucket_end`, or just after "now" for a
    /// period still in progress. Never before `start`.
    pub end: i64,
    /// Local midnight after `end_date` (exclusive); time series cover
    /// `[start, bucket_end)`.
    pub bucket_end: i64,
    pub start_date: Date,
    pub end_date: Date,
}

impl Range {
    /// Build the range for whole local days `start_date..=end_date`, with the
    /// data cutoff at `cutoff` (clamped into `[start, bucket_end]`).
    pub fn for_dates(
        start_date: Date,
        end_date: Date,
        tz: &TimeZone,
        cutoff: i64,
    ) -> Result<Range, PeriodError> {
        if end_date < start_date {
            return Err(err("the end date is before the start date"));
        }
        let start = local_midnight(start_date, tz)?;
        let bucket_end = local_midnight(end_date.tomorrow().map_err(jiff_err)?, tz)?;
        Ok(Range {
            start,
            end: cutoff.clamp(start, bucket_end),
            bucket_end,
            start_date,
            end_date,
        })
    }

    /// The number of calendar days in the range.
    pub fn days(&self) -> i64 {
        day_number(self.end_date) - day_number(self.start_date) + 1
    }

    /// Whether the period is still in progress (data cut off before its end).
    pub fn in_progress(&self) -> bool {
        self.end < self.bucket_end
    }
}

/// A period and its comparison period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resolved {
    pub current: Range,
    pub compare: Option<Range>,
}

/// The local midnight starting `date`, as Unix seconds.
pub fn local_midnight(date: Date, tz: &TimeZone) -> Result<i64, PeriodError> {
    local_instant(date.to_datetime(Time::midnight()), tz)
}

fn local_instant(dt: jiff::civil::DateTime, tz: &TimeZone) -> Result<i64, PeriodError> {
    // `compatible` picks the earlier instant for a repeated time and the
    // instant after the gap for a skipped one.
    tz.to_ambiguous_timestamp(dt)
        .compatible()
        .map(|t| t.as_second())
        .map_err(jiff_err)
}

/// The local date at Unix second `ts`.
pub fn local_date(ts: i64, tz: &TimeZone) -> Result<Date, PeriodError> {
    let t = Timestamp::from_second(ts).map_err(jiff_err)?;
    Ok(tz.to_datetime(t).date())
}

/// Days since 1970-01-01 (for date arithmetic only).
fn day_number(d: Date) -> i64 {
    Offset::UTC
        .to_timestamp(d.to_datetime(Time::midnight()))
        .map(|t| t.as_second().div_euclid(86_400))
        .unwrap_or(0)
}

fn add_days(d: Date, n: i64) -> Result<Date, PeriodError> {
    d.checked_add(Span::new().days(n)).map_err(jiff_err)
}

/// One year earlier; February 29th becomes February 28th.
fn year_earlier(d: Date) -> Result<Date, PeriodError> {
    d.checked_sub(Span::new().years(1)).map_err(jiff_err)
}

/// Resolve `spec` and its comparison at instant `now` in time zone `tz`.
/// `first_data` is the first local date with data, used by `all`.
///
/// For a current period in progress, the comparison is cut off after the
/// same elapsed time: "today so far" is compared with yesterday up to the
/// same time of day (the same number of seconds after midnight, which on a
/// DST change day differs from the wall-clock time by the shift).
pub fn resolve(
    spec: &PeriodSpec,
    compare: CompareMode,
    tz: &TimeZone,
    now: Timestamp,
    first_data: Option<Date>,
) -> Result<Resolved, PeriodError> {
    let today = tz.to_datetime(now).date();
    let cutoff = now.as_second() + 1;
    let (start_date, end_date) = match *spec {
        PeriodSpec::Today => (today, today),
        PeriodSpec::Yesterday => {
            let y = today.yesterday().map_err(jiff_err)?;
            (y, y)
        }
        PeriodSpec::Days(n) => {
            if n == 0 || i64::from(n) > MAX_CUSTOM_YEARS * 366 {
                return Err(err(format!("invalid number of days {n}")));
            }
            (add_days(today, -(i64::from(n) - 1))?, today)
        }
        PeriodSpec::MonthToDate => (today.first_of_month(), today),
        PeriodSpec::LastMonth => {
            let last = today.first_of_month().yesterday().map_err(jiff_err)?;
            (last.first_of_month(), last)
        }
        PeriodSpec::YearToDate => (today.first_of_year(), today),
        PeriodSpec::TwelveMonths => {
            let start = today
                .checked_sub(Span::new().months(12))
                .map_err(jiff_err)?
                .tomorrow()
                .map_err(jiff_err)?;
            (start, today)
        }
        PeriodSpec::All => (first_data.map_or(today, |d| d.min(today)), today),
        PeriodSpec::Custom { start, end } => (start, end),
    };
    let current = Range::for_dates(start_date, end_date, tz, cutoff)?;

    let compare_dates = match (compare, spec) {
        (CompareMode::None, _) => None,
        (CompareMode::Previous, PeriodSpec::All) => None,
        (CompareMode::Previous, PeriodSpec::LastMonth) => {
            let last = start_date.yesterday().map_err(jiff_err)?;
            Some((last.first_of_month(), last))
        }
        (CompareMode::Previous, PeriodSpec::YearToDate) | (CompareMode::Year, _) => {
            Some((year_earlier(start_date)?, year_earlier(end_date)?))
        }
        (CompareMode::Previous, _) => {
            let end = start_date.yesterday().map_err(jiff_err)?;
            Some((add_days(end, -(current.days() - 1))?, end))
        }
    };
    let compare = match compare_dates {
        None => None,
        Some((s, e)) => {
            let mut r = Range::for_dates(s, e, tz, i64::MAX)?;
            if current.in_progress() {
                r.end = (r.start + (current.end - current.start)).min(r.bucket_end);
            }
            Some(r)
        }
    };
    Ok(Resolved { current, compare })
}

/// Time-series granularity (§8.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Granularity {
    /// Only for ranges of at most one day (the live view).
    Minute,
    Hour,
    Day,
    /// ISO weeks, starting on Monday.
    Week,
    Month,
}

impl Granularity {
    pub fn as_str(self) -> &'static str {
        match self {
            Granularity::Minute => "minute",
            Granularity::Hour => "hour",
            Granularity::Day => "day",
            Granularity::Week => "week",
            Granularity::Month => "month",
        }
    }
}

impl FromStr for Granularity {
    type Err = PeriodError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "minute" => Ok(Granularity::Minute),
            "hour" => Ok(Granularity::Hour),
            "day" => Ok(Granularity::Day),
            "week" => Ok(Granularity::Week),
            "month" => Ok(Granularity::Month),
            other => Err(err(format!(
                "unknown granularity {other:?}; expected minute, hour, day, week or month"
            ))),
        }
    }
}

impl fmt::Display for Granularity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The default granularity for a range: one day → hour; up to 90 days →
/// day; up to 180 days → week; longer → month.
pub fn default_granularity(r: &Range) -> Granularity {
    match r.days() {
        ..=1 => Granularity::Hour,
        2..=90 => Granularity::Day,
        91..=180 => Granularity::Week,
        _ => Granularity::Month,
    }
}

/// One time-series bucket, `[start, end)` in Unix seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bucket {
    pub start: i64,
    pub end: i64,
    /// Minute and hour buckets: the local start time with its UTC offset,
    /// e.g. `2026-03-29T04:00:00+03:00`. Day, week and month buckets: the
    /// local date of the bucket's first day, e.g. `2026-03-29`.
    pub label: String,
}

/// The buckets of `r` at granularity `g`, exactly tiling
/// `[r.start, r.bucket_end)` with no gaps or overlaps.
///
/// - **Minute**: one bucket per UTC minute; ranges of one day at most.
/// - **Hour**: one bucket per local hour that exists, starting at local
///   `:00`. When clocks go back, the repeated hour yields two buckets with
///   the same wall-clock time and different offsets in their labels; when
///   clocks go forward, the skipped hour has no bucket. Where a zone shifts
///   by 30 minutes (`Australia/Lord_Howe`), the hour containing the shift
///   is 90 minutes long, so buckets still start at local `:00`.
/// - **Day**: local midnight to local midnight (23 to 25 hours).
/// - **Week**: ISO weeks (Monday to Sunday); the first and last weeks are
///   clipped to the range, and labelled with their first day in it.
/// - **Month**: calendar months, clipped to the range likewise.
///
/// Fails if there would be more than [`MAX_BUCKETS`] buckets.
pub fn buckets(r: &Range, g: Granularity, tz: &TimeZone) -> Result<Vec<Bucket>, PeriodError> {
    if r.bucket_end <= r.start {
        return Ok(Vec::new());
    }
    let too_many = || {
        err(format!(
            "too many buckets (more than {MAX_BUCKETS}); use a coarser granularity"
        ))
    };
    // Bucket start instants, beginning with `r.start`.
    let mut starts: Vec<i64> = vec![r.start];
    match g {
        Granularity::Minute => {
            if r.days() > 1 {
                return Err(err(
                    "minute granularity is only available for one day or less",
                ));
            }
            let mut t = r.start - r.start.rem_euclid(60) + 60;
            while t < r.bucket_end {
                starts.push(t);
                t += 60;
            }
        }
        Granularity::Hour => {
            if r.days() * 25 > (MAX_BUCKETS as i64) * 2 {
                return Err(too_many());
            }
            // Every local :00 coincides with a UTC quarter-hour for all
            // offsets in use today (multiples of 15 minutes). Historical
            // offsets that aren't simply give longer buckets.
            let mut t = r.start - r.start.rem_euclid(900) + 900;
            while t < r.bucket_end {
                let local = tz.to_datetime(Timestamp::from_second(t).map_err(jiff_err)?);
                if local.minute() == 0 && local.second() == 0 {
                    starts.push(t);
                    if starts.len() > MAX_BUCKETS {
                        return Err(too_many());
                    }
                }
                t += 900;
            }
        }
        Granularity::Day | Granularity::Week | Granularity::Month => {
            let mut d = r.start_date;
            loop {
                d = match g {
                    Granularity::Day => d.tomorrow().map_err(jiff_err)?,
                    Granularity::Week => {
                        let to_monday = 7 - i64::from(d.weekday().to_monday_zero_offset());
                        add_days(d, to_monday)?
                    }
                    _ => d
                        .first_of_month()
                        .checked_add(Span::new().months(1))
                        .map_err(jiff_err)?,
                };
                if d > r.end_date {
                    break;
                }
                starts.push(local_midnight(d, tz)?);
                if starts.len() > MAX_BUCKETS {
                    return Err(too_many());
                }
            }
        }
    }
    if starts.len() > MAX_BUCKETS {
        return Err(too_many());
    }
    let mut out = Vec::with_capacity(starts.len());
    for (i, &start) in starts.iter().enumerate() {
        let end = starts.get(i + 1).copied().unwrap_or(r.bucket_end);
        let label = match g {
            Granularity::Minute | Granularity::Hour => {
                let z = Timestamp::from_second(start)
                    .map_err(jiff_err)?
                    .to_zoned_datetime(tz.clone());
                z.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string()
            }
            _ => local_date(start, tz)?.to_string(),
        };
        out.push(Bucket { start, end, label });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    fn tz(name: &str) -> TimeZone {
        TimeZone::get(name).unwrap()
    }

    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn ts(s: &str) -> i64 {
        at(s).as_second()
    }

    fn d(s: &str) -> Date {
        s.parse().unwrap()
    }

    fn resolve_at(spec: &str, cmp: CompareMode, zone: &str, now: &str) -> Resolved {
        resolve(&spec.parse().unwrap(), cmp, &tz(zone), at(now), None).unwrap()
    }

    fn dates(r: &Range) -> (String, String) {
        (r.start_date.to_string(), r.end_date.to_string())
    }

    fn assert_tiles(r: &Range, b: &[Bucket]) {
        assert!(!b.is_empty());
        assert_eq!(b[0].start, r.start);
        assert_eq!(b.last().unwrap().end, r.bucket_end);
        for w in b.windows(2) {
            assert_eq!(w[0].end, w[1].start, "gap or overlap at {}", w[1].label);
        }
        for x in b {
            assert!(x.start < x.end, "empty bucket {}", x.label);
        }
    }

    #[test]
    fn parse_and_display_round_trip() {
        for s in [
            "today",
            "yesterday",
            "7d",
            "28d",
            "30d",
            "90d",
            "mtd",
            "last_month",
            "ytd",
            "12mo",
            "all",
            "2026-01-01..2026-01-31",
        ] {
            let p: PeriodSpec = s.parse().unwrap();
            assert_eq!(p.to_string(), s);
        }
        assert!("8d".parse::<PeriodSpec>().is_err());
        assert!("week".parse::<PeriodSpec>().is_err());
        for s in ["previous", "year", "none"] {
            assert_eq!(s.parse::<CompareMode>().unwrap().as_str(), s);
        }
        assert!("last".parse::<CompareMode>().is_err());
        for s in ["minute", "hour", "day", "week", "month"] {
            assert_eq!(s.parse::<Granularity>().unwrap().to_string(), s);
        }
        assert!("year".parse::<Granularity>().is_err());
    }

    #[test]
    fn custom_validation() {
        assert_eq!(
            PeriodSpec::custom("2026-01-01", "2026-01-01").unwrap(),
            PeriodSpec::Custom {
                start: date(2026, 1, 1),
                end: date(2026, 1, 1)
            }
        );
        assert!(PeriodSpec::custom("2026-01-02", "2026-01-01").is_err());
        assert!(PeriodSpec::custom("2026-1-1", "2026-01-02").is_err());
        assert!(PeriodSpec::custom("2026-02-30", "2026-03-01").is_err());
        assert!(PeriodSpec::custom("nope", "2026-03-01").is_err());
        assert!(PeriodSpec::custom("2016-01-01", "2025-12-31").is_ok());
        assert!(PeriodSpec::custom("2016-01-01", "2026-01-01").is_err());
    }

    #[test]
    fn simple_periods_in_tallinn() {
        let now = "2026-11-29T10:00:00Z"; // 12:00 local (EET, +02:00)
        let p = CompareMode::Previous;
        let r = resolve_at("today", p, "Europe/Tallinn", now);
        assert_eq!(r.current.start, ts("2026-11-28T22:00:00Z"));
        assert_eq!(r.current.bucket_end, ts("2026-11-29T22:00:00Z"));
        assert_eq!(r.current.end, ts(now) + 1);
        assert!(r.current.in_progress());
        assert_eq!(
            dates(&resolve_at("yesterday", p, "Europe/Tallinn", now).current),
            ("2026-11-28".into(), "2026-11-28".into())
        );
        assert_eq!(
            dates(&resolve_at("7d", p, "Europe/Tallinn", now).current),
            ("2026-11-23".into(), "2026-11-29".into())
        );
        assert_eq!(
            dates(&resolve_at("30d", p, "Europe/Tallinn", now).current),
            ("2026-10-31".into(), "2026-11-29".into())
        );
        assert_eq!(
            dates(&resolve_at("mtd", p, "Europe/Tallinn", now).current),
            ("2026-11-01".into(), "2026-11-29".into())
        );
        assert_eq!(
            dates(&resolve_at("ytd", p, "Europe/Tallinn", now).current),
            ("2026-01-01".into(), "2026-11-29".into())
        );
        let lm = resolve_at("last_month", p, "Europe/Tallinn", now);
        assert_eq!(
            dates(&lm.current),
            ("2026-10-01".into(), "2026-10-31".into())
        );
        assert!(!lm.current.in_progress());
        assert_eq!(lm.current.end, lm.current.bucket_end);
        // October 2026 has the fall-back day: 31 days plus one hour.
        assert_eq!(lm.current.bucket_end - lm.current.start, 31 * 86_400 + 3600);
        assert_eq!(
            dates(&lm.compare.unwrap()),
            ("2026-09-01".into(), "2026-09-30".into())
        );
    }

    #[test]
    fn today_is_local_not_utc() {
        // 23:30 UTC on the 28th is already the 29th in Tallinn.
        let r = resolve_at(
            "today",
            CompareMode::None,
            "Europe/Tallinn",
            "2026-11-28T23:30:00Z",
        );
        assert_eq!(r.current.start_date, d("2026-11-29"));
        assert!(r.compare.is_none());
        let r = resolve_at(
            "today",
            CompareMode::None,
            "America/New_York",
            "2026-11-28T23:30:00Z",
        );
        assert_eq!(r.current.start_date, d("2026-11-28"));
    }

    #[test]
    fn previous_comparison_has_the_same_length() {
        let now = "2026-11-29T10:00:00Z";
        let r = resolve_at("7d", CompareMode::Previous, "UTC", now);
        assert_eq!(
            dates(&r.compare.unwrap()),
            ("2026-11-16".into(), "2026-11-22".into())
        );
        let r = resolve_at("mtd", CompareMode::Previous, "UTC", now);
        // 29 days → the 29 days before November.
        assert_eq!(
            dates(&r.compare.unwrap()),
            ("2026-10-03".into(), "2026-10-31".into())
        );
        let r = resolve_at("2026-03-01..2026-03-10", CompareMode::Previous, "UTC", now);
        assert_eq!(
            dates(&r.compare.unwrap()),
            ("2026-02-19".into(), "2026-02-28".into())
        );
        assert!(!r.current.in_progress());
        let c = r.compare.unwrap();
        assert_eq!(c.end, c.bucket_end, "complete comparison");
    }

    #[test]
    fn year_comparison_and_leap_days() {
        let now = "2028-02-29T12:00:00Z";
        let r = resolve_at("today", CompareMode::Year, "UTC", now);
        assert_eq!(
            dates(&r.compare.unwrap()),
            ("2027-02-28".into(), "2027-02-28".into())
        );
        let r = resolve_at("ytd", CompareMode::Previous, "UTC", now);
        assert_eq!(
            dates(&r.current),
            ("2028-01-01".into(), "2028-02-29".into())
        );
        assert_eq!(
            dates(&r.compare.unwrap()),
            ("2027-01-01".into(), "2027-02-28".into())
        );
        let r = resolve_at("ytd", CompareMode::Year, "UTC", now);
        assert_eq!(
            dates(&r.compare.unwrap()),
            ("2027-01-01".into(), "2027-02-28".into())
        );
        let r = resolve_at("30d", CompareMode::Year, "UTC", "2026-11-29T10:00:00Z");
        assert_eq!(
            dates(&r.compare.unwrap()),
            ("2025-10-31".into(), "2025-11-29".into())
        );
        // A leap February as last month.
        let r = resolve_at(
            "last_month",
            CompareMode::Previous,
            "UTC",
            "2028-03-15T00:00:00Z",
        );
        assert_eq!(
            dates(&r.current),
            ("2028-02-01".into(), "2028-02-29".into())
        );
        assert_eq!(r.current.days(), 29);
        assert_eq!(
            dates(&r.compare.unwrap()),
            ("2028-01-01".into(), "2028-01-31".into())
        );
    }

    #[test]
    fn twelve_months_and_all() {
        let now = "2026-11-29T10:00:00Z";
        let r = resolve_at("12mo", CompareMode::Previous, "UTC", now);
        assert_eq!(
            dates(&r.current),
            ("2025-11-30".into(), "2026-11-29".into())
        );
        assert_eq!(r.current.days(), 365);
        assert_eq!(
            dates(&r.compare.unwrap()),
            ("2024-11-30".into(), "2025-11-29".into())
        );
        assert_eq!(default_granularity(&r.current), Granularity::Month);

        let tallinn = tz("Europe/Tallinn");
        let r = resolve(
            &PeriodSpec::All,
            CompareMode::Previous,
            &tallinn,
            at(now),
            Some(d("2024-05-02")),
        )
        .unwrap();
        assert_eq!(
            dates(&r.current),
            ("2024-05-02".into(), "2026-11-29".into())
        );
        assert!(r.compare.is_none(), "all has no previous period");
        let r = resolve(
            &PeriodSpec::All,
            CompareMode::Year,
            &tallinn,
            at(now),
            Some(d("2024-05-02")),
        )
        .unwrap();
        assert_eq!(
            dates(&r.compare.unwrap()),
            ("2023-05-02".into(), "2025-11-29".into())
        );
        let r = resolve(
            &PeriodSpec::All,
            CompareMode::Previous,
            &tallinn,
            at(now),
            None,
        )
        .unwrap();
        assert_eq!(
            dates(&r.current),
            ("2026-11-29".into(), "2026-11-29".into())
        );
        // First data "in the future" (clock skew) is clamped to today.
        let r = resolve(
            &PeriodSpec::All,
            CompareMode::None,
            &tallinn,
            at(now),
            Some(d("2027-01-01")),
        )
        .unwrap();
        assert_eq!(r.current.start_date, d("2026-11-29"));
    }

    #[test]
    fn in_progress_comparison_is_truncated_to_the_same_elapsed_time() {
        let now = "2026-11-29T10:00:00Z"; // 12:00 in Tallinn
        let r = resolve_at("today", CompareMode::Previous, "Europe/Tallinn", now);
        let c = r.compare.unwrap();
        assert_eq!(c.start, ts("2026-11-27T22:00:00Z"));
        assert_eq!(c.end - c.start, r.current.end - r.current.start);
        assert_eq!(c.end, ts("2026-11-28T10:00:01Z"));
        assert_eq!(c.bucket_end, ts("2026-11-28T22:00:00Z"));
        // 7 days in progress: compare with the 7 days before, cut off after
        // the same elapsed time (6.5 days).
        let r = resolve_at("7d", CompareMode::Previous, "Europe/Tallinn", now);
        let c = r.compare.unwrap();
        assert_eq!(c.end - c.start, r.current.end - r.current.start);
        assert!(c.end < c.bucket_end);
        // A finished custom period in the future relative to "now" is cut
        // off at now; one entirely in the future has no data at all.
        let r = resolve_at("2026-12-01..2026-12-05", CompareMode::Previous, "UTC", now);
        assert_eq!(r.current.end, r.current.start);
        assert_eq!(r.compare.unwrap().end, r.compare.unwrap().start);
    }

    #[test]
    fn tallinn_dst_days() {
        let z = tz("Europe/Tallinn");
        // Spring forward: 03:00 → 04:00 local, 23 hours.
        let r = Range::for_dates(d("2026-03-29"), d("2026-03-29"), &z, i64::MAX).unwrap();
        assert_eq!(r.bucket_end - r.start, 23 * 3600);
        let b = buckets(&r, Granularity::Hour, &z).unwrap();
        assert_tiles(&r, &b);
        assert_eq!(b.len(), 23);
        assert_eq!(b[2].label, "2026-03-29T02:00:00+02:00");
        assert_eq!(b[3].label, "2026-03-29T04:00:00+03:00");
        assert!(b.iter().all(|x| x.end - x.start == 3600));
        // Fall back: 04:00 → 03:00 local, 25 hours, 03:00 twice.
        let r = Range::for_dates(d("2026-10-25"), d("2026-10-25"), &z, i64::MAX).unwrap();
        assert_eq!(r.bucket_end - r.start, 25 * 3600);
        let b = buckets(&r, Granularity::Hour, &z).unwrap();
        assert_tiles(&r, &b);
        assert_eq!(b.len(), 25);
        assert_eq!(b[3].label, "2026-10-25T03:00:00+03:00");
        assert_eq!(b[4].label, "2026-10-25T03:00:00+02:00");
        assert_ne!(b[3].start, b[4].start);
        let labels: std::collections::HashSet<_> = b.iter().map(|x| &x.label).collect();
        assert_eq!(labels.len(), 25, "no duplicated labels");
        let days = buckets(&r, Granularity::Day, &z).unwrap();
        assert_eq!(days.len(), 1);
        assert_eq!(days[0].label, "2026-10-25");
        assert_eq!(days[0].end - days[0].start, 25 * 3600);
    }

    #[test]
    fn new_york_dst_days() {
        let z = tz("America/New_York");
        let r = Range::for_dates(d("2026-03-08"), d("2026-03-08"), &z, i64::MAX).unwrap();
        let b = buckets(&r, Granularity::Hour, &z).unwrap();
        assert_tiles(&r, &b);
        assert_eq!(b.len(), 23);
        assert_eq!(b[0].label, "2026-03-08T00:00:00-05:00");
        assert_eq!(b[1].label, "2026-03-08T01:00:00-05:00");
        assert_eq!(b[2].label, "2026-03-08T03:00:00-04:00");
        let r = Range::for_dates(d("2026-11-01"), d("2026-11-01"), &z, i64::MAX).unwrap();
        let b = buckets(&r, Granularity::Hour, &z).unwrap();
        assert_tiles(&r, &b);
        assert_eq!(b.len(), 25);
        assert_eq!(b[1].label, "2026-11-01T01:00:00-04:00");
        assert_eq!(b[2].label, "2026-11-01T01:00:00-05:00");
        // A week across the change has 7 × 24 + 1 hours.
        let r = Range::for_dates(d("2026-10-26"), d("2026-11-01"), &z, i64::MAX).unwrap();
        assert_eq!(
            buckets(&r, Granularity::Hour, &z).unwrap().len(),
            7 * 24 + 1
        );
        let w = buckets(&r, Granularity::Week, &z).unwrap();
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].end - w[0].start, 7 * 86_400 + 3600);
    }

    #[test]
    fn lord_howe_half_hour_dst() {
        let z = tz("Australia/Lord_Howe");
        // DST ends on the first Sunday of April: 02:00 (+11) → 01:30 (+10:30).
        let r = Range::for_dates(d("2026-04-05"), d("2026-04-05"), &z, i64::MAX).unwrap();
        assert_eq!(r.bucket_end - r.start, 24 * 3600 + 1800);
        let b = buckets(&r, Granularity::Hour, &z).unwrap();
        assert_tiles(&r, &b);
        assert_eq!(b.len(), 24);
        assert_eq!(b[1].label, "2026-04-05T01:00:00+11:00");
        assert_eq!(
            b[1].end - b[1].start,
            5400,
            "the shifted hour is 90 minutes"
        );
        assert_eq!(b[2].label, "2026-04-05T02:00:00+10:30");
        // DST starts on the first Sunday of October: 02:00 (+10:30) → 02:30 (+11).
        let r = Range::for_dates(d("2026-10-04"), d("2026-10-04"), &z, i64::MAX).unwrap();
        assert_eq!(r.bucket_end - r.start, 23 * 3600 + 1800);
        let b = buckets(&r, Granularity::Hour, &z).unwrap();
        assert_tiles(&r, &b);
        assert_eq!(b.len(), 23);
        assert_eq!(b[1].label, "2026-10-04T01:00:00+10:30");
        assert_eq!(b[1].end - b[1].start, 5400);
        assert_eq!(b[2].label, "2026-10-04T03:00:00+11:00");
        assert!(
            b.iter()
                .all(|x| x.label.ends_with(":00:00+11:00") || x.label.ends_with(":00:00+10:30"))
        );
    }

    #[test]
    fn iso_weeks_across_a_year_and_months() {
        let z = tz("Europe/Tallinn");
        let r = Range::for_dates(d("2026-12-24"), d("2027-01-10"), &z, i64::MAX).unwrap();
        let w = buckets(&r, Granularity::Week, &z).unwrap();
        assert_tiles(&r, &w);
        let labels: Vec<_> = w.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(labels, ["2026-12-24", "2026-12-28", "2027-01-04"]);
        // Starting on a Monday doesn't produce an empty bucket.
        let r = Range::for_dates(d("2026-12-28"), d("2027-01-03"), &z, i64::MAX).unwrap();
        assert_eq!(buckets(&r, Granularity::Week, &z).unwrap().len(), 1);

        let r = Range::for_dates(d("2027-12-15"), d("2028-03-02"), &z, i64::MAX).unwrap();
        let m = buckets(&r, Granularity::Month, &z).unwrap();
        assert_tiles(&r, &m);
        let labels: Vec<_> = m.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(
            labels,
            ["2027-12-15", "2028-01-01", "2028-02-01", "2028-03-01"]
        );
        assert_eq!(m[2].end - m[2].start, 29 * 86_400, "leap February");
        let days = buckets(&r, Granularity::Day, &z).unwrap();
        assert_eq!(days.len() as i64, r.days());
    }

    #[test]
    fn every_zone_tiles_without_gaps() {
        let zones = [
            "UTC",
            "Europe/Tallinn",
            "America/New_York",
            "Australia/Lord_Howe",
            "Asia/Kathmandu",
            "Asia/Kolkata",
            "Pacific/Chatham",
            "America/St_Johns",
            "Pacific/Apia",
            "America/Santiago",
        ];
        let periods = [
            ("2026-03-01", "2026-04-15"),
            ("2026-09-20", "2026-11-10"),
            ("2026-01-01", "2026-12-31"),
            ("2026-10-04", "2026-10-04"),
            ("2026-04-05", "2026-04-05"),
        ];
        for zone in zones {
            let z = tz(zone);
            for (s, e) in periods {
                let r = Range::for_dates(d(s), d(e), &z, i64::MAX).unwrap();
                for g in [
                    Granularity::Hour,
                    Granularity::Day,
                    Granularity::Week,
                    Granularity::Month,
                ] {
                    let b = buckets(&r, g, &z).unwrap();
                    assert_tiles(&r, &b);
                    if g == Granularity::Hour {
                        // Hours never exceed 90 minutes or fall below 30.
                        for x in &b {
                            let len = x.end - x.start;
                            assert!((1800..=5400).contains(&len), "{zone} {} {len}", x.label);
                        }
                    }
                }
                assert_eq!(
                    buckets(&r, Granularity::Day, &z).unwrap().len() as i64,
                    r.days()
                );
            }
        }
    }

    #[test]
    fn minute_buckets_and_limits() {
        let z = tz("Europe/Tallinn");
        let r = Range::for_dates(d("2026-11-29"), d("2026-11-29"), &z, i64::MAX).unwrap();
        let b = buckets(&r, Granularity::Minute, &z).unwrap();
        assert_tiles(&r, &b);
        assert_eq!(b.len(), 1440);
        assert_eq!(b[61].label, "2026-11-29T01:01:00+02:00");
        let two = Range::for_dates(d("2026-11-28"), d("2026-11-29"), &z, i64::MAX).unwrap();
        assert!(buckets(&two, Granularity::Minute, &z).is_err());
        // A year of hours is too many; a year of days is fine.
        let year = Range::for_dates(d("2026-01-01"), d("2027-12-31"), &z, i64::MAX).unwrap();
        assert!(buckets(&year, Granularity::Hour, &z).is_err());
        assert!(buckets(&year, Granularity::Day, &z).is_ok());
        let decade = Range::for_dates(d("2000-01-01"), d("2029-12-31"), &z, i64::MAX).unwrap();
        assert!(buckets(&decade, Granularity::Day, &z).is_err());
        assert!(buckets(&decade, Granularity::Month, &z).is_ok());
    }

    #[test]
    fn default_granularities() {
        let z = tz("UTC");
        let g = |s: &str, e: &str| {
            default_granularity(&Range::for_dates(d(s), d(e), &z, i64::MAX).unwrap())
        };
        assert_eq!(g("2026-01-01", "2026-01-01"), Granularity::Hour);
        assert_eq!(g("2026-01-01", "2026-01-02"), Granularity::Day);
        assert_eq!(g("2026-01-01", "2026-03-31"), Granularity::Day);
        assert_eq!(g("2026-01-01", "2026-04-01"), Granularity::Week);
        assert_eq!(g("2026-01-01", "2026-06-29"), Granularity::Week);
        assert_eq!(g("2026-01-01", "2026-06-30"), Granularity::Month);
    }

    #[test]
    fn days_period_bounds() {
        let z = tz("UTC");
        assert!(
            resolve(
                &PeriodSpec::Days(0),
                CompareMode::None,
                &z,
                at("2026-01-01T00:00:00Z"),
                None
            )
            .is_err()
        );
        let r = resolve(
            &PeriodSpec::Days(1),
            CompareMode::Previous,
            &z,
            at("2026-01-01T00:00:00Z"),
            None,
        )
        .unwrap();
        assert_eq!(
            dates(&r.compare.unwrap()),
            ("2025-12-31".into(), "2025-12-31".into())
        );
    }
}
