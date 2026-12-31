//! Calendar times in the computer's own time zone. The service sends and
//! receives UTC, so every conversion for the calendar happens here.
use jiff::{
    Span, Timestamp, Zoned,
    civil::{Date, DateTime, Time},
    tz::TimeZone,
};

pub(super) fn today() -> Date {
    Zoned::now().date()
}

pub(super) fn plus_days(date: Date, days: i64) -> Date {
    date.checked_add(Span::new().days(days)).unwrap_or(date)
}

pub(super) fn local(text: &str) -> Option<Zoned> {
    in_zone(text, TimeZone::system())
}

fn in_zone(text: &str, zone: TimeZone) -> Option<Zoned> {
    Some(text.parse::<Timestamp>().ok()?.to_zoned(zone))
}

/// The first day an event covers. An all-day event made in another time zone
/// starts away from midnight here, so take the nearest day.
pub(super) fn first_day(start: &str, all_day: bool) -> Option<Date> {
    day(local(start)?, all_day)
}

fn day(time: Zoned, all_day: bool) -> Option<Date> {
    if all_day {
        return Some(
            time.datetime()
                .checked_add(Span::new().hours(12))
                .ok()?
                .date(),
        );
    }
    Some(time.date())
}

pub(super) fn day_label(date: Date, today: Date) -> String {
    let name = date.strftime("%a %-d %b %Y").to_string();
    if date == today {
        format!("Today · {name}")
    } else if date == plus_days(today, 1) {
        format!("Tomorrow · {name}")
    } else {
        name
    }
}

/// Times only, for a list that already shows the day.
pub(super) fn hours(start: &str, end: &str, all_day: bool) -> String {
    if all_day {
        return "All day".into();
    }
    match (local(start), local(end)) {
        (Some(start), Some(end)) if start.date() == end.date() => {
            format!("{} – {}", start.strftime("%H:%M"), end.strftime("%H:%M"))
        }
        (Some(start), Some(end)) => format!(
            "{} – {}",
            start.strftime("%H:%M"),
            end.strftime("%-d %b %H:%M")
        ),
        _ => "Time unavailable".into(),
    }
}

/// Day and times together.
pub(super) fn full(start: &str, end: &str, all_day: bool) -> String {
    let Some(first) = first_day(start, all_day) else {
        return "Time unavailable".into();
    };
    let last = first_day(end, true)
        .filter(|_| all_day)
        .map(|end| plus_days(end, -1))
        .filter(|last| *last > first);
    let label = first.strftime("%a %-d %b %Y");
    match last {
        Some(last) => format!("{label} – {} · All day", last.strftime("%a %-d %b %Y")),
        None => format!("{label} · {}", hours(start, end, all_day)),
    }
}

/// UTC without an offset, as calendar ranges expect.
pub(super) fn utc(time: DateTime) -> Option<String> {
    let time = time.to_zoned(TimeZone::system()).ok()?;
    Some(
        time.with_time_zone(TimeZone::UTC)
            .strftime("%Y-%m-%dT%H:%M:%S")
            .to_string(),
    )
}

pub(super) fn midnight(date: Date) -> Option<String> {
    utc(date.at(0, 0, 0, 0))
}

/// Typed times: 9, 9:30, 0930 or 14.30.
pub(super) fn read_time(text: &str) -> Option<Time> {
    let text = text.trim().replace(['.', '：'], ":");
    let (hour, minute) = match text.split_once(':') {
        Some((hour, minute)) if minute.len() == 2 => (hour, minute),
        Some(_) => return None,
        None if text.len() > 2 && text.is_char_boundary(text.len() - 2) => {
            text.split_at(text.len() - 2)
        }
        None => (text.as_str(), "0"),
    };
    let digits = |part: &str| {
        (1..=2)
            .contains(&part.len())
            .then(|| part.bytes().all(|b| b.is_ascii_digit()))
            .filter(|ok| *ok)
            .and_then(|_| part.parse::<i8>().ok())
    };
    Time::new(digits(hour)?, digits(minute)?, 0, 0).ok()
}

/// Typed dates: 2026-12-28, 2026/12/28 or 12/28 in the nearest coming year.
pub(super) fn read_date(text: &str, today: Date) -> Option<Date> {
    let text = text.trim().replace(['/', '.'], "-");
    let parts: Vec<i16> = text
        .split('-')
        .map(|part| part.parse().ok())
        .collect::<Option<_>>()?;
    match parts[..] {
        [year, month, day] => Date::new(year, month.try_into().ok()?, day.try_into().ok()?).ok(),
        [month, day] => {
            let (month, day) = (month.try_into().ok()?, day.try_into().ok()?);
            Date::new(today.year(), month, day)
                .ok()
                .filter(|date| *date >= today)
                .or_else(|| Date::new(today.year() + 1, month, day).ok())
        }
        _ => None,
    }
}

/// The name Exchange uses for this computer's zone. An invitation then shows
/// the organizer's zone. Unlisted zones fall back to UTC with the same instant.
pub(super) fn exchange_zone() -> Option<&'static str> {
    let zone = TimeZone::system();
    Some(match zone.iana_name()? {
        "Asia/Taipei" => "Taipei Standard Time",
        "Asia/Tokyo" => "Tokyo Standard Time",
        "Asia/Seoul" => "Korea Standard Time",
        "Asia/Shanghai" | "Asia/Hong_Kong" | "Asia/Macau" => "China Standard Time",
        "Asia/Singapore" | "Asia/Kuala_Lumpur" => "Singapore Standard Time",
        "Asia/Bangkok" | "Asia/Ho_Chi_Minh" | "Asia/Jakarta" => "SE Asia Standard Time",
        "Asia/Kolkata" => "India Standard Time",
        "Asia/Dubai" => "Arabian Standard Time",
        "Asia/Riyadh" => "Arab Standard Time",
        "Europe/London" => "GMT Standard Time",
        "Europe/Paris" | "Europe/Madrid" | "Europe/Brussels" => "Romance Standard Time",
        "Europe/Berlin" | "Europe/Amsterdam" | "Europe/Rome" | "Europe/Zurich" => {
            "W. Europe Standard Time"
        }
        "America/New_York" | "America/Toronto" => "Eastern Standard Time",
        "America/Chicago" => "Central Standard Time",
        "America/Denver" => "Mountain Standard Time",
        "America/Los_Angeles" => "Pacific Standard Time",
        "Australia/Sydney" | "Australia/Melbourne" => "AUS Eastern Standard Time",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    #[test]
    fn times_follow_the_zone_and_all_day_events_keep_their_day() {
        let taipei = TimeZone::fixed(jiff::tz::offset(8));
        let start = in_zone("2026-12-28T02:00:00Z", taipei.clone()).unwrap();
        assert_eq!(start.strftime("%H:%M").to_string(), "10:00");
        // Made in Taipei, and made in UTC. Both are the 29th.
        for text in ["2026-12-28T16:00:00Z", "2026-12-29T00:00:00Z"] {
            let time = in_zone(text, taipei.clone()).unwrap();
            assert_eq!(day(time, true), Some(date(2026, 12, 29)));
        }
        let late = in_zone("2026-12-28T17:00:00Z", taipei).unwrap();
        assert_eq!(day(late, false), Some(date(2026, 12, 29)));
    }

    #[test]
    fn typed_times_and_dates_accept_common_forms_only() {
        let time = |text| read_time(text).map(|t| t.strftime("%H:%M").to_string());
        for (text, expected) in [
            ("9", "09:00"),
            ("9:30", "09:30"),
            ("1430", "14:30"),
            ("14：05", "14:05"),
        ] {
            assert_eq!(time(text).as_deref(), Some(expected));
        }
        for text in ["", "25:00", "9:5", "abc", "12:60", "早上"] {
            assert_eq!(time(text), None, "{text}");
        }
        let now = date(2026, 12, 28);
        assert_eq!(read_date("2027/1/5", now), Some(date(2027, 1, 5)));
        assert_eq!(read_date("1/5", now), Some(date(2027, 1, 5)));
        assert_eq!(read_date("12-28", now), Some(now));
        assert_eq!(read_date("2026-02-30", now), None);
        assert_eq!(read_date("soon", now), None);
    }

    #[test]
    fn labels_name_nearby_days() {
        let now = date(2026, 12, 28);
        assert_eq!(day_label(now, now), "Today · Mon 28 Dec 2026");
        assert!(day_label(plus_days(now, 1), now).starts_with("Tomorrow"));
        assert_eq!(day_label(plus_days(now, 2), now), "Wed 30 Dec 2026");
    }

    #[test]
    fn a_local_time_survives_the_round_trip_through_utc() {
        let time = date(2026, 12, 28).at(10, 30, 0, 0);
        let sent = utc(time).unwrap();
        assert_eq!(local(&format!("{sent}Z")).unwrap().datetime(), time);
    }
}
