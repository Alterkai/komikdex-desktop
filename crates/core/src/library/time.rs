//! The one timestamp format the server sends, to Unix seconds.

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
    // Days since 1970-01-01, after Howard Hinnant's `days_from_civil`.
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let of_era = year - era * 400;
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
    u64::try_from(days * 86_400 + hour * 3600 + minute * 60 + second - offset).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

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
