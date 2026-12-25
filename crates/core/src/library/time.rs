//! The timestamp formats the server sends, to Unix seconds.

use crate::schedule::days_since_epoch;

/// `2027-01-21T10:20:30.000Z`, or with a `+07:00` offset.
pub(crate) fn unix_seconds(text: &str) -> Option<u64> {
    let number = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = text.get(range)?;
        part.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let rest = text.get(19..)?;
    let rest = rest
        .strip_prefix('.')
        .map_or(rest, |r| r.trim_start_matches(|c: char| c.is_ascii_digit()));
    let offset = match rest.chars().next() {
        Some('Z') | None => 0,
        Some(sign @ ('+' | '-')) => {
            let hours: i64 = rest.get(1..3)?.parse().ok()?;
            let minutes: i64 = rest.get(rest.len().checked_sub(2)?..)?.parse().ok()?;
            let seconds = hours * 3600 + minutes * 60;
            if sign == '+' { seconds } else { -seconds }
        }
        Some(_) => return None,
    };
    let days = days_since_epoch(year as i32, month as u8, day as u8);
    u64::try_from(days * 86_400 + hour * 3600 + minute * 60 + second - offset).ok()
}

/// The `Date` of an answer: `Sun, 06 Nov 1994 08:49:37 GMT`.
pub(crate) fn http_date(text: &str) -> Option<i64> {
    const MONTHS: &str = "JanFebMarAprMayJunJulAugSepOctNovDec";
    let parts: Vec<&str> = text.split([' ', ':']).collect();
    let [_, day, month, year, hour, minute, second, "GMT"] = parts[..] else {
        return None;
    };
    let month = MONTHS
        .find(month)
        .filter(|at| month.len() == 3 && at % 3 == 0)?
        / 3
        + 1;
    let day = day.parse().ok().filter(|d| (1..=31).contains(d))?;
    let year = year.parse().ok().filter(|y| (1970..=9999).contains(y))?;
    let [hour, minute, second] = [hour, minute, second].map(|t| t.parse::<u8>().ok());
    let time = i64::from(hour?) * 3600 + i64::from(minute?) * 60 + i64::from(second?);
    Some(days_since_epoch(year, month as u8, day) * 86_400 + time)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_date_of_an_answer() {
        for (text, wanted) in [
            ("Sun, 06 Nov 1994 08:49:37 GMT", Some(784_111_777)),
            ("Thu, 01 Jan 1970 00:00:00 GMT", Some(0)),
            ("Sun, 06 anF 1994 08:49:37 GMT", None),
            ("Sunday, 06-Nov-94 08:49:37 GMT", None),
            ("", None),
        ] {
            assert_eq!(http_date(text), wanted, "{text}");
        }
    }

    #[test]
    fn reads_server_timestamps() {
        for (text, wanted) in [
            ("1970-01-01T00:00:00Z", Some(0)),
            ("2027-01-21T00:00:00.000Z", Some(1_800_489_600)),
            ("2027-01-21T07:00:00+07:00", Some(1_800_489_600)),
            ("2024-02-29T12:30:05Z", Some(1_709_209_805)),
            ("besok", None),
            ("2027-13-01T00:00:00Z", None),
        ] {
            assert_eq!(unix_seconds(text), wanted, "{text}");
        }
    }
}
