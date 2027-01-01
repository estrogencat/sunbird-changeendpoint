//! Calendar math on milliseconds since the Unix epoch, so the plugin needs no
//! date crate. Local days come from the host's UTC offset at a moment.

pub const DAY_MS: i64 = 86_400_000;

/// Year, month (1 to 12) and day (1 to 31) of `days` since 1970-01-01, by
/// Howard Hinnant's `civil_from_days`.
pub fn civil(days: i64) -> (i64, u32, u32) {
   let z = days + 719_468;
   let era = z.div_euclid(146_097);
   let doe = z.rem_euclid(146_097);
   let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
   let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
   let mp = (5 * doy + 2) / 153;
   let day = doy - (153 * mp + 2) / 5 + 1;
   let month = if mp < 10 { mp + 3 } else { mp - 9 };
   let year = yoe + era * 400 + i64::from(month <= 2);
   (
      year,
      u32::try_from(month).unwrap_or(1),
      u32::try_from(day).unwrap_or(1),
   )
}

/// `days` since 1970-01-01 as `YYYY-MM-DD`.
pub fn date(days: i64) -> String {
   let (year, month, day) = civil(days);
   format!("{year:04}-{month:02}-{day:02}")
}

/// The weekday of `days` since 1970-01-01, which was a Thursday.
pub fn weekday(days: i64) -> &'static str {
   const NAMES: [&str; 7] = [
      "Thursday",
      "Friday",
      "Saturday",
      "Sunday",
      "Monday",
      "Tuesday",
      "Wednesday",
   ];
   NAMES[usize::try_from(days.rem_euclid(7)).unwrap_or(0)]
}

/// `seconds` as a short duration, like `1h 05m`, `12m 30s` or `45s`.
pub fn short(seconds: u64) -> String {
   let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
   if hours > 0 {
      format!("{hours}h {minutes:02}m")
   } else if minutes > 0 {
      format!("{minutes}m {seconds:02}s")
   } else {
      format!("{seconds}s")
   }
}

/// `seconds` as a clock, like `4:59` or `1:04:59`.
pub fn clock(seconds: u64) -> String {
   let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
   if hours > 0 {
      format!("{hours}:{minutes:02}:{seconds:02}")
   } else {
      format!("{minutes}:{seconds:02}")
   }
}

/// `minutes` in words, like `45 minutes`, `1 hour` or `90 minutes`.
pub fn minutes(minutes: u64) -> String {
   if minutes < 60 || minutes % 60 != 0 {
      return format!("{minutes} minute{}", if minutes == 1 { "" } else { "s" });
   }
   let hours = minutes / 60;
   format!("{hours} hour{}", if hours == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn dates() {
      assert_eq!(date(0), "1970-01-01");
      assert_eq!(weekday(0), "Thursday");
      // 2026-12-16 is a Wednesday.
      assert_eq!(date(20_803), "2026-12-16");
      assert_eq!(weekday(20_803), "Wednesday");
      assert_eq!(date(11_016), "2000-02-29");
   }

   #[test]
   fn durations() {
      assert_eq!(short(45), "45s");
      assert_eq!(short(750), "12m 30s");
      assert_eq!(short(3900), "1h 05m");
      assert_eq!(clock(299), "4:59");
      assert_eq!(clock(3899), "1:04:59");
      assert_eq!(minutes(1), "1 minute");
      assert_eq!(minutes(120), "2 hours");
      assert_eq!(minutes(90), "90 minutes");
   }
}
