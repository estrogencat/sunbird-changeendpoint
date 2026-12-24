//! ISO 8601 times, as Fluxer writes them, without a date library.

use std::time::{SystemTime, UNIX_EPOCH};

const DAY: i64 = 86_400;

/// Milliseconds since 1970, now.
#[must_use]
pub fn now_ms() -> u64 {
   SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

/// `2026-12-24T12:00:00.000Z`, with or without fraction and offset, as
/// milliseconds since 1970.
#[must_use]
pub fn unix_ms(text: &str) -> Option<u64> {
   let number = |from: usize, to: usize| -> Option<i64> {
      let part = text.get(from..to)?;
      part.bytes().all(|byte| byte.is_ascii_digit()).then(|| part.parse().ok())?
   };
   let is = |at: usize, allowed: &[u8]| text.as_bytes().get(at).is_some_and(|byte| allowed.contains(byte));
   if !(is(4, b"-") && is(7, b"-") && is(10, b"Tt ") && is(13, b":") && is(16, b":")) {
      return None;
   }
   let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
   let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
   if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
      return None;
   }
   let mut rest = text.get(19..)?;
   let mut millis = 0;
   if let Some(fraction) = rest.strip_prefix('.') {
      let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
      let padded = format!("{:0<3.3}", &fraction[..digits]);
      millis = padded.parse().ok()?;
      rest = &fraction[digits..];
   }
   let seconds = days_from_civil(year, month, day) * DAY + hour * 3600 + minute * 60 + second - offset(rest)?;
   u64::try_from(seconds * 1000 + millis).ok()
}

/// The seconds a `Z`, `+01:00` or `-0530` at the end stands for.
fn offset(zone: &str) -> Option<i64> {
   if matches!(zone, "" | "Z" | "z") {
      return Some(0);
   }
   let sign = match zone.get(..1)? {
      "+" => 1,
      "-" => -1,
      _ => return None,
   };
   let digits: String = zone[1..].chars().filter(|&found| found != ':').collect();
   if digits.len() != 4 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
      return None;
   }
   let value: i64 = digits.parse().ok()?;
   Some(sign * (value / 100 * 3600 + value % 100 * 60))
}

/// `millis` since 1970 in Fluxer's own form.
#[must_use]
pub fn iso(millis: u64) -> String {
   // the last moment of the year 9999
   let millis = i64::try_from(millis.min(253_402_300_799_999)).unwrap_or(0);
   let seconds = millis / 1000;
   let (year, month, day) = civil_from_days(seconds / DAY);
   let in_day = seconds % DAY;
   format!(
      "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
      in_day / 3600,
      in_day / 60 % 60,
      in_day % 60,
      millis % 1000,
   )
}

const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
   let year = if month <= 2 { year - 1 } else { year };
   let era = year.div_euclid(400);
   let of_era = year - era * 400;
   let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
   era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

const fn civil_from_days(days: i64) -> (i64, i64, i64) {
   let days = days + 719_468;
   let era = days.div_euclid(146_097);
   let of_era = days - era * 146_097;
   let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
   let of_year = of_era - (365 * year + year / 4 - year / 100);
   let shifted = (5 * of_year + 2) / 153;
   let day = of_year - (153 * shifted + 2) / 5 + 1;
   let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
   (year + era * 400 + (month <= 2) as i64, month, day)
}

#[cfg(test)]
mod tests {
   use super::{iso, unix_ms};

   #[test]
   fn reads_and_writes_times() {
      assert_eq!(unix_ms("1970-01-01T00:00:00Z"), Some(0));
      assert_eq!(unix_ms("2026-01-01T00:00:00.000Z"), Some(1_767_225_600_000));
      assert_eq!(unix_ms("2024-02-29T23:59:59.5+00:00"), Some(1_709_251_199_500));
      assert_eq!(unix_ms("2026-01-01T01:30:00.123456+01:30"), Some(1_767_225_600_123));
      assert_eq!(unix_ms("2025-12-31T23:00:00-0100"), Some(1_767_225_600_000));
      for millis in [0, 951_782_400_000, 1_767_225_600_123, 4_102_444_799_999] {
         assert_eq!(unix_ms(&iso(millis)), Some(millis));
      }
      assert_eq!(iso(1_767_225_600_000), "2026-01-01T00:00:00.000Z");
   }

   #[test]
   fn refuses_what_is_no_time() {
      for text in ["", "soon", "2026-13-01T00:00:00Z", "2026-01-01", "2026-01-01T00:00:00+1", "ñ026-01-01T00:00:00Z", "1969-01-01T00:00:00Z"] {
         assert_eq!(unix_ms(text), None, "{text}");
      }
      assert!(iso(u64::MAX).starts_with("9999-12-31"));
   }
}
