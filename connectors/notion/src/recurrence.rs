//! Recurrence rules for series (ADR 0039): the part of RFC 5545's `RRULE`
//! people use, and the friendlier `Repeat`/`Every`/`On`/`Until` properties
//! of a Recurring events database.
//!
//! Rules work on dates: a series has one time of day, kept in its
//! calendar's zone, so an occurrence's date is all that varies. The first
//! occurrence (`When`) always counts, as `DTSTART` does in RFC 5545.
//!
//! Supported: `FREQ` (`DAILY`, `WEEKLY`, `MONTHLY`, `YEARLY`), `INTERVAL`,
//! `BYDAY` (with an ordinal for monthly and yearly rules, e.g. `2TU`,
//! `-1FR`), `BYMONTHDAY`, `BYMONTH`, `COUNT`, `UNTIL` and `WKST=MO`.
//! Anything else is refused with a reason, rather than half understood.

use chrono::{Datelike, Months, NaiveDate, TimeDelta, Weekday};

/// The most periods a rule is followed for, so a bad rule cannot spin.
const MAX_PERIODS: u32 = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

/// A recurrence rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub freq: Freq,
    pub interval: u32,
    /// Week days, with an ordinal in the month (or year) when set: `2TU` is
    /// `(Some(2), Tue)`, `-1FR` the last Friday.
    pub by_day: Vec<(Option<i32>, Weekday)>,
    /// Days of the month; negative counts from the end.
    pub by_month_day: Vec<i32>,
    pub by_month: Vec<u32>,
    pub count: Option<u32>,
    /// The last date an occurrence may fall on (inclusive).
    pub until: Option<NaiveDate>,
}

impl Rule {
    pub fn new(freq: Freq) -> Self {
        Self {
            freq,
            interval: 1,
            by_day: Vec::new(),
            by_month_day: Vec::new(),
            by_month: Vec::new(),
            count: None,
            until: None,
        }
    }

    /// Parses an `RRULE` value (`FREQ=WEEKLY;BYDAY=MO,WE`, with or without
    /// the `RRULE:` prefix). `UNTIL` may be a date or a date-time; its date
    /// is used.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let text = text
            .strip_prefix("RRULE:")
            .or_else(|| text.strip_prefix("rrule:"))
            .unwrap_or(text);
        let mut rule: Option<Rule> = None;
        let mut parts: Vec<(String, String)> = Vec::new();
        for part in text.split(';').filter(|p| !p.trim().is_empty()) {
            let (k, v) = part
                .split_once('=')
                .ok_or_else(|| format!("{part:?} is not NAME=VALUE"))?;
            parts.push((k.trim().to_ascii_uppercase(), v.trim().to_ascii_uppercase()));
        }
        for (k, v) in &parts {
            if k == "FREQ" {
                rule = Some(Rule::new(match v.as_str() {
                    "DAILY" => Freq::Daily,
                    "WEEKLY" => Freq::Weekly,
                    "MONTHLY" => Freq::Monthly,
                    "YEARLY" => Freq::Yearly,
                    other => return Err(format!("FREQ={other} is not supported")),
                }));
            }
        }
        let mut rule = rule.ok_or("the rule has no FREQ")?;
        let number = |k: &str, v: &str| -> Result<i32, String> {
            v.parse::<i32>()
                .map_err(|_| format!("{k}={v} is not a number"))
        };
        for (k, v) in &parts {
            match k.as_str() {
                "FREQ" => {}
                "INTERVAL" => {
                    let n = number(k, v)?;
                    if !(1..=1000).contains(&n) {
                        return Err(format!("INTERVAL={v} is out of range"));
                    }
                    rule.interval = n as u32;
                }
                "COUNT" => {
                    let n = number(k, v)?;
                    if !(1..=10_000).contains(&n) {
                        return Err(format!("COUNT={v} is out of range"));
                    }
                    rule.count = Some(n as u32);
                }
                "UNTIL" => {
                    let d = v.get(..8).unwrap_or(v);
                    rule.until = Some(
                        NaiveDate::parse_from_str(d, "%Y%m%d")
                            .map_err(|_| format!("UNTIL={v} is not a date"))?,
                    );
                }
                "BYDAY" => {
                    for d in v.split(',') {
                        rule.by_day.push(parse_by_day(d)?);
                    }
                }
                "BYMONTHDAY" => {
                    for d in v.split(',') {
                        let n = number(k, d)?;
                        if n == 0 || !(-31..=31).contains(&n) {
                            return Err(format!("BYMONTHDAY={d} is out of range"));
                        }
                        rule.by_month_day.push(n);
                    }
                }
                "BYMONTH" => {
                    for m in v.split(',') {
                        let n = number(k, m)?;
                        if !(1..=12).contains(&n) {
                            return Err(format!("BYMONTH={m} is out of range"));
                        }
                        rule.by_month.push(n as u32);
                    }
                }
                "WKST" if v == "MO" => {}
                other => return Err(format!("{other} is not supported")),
            }
        }
        if rule.count.is_some() && rule.until.is_some() {
            return Err("a rule has COUNT or UNTIL, not both".into());
        }
        // Yearly rules expand BYDAY and BYMONTHDAY across the whole year;
        // only the form within named months is supported.
        if rule.freq == Freq::Yearly
            && rule.by_month.is_empty()
            && (!rule.by_day.is_empty() || !rule.by_month_day.is_empty())
        {
            return Err("with FREQ=YEARLY, BYDAY and BYMONTHDAY need BYMONTH".into());
        }
        if rule.freq == Freq::Weekly && !rule.by_month_day.is_empty() {
            return Err("BYMONTHDAY does not go with FREQ=WEEKLY".into());
        }
        if rule.by_day.iter().any(|(n, _)| n.is_some())
            && matches!(rule.freq, Freq::Daily | Freq::Weekly)
        {
            return Err("numbered days (like 2TU) need FREQ=MONTHLY or YEARLY".into());
        }
        Ok(rule)
    }

    /// The rule in `RRULE` form.
    pub fn to_rrule(&self) -> String {
        let mut out = vec![format!(
            "FREQ={}",
            match self.freq {
                Freq::Daily => "DAILY",
                Freq::Weekly => "WEEKLY",
                Freq::Monthly => "MONTHLY",
                Freq::Yearly => "YEARLY",
            }
        )];
        if self.interval != 1 {
            out.push(format!("INTERVAL={}", self.interval));
        }
        if !self.by_day.is_empty() {
            let days: Vec<String> = self
                .by_day
                .iter()
                .map(|(n, d)| {
                    format!(
                        "{}{}",
                        n.map(|n| n.to_string()).unwrap_or_default(),
                        code(*d)
                    )
                })
                .collect();
            out.push(format!("BYDAY={}", days.join(",")));
        }
        if !self.by_month.is_empty() {
            let months: Vec<String> = self.by_month.iter().map(u32::to_string).collect();
            out.push(format!("BYMONTH={}", months.join(",")));
        }
        if !self.by_month_day.is_empty() {
            let days: Vec<String> = self.by_month_day.iter().map(i32::to_string).collect();
            out.push(format!("BYMONTHDAY={}", days.join(",")));
        }
        if let Some(c) = self.count {
            out.push(format!("COUNT={c}"));
        }
        if let Some(u) = self.until {
            out.push(format!("UNTIL={}", u.format("%Y%m%d")));
        }
        out.join(";")
    }

    /// The occurrence dates in `from..=to`, for a series whose first
    /// occurrence is on `first`.
    pub fn dates(&self, first: NaiveDate, from: NaiveDate, to: NaiveDate) -> Vec<NaiveDate> {
        let mut out = Vec::new();
        let last = match self.until {
            Some(u) => to.min(u),
            None => to,
        };
        if last < first {
            return out;
        }
        let mut counted = 0u32;
        let mut take = |d: NaiveDate, out: &mut Vec<NaiveDate>| -> bool {
            if self.count.is_some_and(|c| counted >= c) || d > last {
                return false;
            }
            counted += 1;
            if d >= from {
                out.push(d);
            }
            true
        };
        // The first occurrence counts even when the rule would not pick it.
        if !take(first, &mut out) {
            return out;
        }
        for period in 0..MAX_PERIODS {
            let Some((start, days)) = self.period(first, period) else {
                break;
            };
            if start > last {
                break;
            }
            for d in days.into_iter().filter(|d| *d > first) {
                if !take(d, &mut out) {
                    return out;
                }
            }
        }
        out
    }

    /// The first day of the `n`th period (a day, week, month or year of
    /// the rule's interval) from the one `first` is in, and the dates the
    /// rule picks in it, sorted. None past chrono's range.
    fn period(&self, first: NaiveDate, n: u32) -> Option<(NaiveDate, Vec<NaiveDate>)> {
        let step = n.checked_mul(self.interval)?;
        let (start, mut days): (NaiveDate, Vec<NaiveDate>) = match self.freq {
            Freq::Daily => {
                let d = first.checked_add_signed(TimeDelta::days(i64::from(step)))?;
                let picked = (self.by_day.is_empty()
                    || self.by_day.iter().any(|(_, w)| *w == d.weekday()))
                    && self.month_day_ok(d);
                (d, if picked { vec![d] } else { Vec::new() })
            }
            Freq::Weekly => {
                let monday =
                    first - TimeDelta::days(i64::from(first.weekday().num_days_from_monday()));
                let start = monday.checked_add_signed(TimeDelta::weeks(i64::from(step)))?;
                let weekdays: Vec<Weekday> = if self.by_day.is_empty() {
                    vec![first.weekday()]
                } else {
                    self.by_day.iter().map(|(_, w)| *w).collect()
                };
                let days = (0..7)
                    .map(|i| start + TimeDelta::days(i))
                    .filter(|d| weekdays.contains(&d.weekday()))
                    .collect();
                (start, days)
            }
            Freq::Monthly => {
                let month = first.with_day(1)?.checked_add_months(Months::new(step))?;
                (month, self.in_month(month, first))
            }
            Freq::Yearly => {
                let year = first.year().checked_add(i32::try_from(step).ok()?)?;
                let months: Vec<u32> = if self.by_month.is_empty() {
                    vec![first.month()]
                } else {
                    self.by_month.clone()
                };
                let days = months
                    .into_iter()
                    .filter_map(|m| NaiveDate::from_ymd_opt(year, m, 1))
                    .flat_map(|m| self.in_month(m, first))
                    .collect();
                (NaiveDate::from_ymd_opt(year, 1, 1)?, days)
            }
        };
        if !self.by_month.is_empty() && self.freq != Freq::Yearly {
            days.retain(|d| self.by_month.contains(&d.month()));
        }
        days.sort();
        days.dedup();
        Some((start, days))
    }

    /// The dates the rule picks in the month starting on `month`.
    fn in_month(&self, month: NaiveDate, first: NaiveDate) -> Vec<NaiveDate> {
        let len = month_len(month);
        let all = (0..len).map(|i| month + TimeDelta::days(i64::from(i)));
        if !self.by_day.is_empty() {
            let mut out = Vec::new();
            for (n, w) in &self.by_day {
                let matching: Vec<NaiveDate> = all.clone().filter(|d| d.weekday() == *w).collect();
                match n {
                    None => out.extend(matching),
                    Some(n) if *n > 0 => out.extend(matching.get(*n as usize - 1)),
                    Some(n) => out.extend(
                        matching
                            .len()
                            .checked_sub(n.unsigned_abs() as usize)
                            .and_then(|i| matching.get(i)),
                    ),
                }
            }
            out.retain(|d| self.month_day_ok(*d));
            return out;
        }
        let wanted: Vec<i32> = if self.by_month_day.is_empty() {
            vec![first.day() as i32]
        } else {
            self.by_month_day.clone()
        };
        wanted
            .into_iter()
            .filter_map(|n| {
                let day = if n > 0 { n } else { len as i32 + n + 1 };
                // A month without that day is skipped, as RFC 5545 says.
                (1..=len as i32)
                    .contains(&day)
                    .then(|| month.with_day(day as u32))
                    .flatten()
            })
            .collect()
    }

    fn month_day_ok(&self, d: NaiveDate) -> bool {
        if self.by_month_day.is_empty() {
            return true;
        }
        let len = month_len(d.with_day(1).expect("first of month")) as i32;
        let day = d.day() as i32;
        self.by_month_day
            .iter()
            .any(|n| *n == day || *n == day - len - 1)
    }
}

fn month_len(first_of_month: NaiveDate) -> u32 {
    let next = first_of_month + Months::new(1);
    (next - first_of_month).num_days() as u32
}

fn code(d: Weekday) -> &'static str {
    match d {
        Weekday::Mon => "MO",
        Weekday::Tue => "TU",
        Weekday::Wed => "WE",
        Weekday::Thu => "TH",
        Weekday::Fri => "FR",
        Weekday::Sat => "SA",
        Weekday::Sun => "SU",
    }
}

fn parse_by_day(s: &str) -> Result<(Option<i32>, Weekday), String> {
    let s = s.trim();
    if s.len() < 2 {
        return Err(format!("BYDAY={s} is not a day"));
    }
    let (n, d) = s.split_at(s.len() - 2);
    let day = weekday_code(d).ok_or_else(|| format!("BYDAY={s} is not a day"))?;
    if n.is_empty() {
        return Ok((None, day));
    }
    let n: i32 = n
        .trim_start_matches('+')
        .parse()
        .map_err(|_| format!("BYDAY={s} has a bad number"))?;
    if n == 0 || !(-5..=5).contains(&n) {
        return Err(format!("BYDAY={s} is out of range"));
    }
    Ok((Some(n), day))
}

fn weekday_code(d: &str) -> Option<Weekday> {
    Some(match d {
        "MO" => Weekday::Mon,
        "TU" => Weekday::Tue,
        "WE" => Weekday::Wed,
        "TH" => Weekday::Thu,
        "FR" => Weekday::Fri,
        "SA" => Weekday::Sat,
        "SU" => Weekday::Sun,
        _ => return None,
    })
}

/// A week day named in any common way: `Mon`, `monday`, `MO`, `Ma` is not
/// one (English only).
pub fn weekday_name(name: &str) -> Option<Weekday> {
    let n = name.trim().to_lowercase();
    let n = n.get(..2)?;
    weekday_code(&n.to_uppercase())
}

/// The rule a `Repeat` option names: `Daily`, `Weekdays`, `Weekly`,
/// `Every 2 weeks`, `Biweekly`, `Monthly`, `Monthly on the weekday`,
/// `Yearly`, or "every N days/weeks/months/years". `first` is the first
/// occurrence (a monthly rule on the weekday takes its week).
pub fn repeat_rule(option: &str, first: NaiveDate) -> Result<Rule, String> {
    let o = option.trim().to_lowercase();
    let has = |w: &str| o.contains(w);
    let n: Option<u32> = o
        .split(|c: char| !c.is_ascii_digit())
        .find(|s| !s.is_empty())
        .and_then(|s| s.parse().ok());
    let mut rule = if has("weekday") && !has("month") {
        let mut r = Rule::new(Freq::Weekly);
        r.by_day = [
            Weekday::Mon,
            Weekday::Tue,
            Weekday::Wed,
            Weekday::Thu,
            Weekday::Fri,
        ]
        .into_iter()
        .map(|d| (None, d))
        .collect();
        r
    } else if has("month") {
        let mut r = Rule::new(Freq::Monthly);
        if has("weekday") || has("week day") || has("day of the week") {
            r.by_day = vec![(Some(nth_in_month(first)), first.weekday())];
        }
        r
    } else if has("year") || has("annual") {
        Rule::new(Freq::Yearly)
    } else if has("fortnight") || has("biweekly") || has("bi-weekly") || has("other week") {
        let mut r = Rule::new(Freq::Weekly);
        r.interval = 2;
        r
    } else if has("week") {
        Rule::new(Freq::Weekly)
    } else if has("day") || has("daily") {
        Rule::new(Freq::Daily)
    } else {
        return Err(format!(
            "Repeat {option:?} is not one Atrium knows; use Daily, Weekdays, Weekly, Every 2 weeks, Monthly, Monthly on the weekday or Yearly, or a Rule"
        ));
    };
    if let Some(n) = n.filter(|n| *n > 0) {
        rule.interval = n.min(1000);
    }
    Ok(rule)
}

/// Which `first.weekday()` of its month `first` is: 1–4, or -1 for a
/// fifth (the last).
fn nth_in_month(first: NaiveDate) -> i32 {
    let n = (first.day() as i32 - 1) / 7 + 1;
    if n >= 5 { -1 } else { n }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    fn dates(rule: &str, first: &str, to: &str) -> Vec<String> {
        Rule::parse(rule)
            .unwrap()
            .dates(d(first), d(first), d(to))
            .iter()
            .map(NaiveDate::to_string)
            .collect()
    }

    #[test]
    fn weekly_rules() {
        // Every Monday, from a Monday.
        assert_eq!(
            dates("FREQ=WEEKLY", "2026-11-16", "2026-12-07"),
            ["2026-11-16", "2026-11-23", "2026-11-30", "2026-12-07"]
        );
        // Every other Friday.
        assert_eq!(
            dates("FREQ=WEEKLY;INTERVAL=2", "2026-11-13", "2026-12-31"),
            ["2026-11-13", "2026-11-27", "2026-12-11", "2026-12-25"]
        );
        // Two days a week; the first occurrence counts though it is a Tuesday.
        assert_eq!(
            dates("FREQ=WEEKLY;BYDAY=MO,WE", "2026-11-17", "2026-11-25"),
            ["2026-11-17", "2026-11-18", "2026-11-23", "2026-11-25"]
        );
        assert_eq!(
            dates("RRULE:FREQ=WEEKLY;COUNT=3", "2026-11-16", "2027-01-01"),
            ["2026-11-16", "2026-11-23", "2026-11-30"]
        );
        assert_eq!(
            dates(
                "FREQ=WEEKLY;UNTIL=20261130T235959Z",
                "2026-11-16",
                "2027-01-01"
            ),
            ["2026-11-16", "2026-11-23", "2026-11-30"]
        );
    }

    #[test]
    fn daily_monthly_and_yearly_rules() {
        assert_eq!(
            dates("FREQ=DAILY;INTERVAL=3", "2026-11-28", "2026-12-06"),
            ["2026-11-28", "2026-12-01", "2026-12-04"]
        );
        // The 31st skips months without one.
        assert_eq!(
            dates("FREQ=MONTHLY", "2026-10-31", "2027-03-31"),
            ["2026-10-31", "2026-12-31", "2027-01-31", "2027-03-31"]
        );
        // The second Tuesday, and the last Friday.
        assert_eq!(
            dates("FREQ=MONTHLY;BYDAY=2TU", "2026-11-10", "2027-01-31"),
            ["2026-11-10", "2026-12-08", "2027-01-12"]
        );
        assert_eq!(
            dates("FREQ=MONTHLY;BYDAY=-1FR", "2026-11-27", "2027-01-31"),
            ["2026-11-27", "2026-12-25", "2027-01-29"]
        );
        assert_eq!(
            dates("FREQ=MONTHLY;BYMONTHDAY=-1", "2027-01-31", "2027-04-30"),
            ["2027-01-31", "2027-02-28", "2027-03-31", "2027-04-30"]
        );
        assert_eq!(
            dates("FREQ=YEARLY", "2024-02-29", "2029-12-31"),
            ["2024-02-29", "2028-02-29"]
        );
        // Within named months, a numbered day counts in the month.
        assert_eq!(
            dates(
                "FREQ=YEARLY;BYMONTH=3,9;BYDAY=-1FR",
                "2026-03-27",
                "2027-12-31"
            ),
            ["2026-03-27", "2026-09-25", "2027-03-26", "2027-09-24"]
        );
    }

    #[test]
    fn a_window_counts_from_the_first_occurrence() {
        let r = Rule::parse("FREQ=WEEKLY;COUNT=4").unwrap();
        let got = r.dates(d("2026-11-02"), d("2026-11-16"), d("2027-01-01"));
        assert_eq!(got, [d("2026-11-16"), d("2026-11-23")]);
    }

    #[test]
    fn unsupported_or_bad_rules_say_why() {
        for (rule, want) in [
            ("FREQ=HOURLY", "FREQ=HOURLY"),
            ("FREQ=MONTHLY;BYSETPOS=-1", "BYSETPOS"),
            ("INTERVAL=2", "no FREQ"),
            ("FREQ=WEEKLY;BYDAY=2TU", "numbered days"),
            ("FREQ=WEEKLY;BYDAY=XX", "BYDAY=XX"),
            ("FREQ=WEEKLY;COUNT=2;UNTIL=20270101", "not both"),
            ("FREQ=YEARLY;BYDAY=MO", "need BYMONTH"),
            ("FREQ=YEARLY;BYDAY=2MO", "need BYMONTH"),
            ("FREQ=YEARLY;BYMONTHDAY=1", "need BYMONTH"),
            ("FREQ=WEEKLY;BYMONTHDAY=1", "does not go with"),
        ] {
            let e = Rule::parse(rule).unwrap_err();
            assert!(e.contains(want), "{rule}: {e}");
        }
    }

    #[test]
    fn rules_print_as_rrule() {
        for r in [
            "FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,TH",
            "FREQ=MONTHLY;BYDAY=-1FR;COUNT=3",
            "FREQ=YEARLY;BYMONTH=3;BYMONTHDAY=1;UNTIL=20300101",
        ] {
            assert_eq!(Rule::parse(r).unwrap().to_rrule(), r);
        }
    }

    #[test]
    fn repeat_options_people_write() {
        let first = d("2026-11-10"); // the second Tuesday
        let rule = |o: &str| repeat_rule(o, first).unwrap().to_rrule();
        assert_eq!(rule("Daily"), "FREQ=DAILY");
        assert_eq!(rule("Every weekday"), "FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR");
        assert_eq!(rule("Weekly"), "FREQ=WEEKLY");
        assert_eq!(rule("Every 2 weeks"), "FREQ=WEEKLY;INTERVAL=2");
        assert_eq!(rule("Biweekly"), "FREQ=WEEKLY;INTERVAL=2");
        assert_eq!(rule("Every 3 months"), "FREQ=MONTHLY;INTERVAL=3");
        assert_eq!(rule("Monthly on the weekday"), "FREQ=MONTHLY;BYDAY=2TU");
        assert_eq!(rule("Yearly"), "FREQ=YEARLY");
        assert!(
            repeat_rule("Sometimes", first)
                .unwrap_err()
                .contains("Weekly")
        );
        // A fifth weekday is the last one.
        assert_eq!(
            repeat_rule("Monthly (weekday)", d("2026-10-30"))
                .unwrap()
                .to_rrule(),
            "FREQ=MONTHLY;BYDAY=-1FR"
        );
        assert_eq!(weekday_name("Monday"), Some(Weekday::Mon));
        assert_eq!(weekday_name("th"), Some(Weekday::Thu));
        assert_eq!(weekday_name("x"), None);
    }
}
