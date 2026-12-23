use crate::*;
use jiff::{
    civil::Date,
    tz::{Offset, TimeZone},
};
pub fn school_zone() -> TimeZone {
    TimeZone::fixed(Offset::from_hours(8).unwrap())
}
pub fn parse_exam(value: &str) -> Option<(i64, i64, String)> {
    static DATE_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static CLOCK_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static RANGE_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static WEEKDAY_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();

    let date_re = DATE_RE.get_or_init(|| {
        regex::Regex::new(
            r"([0-9]{4})\s*(?:[-/.]|年)\s*([0-9]{1,2})\s*(?:[-/.]|月)\s*([0-9]{1,2})\s*日?",
        )
        .unwrap()
    });
    let clock =
        CLOCK_RE.get_or_init(|| regex::Regex::new(r"([0-9]{1,2})\s*[:：]\s*([0-9]{2})").unwrap());
    let range_re = RANGE_RE.get_or_init(|| {
        regex::Regex::new(
            r"[0-9]{1,2}\s*[:：]\s*[0-9]{2}(?:\s*(?:-|—|~|～|至)\s*[0-9]{1,2}\s*[:：]\s*[0-9]{2})?",
        )
        .unwrap()
    });
    let weekday = WEEKDAY_RE.get_or_init(|| {
        regex::Regex::new(r"[（(]\s*(?:星期|周)?[一二三四五六日天]\s*[)）]").unwrap()
    });

    let found = date_re.captures(value)?;
    let date = Date::new(
        found[1].parse().ok()?,
        found[2].parse().ok()?,
        found[3].parse().ok()?,
    )
    .ok()?;
    let tail = &value[found.get(0)?.end()..];
    let times: Vec<_> = clock
        .captures_iter(tail)
        .take(2)
        .filter_map(|m| {
            let h = m[1].parse::<i8>().ok()?;
            let min = m[2].parse::<i8>().ok()?;
            ((0..24).contains(&h) && (0..60).contains(&min)).then_some((h, min))
        })
        .collect();
    let &(hour, minute) = times.first()?;
    let start = date
        .at(hour, minute, 0, 0)
        .to_zoned(school_zone())
        .ok()?
        .timestamp()
        .as_second();
    let end = if let Some((h, m)) = times.get(1) {
        let t = date
            .at(*h, *m, 0, 0)
            .to_zoned(school_zone())
            .ok()?
            .timestamp()
            .as_second();
        if t <= start { t + 86400 } else { t }
    } else {
        start + 7200
    };
    let location = range_re.replace(tail, " ");
    let location = weekday.replace_all(&location, " ");
    let location = location
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches([' ', '-', '—', '~', '～', '至', '，', ','])
        .to_string();
    Some((start, end, location))
}
pub fn current_week(weeks: &[AcademicWeek], now: i64) -> Option<(String, u8)> {
    let today = jiff::Timestamp::from_second(now)
        .ok()?
        .to_zoned(school_zone())
        .date();
    weeks
        .iter()
        .filter_map(|w| {
            let start = w.monday.parse::<Date>().ok()?;
            let end = start.checked_add(jiff::Span::new().days(7)).ok()?;
            (today >= start && today < end).then(|| (w.term.clone(), w.week))
        })
        .next()
}
/// Anchor the calendar to the cached course snapshot, including between teaching weeks.
pub fn term_at(weeks: &[AcademicWeek], fetched_at: i64) -> Option<&str> {
    let date = jiff::Timestamp::from_second(fetched_at)
        .ok()?
        .to_zoned(school_zone())
        .date();
    let parsed: Vec<(Date, &str)> = weeks
        .iter()
        .filter_map(|w| Some((w.monday.parse::<Date>().ok()?, w.term.as_str())))
        .collect();
    // 1. Inside an active teaching week.
    if let Some((_, term)) = parsed.iter().find(|(monday, _)| {
        monday
            .checked_add(jiff::Span::new().days(7))
            .is_ok_and(|end| date >= *monday && date < end)
    }) {
        return Some(*term);
    }
    // 2. Between terms: if an upcoming term exists and the previous term has ended
    //    (more than 7 days past its last week), prefer the nearest upcoming term.
    let latest_past = parsed
        .iter()
        .filter(|(monday, _)| *monday <= date)
        .max_by_key(|(monday, _)| *monday)
        .copied();
    let earliest_future = parsed
        .iter()
        .filter(|(monday, _)| *monday > date)
        .min_by_key(|(monday, _)| *monday)
        .copied();
    match (latest_past, earliest_future) {
        (Some((past_mon, past_term)), Some((future_mon, future_term))) => {
            if past_term == future_term {
                Some(past_term)
            } else {
                // Previous term ended if date is >= past_mon + 7d.
                let prev_ended = past_mon
                    .checked_add(jiff::Span::new().days(7))
                    .is_ok_and(|end| date >= end);
                if prev_ended {
                    let days_since = (date - past_mon).get_days();
                    let days_until = (future_mon - date).get_days();
                    if days_until <= days_since {
                        Some(future_term)
                    } else {
                        Some(past_term)
                    }
                } else {
                    Some(past_term)
                }
            }
        }
        (Some((_, past_term)), None) => Some(past_term),
        (None, Some((_, future_term))) => Some(future_term),
        (None, None) => None,
    }
}
fn escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace(',', "\\,")
        .replace(';', "\\;")
        .replace('\r', "")
}
pub fn fold(s: &str) -> String {
    let mut out = String::new();
    let mut count = 0;
    for c in s.chars() {
        if count + c.len_utf8() > 75 {
            out.push_str("\r\n ");
            count = 1;
        }
        out.push(c);
        count += c.len_utf8();
    }
    out.push_str("\r\n");
    out
}
fn stable_uid_hash(parts: &[&str]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for part in parts {
        for byte in part.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}
/// Emit each actual occurrence; explicit dates preserve holiday / shifted week mapping.
pub fn ics(
    courses: &[Course],
    exams: &[Exam],
    weeks: &[AcademicWeek],
    range: std::ops::RangeInclusive<u8>,
    now: i64,
) -> Result<String> {
    let mut lines = vec![
        "BEGIN:VCALENDAR".into(),
        "VERSION:2.0".into(),
        "PRODID:-//BJTU campus//Linux CLI//ZH".into(),
        "CALSCALE:GREGORIAN".into(),
    ];
    let stamp = jiff::Timestamp::from_second(now)
        .map_err(|_| Error::Malformed("timestamp"))?
        .strftime("%Y%m%dT%H%M%SZ")
        .to_string();
    let parsed_weeks: Vec<(&AcademicWeek, Date)> = weeks
        .iter()
        .filter(|w| range.contains(&w.week))
        .map(|w| {
            let monday = w
                .monday
                .parse::<Date>()
                .map_err(|_| Error::Malformed("week date"))?;
            Ok((w, monday))
        })
        .collect::<Result<_>>()?;
    for c in courses {
        let weekday = c.weekday();
        if !(1..=7).contains(&weekday) {
            continue;
        }
        let (a, b) = c.time_range(true).ok_or(Error::Malformed("course slot"))?;
        let loc_idx = c.location_index.to_string();
        let mask_str = c.weeks_mask.to_string();
        let uid_hash = stable_uid_hash(&[&c.course_code, &loc_idx, &mask_str, &c.place, &c.name]);
        for &(w, monday) in &parsed_weeks {
            if !c.in_week(w.week) {
                continue;
            }
            let date = monday
                .checked_add(jiff::Span::new().days(weekday as i64 - 1))
                .map_err(|_| Error::Malformed("course date"))?;
            let ts = |minute: u16| -> Result<String> {
                let z = date
                    .at((minute / 60) as i8, (minute % 60) as i8, 0, 0)
                    .to_zoned(school_zone())
                    .map_err(|_| Error::Malformed("course time"))?;
                Ok(z.timestamp().strftime("%Y%m%dT%H%M%SZ").to_string())
            };
            lines.extend([
                "BEGIN:VEVENT".into(),
                format!("UID:c-{uid_hash:016x}-{}-{}@campus.bjtu", w.term, w.week),
                format!("DTSTAMP:{stamp}"),
                format!("DTSTART:{}", ts(a)?),
                format!("DTEND:{}", ts(b)?),
                format!("SUMMARY:{}", escape(&c.name)),
                format!("LOCATION:{}", escape(&c.place)),
                format!("DESCRIPTION:{}", escape(&c.teacher)),
                "END:VEVENT".into(),
            ]);
        }
    }
    for e in exams {
        if let Some(start) = e.starts_at {
            let ts = |t| {
                jiff::Timestamp::from_second(t)
                    .map(|v| v.strftime("%Y%m%dT%H%M%SZ").to_string())
                    .map_err(|_| Error::Malformed("exam timestamp"))
            };
            let uid_hash = stable_uid_hash(&[&e.course_name, &e.exam_type]);
            lines.extend([
                "BEGIN:VEVENT".into(),
                format!("UID:exam-{uid_hash:016x}-{start}@campus.bjtu"),
                format!("DTSTAMP:{stamp}"),
                format!("DTSTART:{}", ts(start)?),
                format!("DTEND:{}", ts(e.ends_at.unwrap_or(start + 7200))?),
                format!("SUMMARY:{}", escape(&format!("考试：{}", e.course_name))),
                format!("LOCATION:{}", escape(e.location.as_deref().unwrap_or(""))),
                "END:VEVENT".into(),
            ]);
        }
    }
    lines.push("END:VCALENDAR".into());
    Ok(lines.iter().map(|s| fold(s)).collect())
}
#[cfg(test)]
mod tests {
    use super::*;
    proptest::proptest! {#[test]fn folded_utf8_valid(s in ".*"){let v=fold(&s.replace(['\n','\r'],""));for l in v.split("\r\n"){proptest::prop_assert!(l.len()<=75);} }}
    #[test]
    fn escaped() {
        assert_eq!(escape("a,b;c\n"), "a\\,b\\;c\\n");
    }
}
