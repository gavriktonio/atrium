//! Deterministic resolution of due-date phrases ("before Friday", "in two
//! weeks", "Nov 20"). The model only quotes the phrase; Rust turns it into a
//! date relative to when the text was captured, in the user's time zone.
//!
//! Conventions:
//! - "by/before X" means due on X ("before Friday" → Friday), except for
//!   periods: "by next week" → Monday of next week.
//! - A bare weekday is the next one strictly after today; "this Friday" may
//!   be today; "next Friday" is the Friday of next calendar week.
//! - "end of week" / "this week" → Friday; "next week" → Friday of next week.
//! - Day-month without a year is the next such date on or after today.
//! - Numeric dates are day-first (`20.11.`, `20/11/2026`) or ISO (`2026-11-20`).

use chrono::{DateTime, Datelike, Days, Months, NaiveDate, Utc, Weekday};
use chrono_tz::Tz;

/// The capture's local calendar date.
pub fn local_today(captured_at: DateTime<Utc>, tz: Tz) -> NaiveDate {
    captured_at.with_timezone(&tz).date_naive()
}

/// Resolves `phrase` relative to `today`. `None` when it is not a date.
pub fn resolve(phrase: &str, today: NaiveDate) -> Option<NaiveDate> {
    let lower = german_to_english(&phrase.to_lowercase());
    let mut s = lower
        .trim()
        .trim_end_matches(['.', '!', '?', ',', ';', ')'])
        .trim();
    let mut by = false;
    for prefix in [
        "no later than ",
        "at the latest ",
        "due by ",
        "due on ",
        "due ",
        "by ",
        "before ",
        "until ",
        "till ",
        "on ",
        "for ",
        "latest ",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
            by = !matches!(prefix, "on " | "for ");
            break;
        }
    }
    let s = s
        .trim_end_matches(" at the latest")
        .trim_end_matches(" latest")
        .trim_start_matches("the ")
        .trim();

    match s {
        "today" | "tonight" | "this evening" | "eod" | "end of day" | "end of today"
        | "end of the day" | "asap today" => return Some(today),
        "tomorrow" | "tmrw" | "tmr" | "tomorrow morning" | "tomorrow evening" => {
            return today.checked_add_days(Days::new(1));
        }
        "day after tomorrow" => return today.checked_add_days(Days::new(2)),
        "weekend" | "this weekend" | "end of weekend" if by => {
            return Some(monday_of_week(today) + Days::new(4))
                .filter(|f| *f >= today)
                .or(Some(today));
        }
        "weekend" | "this weekend" => {
            return Some(monday_of_week(today) + Days::new(5))
                .filter(|s| *s >= today)
                .or(Some(today));
        }
        "end of week" | "end of this week" | "eow" | "this week" | "end of the week" => {
            return Some(end_of_week(today));
        }
        "next week" if by => return Some(monday_of_week(today) + Days::new(7)),
        "next week" | "end of next week" => {
            return Some(end_of_week(monday_of_week(today) + Days::new(7)));
        }
        "end of month" | "end of this month" | "eom" | "this month" | "end of the month" => {
            return Some(last_of_month(today));
        }
        "next month" if by => return first_of_month(today).checked_add_months(Months::new(1)),
        "next month" | "end of next month" => {
            return first_of_month(today)
                .checked_add_months(Months::new(1))
                .map(last_of_month);
        }
        _ => {}
    }

    if let Some(d) = relative_offset(s, today) {
        return Some(d);
    }
    if let Some(d) = weekday_phrase(s, today) {
        return Some(d);
    }
    numeric_date(s, today).or_else(|| month_day(s, today))
}

/// Maps common German deadline words onto the English phrases above.
fn german_to_english(s: &str) -> String {
    const WORDS: &[(&str, &str)] = &[
        ("spätestens ", "by "),
        ("bis zum ", "by "),
        ("bis ", "by "),
        ("vor dem ", "before "),
        ("vor ", "before "),
        ("am ", "on "),
        ("übermorgen", "day after tomorrow"),
        ("morgen", "tomorrow"),
        ("heute", "today"),
        ("ende der woche", "end of week"),
        ("ende dieser woche", "end of week"),
        ("ende des monats", "end of month"),
        ("ende diesen monats", "end of month"),
        ("monatsende", "end of month"),
        ("nächste woche", "next week"),
        ("nächsten woche", "next week"),
        ("nächsten monat", "next month"),
        ("diese woche", "this week"),
        ("wochenende", "weekend"),
        ("nächsten ", "next "),
        ("nächste ", "next "),
        ("diesen ", "this "),
        ("montag", "monday"),
        ("dienstag", "tuesday"),
        ("mittwoch", "wednesday"),
        ("donnerstag", "thursday"),
        ("freitag", "friday"),
        ("samstag", "saturday"),
        ("sonntag", "sunday"),
        ("in einer woche", "in a week"),
        ("in zwei wochen", "in two weeks"),
        (" tagen", " days"),
        (" wochen", " weeks"),
    ];
    let mut out = s.to_string();
    for (de, en) in WORDS {
        out = out.replace(de, en);
    }
    out
}

fn monday_of_week(d: NaiveDate) -> NaiveDate {
    d - Days::new(d.weekday().num_days_from_monday() as u64)
}

fn end_of_week(today: NaiveDate) -> NaiveDate {
    let friday = monday_of_week(today) + Days::new(4);
    if today > friday {
        monday_of_week(today) + Days::new(6)
    } else {
        friday
    }
}

fn first_of_month(d: NaiveDate) -> NaiveDate {
    d.with_day(1).expect("day 1 exists")
}

fn last_of_month(d: NaiveDate) -> NaiveDate {
    first_of_month(d)
        .checked_add_months(Months::new(1))
        .and_then(|n| n.pred_opt())
        .expect("valid month")
}

fn parse_weekday(s: &str) -> Option<Weekday> {
    let s = s.trim_end_matches('s'); // "mondays"
    Some(match s {
        "mon" | "monday" => Weekday::Mon,
        "tue" | "tues" | "tuesday" => Weekday::Tue,
        "wed" | "wednesday" => Weekday::Wed,
        "thu" | "thur" | "thurs" | "thursday" => Weekday::Thu,
        "fri" | "friday" => Weekday::Fri,
        "sat" | "saturday" => Weekday::Sat,
        "sun" | "sunday" => Weekday::Sun,
        _ => return None,
    })
}

fn weekday_phrase(s: &str, today: NaiveDate) -> Option<NaiveDate> {
    let s = s
        .trim_end_matches(" morning")
        .trim_end_matches(" afternoon")
        .trim_end_matches(" evening")
        .trim_end_matches(" eod");
    let (mode, word) = match s.split_once(' ') {
        Some(("this", w)) | Some(("coming", w)) => ("this", w),
        Some(("next", w)) => ("next", w),
        Some(("end", w)) if w.starts_with("of ") => ("bare", w.trim_start_matches("of ")),
        _ => ("bare", s),
    };
    let wd = parse_weekday(word.trim())?;
    let today_idx = today.weekday().num_days_from_monday() as i64;
    let target_idx = wd.num_days_from_monday() as i64;
    let delta = match mode {
        "this" => (target_idx - today_idx).rem_euclid(7),
        "next" => 7 - today_idx + target_idx,
        _ => {
            let d = (target_idx - today_idx).rem_euclid(7);
            if d == 0 { 7 } else { d }
        }
    };
    today.checked_add_days(Days::new(delta as u64))
}

fn number_word(s: &str) -> Option<u64> {
    if let Ok(n) = s.parse() {
        return Some(n);
    }
    Some(match s {
        "a" | "an" | "one" => 1,
        "two" | "a couple of" | "couple of" => 2,
        "three" | "a few" | "few" => 3,
        "four" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        "ten" => 10,
        "eleven" => 11,
        "twelve" => 12,
        _ => return None,
    })
}

fn relative_offset(s: &str, today: NaiveDate) -> Option<NaiveDate> {
    let rest = s
        .strip_prefix("in ")
        .or_else(|| s.strip_prefix("within "))?;
    let rest = rest.trim_end_matches('s');
    for (unit, kind) in [
        (" business day", 'b'),
        (" working day", 'b'),
        (" day", 'd'),
        (" week", 'w'),
        (" month", 'm'),
    ] {
        let Some(num) = rest.strip_suffix(unit) else {
            continue;
        };
        let n = number_word(num.trim())?;
        return match kind {
            'b' => add_business_days(today, n),
            'd' => today.checked_add_days(Days::new(n)),
            'w' => today.checked_add_days(Days::new(n * 7)),
            _ => today.checked_add_months(Months::new(n as u32)),
        };
    }
    None
}

fn add_business_days(mut d: NaiveDate, mut n: u64) -> Option<NaiveDate> {
    while n > 0 {
        d = d.succ_opt()?;
        if d.weekday().num_days_from_monday() < 5 {
            n -= 1;
        }
    }
    Some(d)
}

fn parse_month(s: &str) -> Option<u32> {
    let s = s.trim_end_matches('.');
    let months = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    months
        .iter()
        .position(|m| s.len() >= 3 && m.starts_with(s) || (s == "sept" && *m == "september"))
        .map(|i| i as u32 + 1)
}

fn parse_day(s: &str) -> Option<u32> {
    let s = s
        .trim_end_matches(',')
        .trim_end_matches("st")
        .trim_end_matches("nd")
        .trim_end_matches("rd")
        .trim_end_matches("th");
    s.parse().ok().filter(|d| (1..=31).contains(d))
}

/// The next date on or after `today` with this day and month (or the given year).
fn next_day_month(today: NaiveDate, day: u32, month: u32, year: Option<i32>) -> Option<NaiveDate> {
    if let Some(y) = year {
        return NaiveDate::from_ymd_opt(y, month, day);
    }
    // Bounded: 29 Feb recurs within 8 years; impossible dates (31 Feb) end.
    (today.year()..=today.year() + 8)
        .filter_map(|y| NaiveDate::from_ymd_opt(y, month, day))
        .find(|d| *d >= today)
}

fn numeric_date(s: &str, today: NaiveDate) -> Option<NaiveDate> {
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Some(d);
    }
    let sep = if s.contains('.') { '.' } else { '/' };
    let parts: Vec<&str> = s.split(sep).filter(|p| !p.is_empty()).collect();
    if !(2..=3).contains(&parts.len())
        || !parts.iter().all(|p| p.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    let day: u32 = parts[0].parse().ok()?;
    let month: u32 = parts[1].parse().ok()?;
    let year = match parts.get(2) {
        Some(y) if y.len() == 2 => Some(2000 + y.parse::<i32>().ok()?),
        Some(y) => Some(y.parse().ok()?),
        None => None,
    };
    next_day_month(today, day, month, year)
}

fn month_day(s: &str, today: NaiveDate) -> Option<NaiveDate> {
    let words: Vec<&str> = s
        .split_whitespace()
        .filter(|w| *w != "of" && *w != "the")
        .collect();
    let year = |w: Option<&&str>| w.and_then(|y| y.trim_end_matches(',').parse::<i32>().ok());
    match words.as_slice() {
        // "the 20th": the next month, from this one, that has that day.
        [d] => {
            let day = parse_day(d)?;
            if !d.chars().any(|c| c.is_alphabetic()) {
                return None; // a bare number is not a date
            }
            let first = first_of_month(today);
            (0..12)
                .filter_map(|m| first.checked_add_months(Months::new(m)))
                .filter_map(|m| NaiveDate::from_ymd_opt(m.year(), m.month(), day))
                .find(|x| *x >= today)
        }
        [a, b, rest @ ..] => {
            let y = year(rest.first());
            if let (Some(m), Some(d)) = (parse_month(a), parse_day(b)) {
                next_day_month(today, d, m, y)
            } else if let (Some(d), Some(m)) = (parse_day(a), parse_month(b)) {
                next_day_month(today, d, m, y)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Sunday 2026-11-08.
    fn sun() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 8).unwrap()
    }
    // Wednesday 2026-11-11.
    fn wed() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 11).unwrap()
    }
    fn d(m: u32, day: u32) -> Option<NaiveDate> {
        NaiveDate::from_ymd_opt(2026, m, day)
    }

    #[test]
    fn simple_days() {
        assert_eq!(resolve("today", wed()), d(11, 11));
        assert_eq!(resolve("by EOD", wed()), d(11, 11));
        assert_eq!(resolve("Tomorrow.", wed()), d(11, 12));
        assert_eq!(resolve("the day after tomorrow", wed()), d(11, 13));
    }

    #[test]
    fn weekdays() {
        assert_eq!(resolve("before Friday", wed()), d(11, 13));
        assert_eq!(resolve("Friday", sun()), d(11, 13));
        assert_eq!(resolve("by Wednesday", wed()), d(11, 18));
        assert_eq!(resolve("this Wednesday", wed()), d(11, 11));
        assert_eq!(resolve("next Friday", wed()), d(11, 20));
        assert_eq!(resolve("next Monday", sun()), d(11, 9));
        assert_eq!(resolve("Thursday morning", wed()), d(11, 12));
        assert_eq!(resolve("by Fri", wed()), d(11, 13));
    }

    #[test]
    fn periods() {
        assert_eq!(resolve("end of week", wed()), d(11, 13));
        assert_eq!(resolve("this week", sun()), d(11, 8));
        assert_eq!(resolve("next week", wed()), d(11, 20));
        assert_eq!(resolve("by next week", wed()), d(11, 16));
        assert_eq!(resolve("end of month", wed()), d(11, 30));
        assert_eq!(resolve("by next month", wed()), d(12, 1));
        assert_eq!(resolve("end of next month", wed()), d(12, 31));
    }

    #[test]
    fn offsets() {
        assert_eq!(resolve("in 3 days", wed()), d(11, 14));
        assert_eq!(resolve("in two weeks", wed()), d(11, 25));
        assert_eq!(resolve("within a week", wed()), d(11, 18));
        assert_eq!(
            resolve(
                "in 2 business days",
                NaiveDate::from_ymd_opt(2026, 11, 13).unwrap()
            ),
            d(11, 17)
        );
    }

    #[test]
    fn explicit_dates() {
        assert_eq!(resolve("2026-12-01", wed()), d(12, 1));
        assert_eq!(resolve("by Nov 20", wed()), d(11, 20));
        assert_eq!(resolve("November 20th", wed()), d(11, 20));
        assert_eq!(resolve("20th of November", wed()), d(11, 20));
        assert_eq!(resolve("3 Jan", wed()), NaiveDate::from_ymd_opt(2027, 1, 3));
        assert_eq!(resolve("the 20th", wed()), d(11, 20));
        assert_eq!(resolve("the 5th", wed()), d(12, 5));
        assert_eq!(resolve("24.11.", wed()), d(11, 24));
        assert_eq!(resolve("24/11/2026", wed()), d(11, 24));
    }

    #[test]
    fn weekend_and_german() {
        assert_eq!(resolve("before the weekend", wed()), d(11, 13));
        assert_eq!(resolve("this weekend", wed()), d(11, 14));
        assert_eq!(resolve("bis Freitag", wed()), d(11, 13));
        assert_eq!(resolve("bis Ende des Monats", wed()), d(11, 30));
        assert_eq!(resolve("nächste Woche", wed()), d(11, 20));
        assert_eq!(resolve("übermorgen", wed()), d(11, 13));
        assert_eq!(resolve("in 3 Tagen", wed()), d(11, 14));
    }

    #[test]
    fn leap_days_and_missing_days() {
        let jan31 = NaiveDate::from_ymd_opt(2026, 1, 31).unwrap();
        assert_eq!(
            resolve("29 Feb", jan31),
            NaiveDate::from_ymd_opt(2028, 2, 29)
        );
        assert_eq!(
            resolve("Feb 29th", NaiveDate::from_ymd_opt(2028, 2, 1).unwrap()),
            NaiveDate::from_ymd_opt(2028, 2, 29)
        );
        assert_eq!(
            resolve("29.02.", jan31),
            NaiveDate::from_ymd_opt(2028, 2, 29)
        );
        assert_eq!(resolve("31 Feb", jan31), None);
        assert_eq!(resolve("30.02.", jan31), None);
        // Ordinals skip months without that day.
        assert_eq!(
            resolve("the 30th", jan31),
            NaiveDate::from_ymd_opt(2026, 3, 30)
        );
        assert_eq!(
            resolve("the 31st", NaiveDate::from_ymd_opt(2026, 4, 5).unwrap()),
            NaiveDate::from_ymd_opt(2026, 5, 31)
        );
        assert_eq!(
            resolve("the 29th", NaiveDate::from_ymd_opt(2027, 1, 30).unwrap()),
            NaiveDate::from_ymd_opt(2027, 3, 29)
        );
        assert_eq!(resolve("the 32nd", jan31), None);
    }

    #[test]
    fn non_dates() {
        assert_eq!(resolve("soon", wed()), None);
        assert_eq!(resolve("asap", wed()), None);
        assert_eq!(resolve("20", wed()), None);
        assert_eq!(resolve("sometime", wed()), None);
    }

    #[test]
    fn local_today_uses_time_zone() {
        let t: DateTime<Utc> = "2026-11-08T23:30:00Z".parse().unwrap();
        assert_eq!(local_today(t, chrono_tz::Europe::Berlin), d(11, 9).unwrap());
        assert_eq!(local_today(t, chrono_tz::UTC), d(11, 8).unwrap());
    }
}
