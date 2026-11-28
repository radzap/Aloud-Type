//! Wall-clock time as the user sees it: the Windows local time zone, with
//! daylight saving applied. Use this for anything a person reads (log file
//! names and log lines); keep `Instant` for durations.
use std::fmt;

/// A local calendar date and time to the millisecond.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub millis: u16,
}

impl LocalTime {
    /// The current local time.
    pub fn now() -> Self {
        imp::now()
    }

    /// `YYYYMMDD`, for file names.
    pub fn date_stamp(&self) -> String {
        format!("{:04}{:02}{:02}", self.year, self.month, self.day)
    }
}

/// `YYYY-MM-DD HH:MM:SS.mmm`
impl fmt::Display for LocalTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
            self.year, self.month, self.day, self.hour, self.minute, self.second, self.millis
        )
    }
}

#[cfg(windows)]
mod imp {
    use super::LocalTime;

    /// Win32 `SYSTEMTIME`.
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        millis: u16,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(out: *mut SystemTime);
    }

    pub fn now() -> LocalTime {
        let mut t = SystemTime::default();
        // SAFETY: GetLocalTime only writes a SYSTEMTIME to the pointer it is given.
        unsafe { GetLocalTime(&mut t) };
        LocalTime {
            year: t.year,
            month: t.month as u8,
            day: t.day as u8,
            hour: t.hour as u8,
            minute: t.minute as u8,
            second: t.second as u8,
            millis: t.millis,
        }
    }
}

/// Off Windows (tests and tooling only) there is no time zone database to
/// hand without a dependency, so this falls back to UTC.
#[cfg(not(windows))]
mod imp {
    use super::LocalTime;
    use std::time::{SystemTime, UNIX_EPOCH};

    pub fn now() -> LocalTime {
        let d = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let secs = d.as_secs();
        let (year, month, day) = civil_from_days((secs / 86_400) as i64);
        let tod = secs % 86_400;
        LocalTime {
            year: year as u16,
            month,
            day,
            hour: (tod / 3600) as u8,
            minute: (tod / 60 % 60) as u8,
            second: (tod % 60) as u8,
            millis: d.subsec_millis() as u16,
        }
    }

    /// Days since 1970-01-01 to (year, month, day). Howard Hinnant's algorithm.
    fn civil_from_days(z: i64) -> (i64, u8, u8) {
        let z = z + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
        let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
        (yoe + era * 400 + i64::from(m <= 2), m, d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_as_date_time_with_millis() {
        let t = LocalTime {
            year: 2026,
            month: 3,
            day: 9,
            hour: 7,
            minute: 5,
            second: 4,
            millis: 21,
        };
        assert_eq!(t.to_string(), "2026-03-09 07:05:04.021");
        assert_eq!(t.date_stamp(), "20260309");
    }

    #[test]
    fn now_is_a_plausible_calendar_time() {
        let t = LocalTime::now();
        assert!(t.year >= 2024);
        assert!((1..=12).contains(&t.month) && (1..=31).contains(&t.day));
        assert!(t.hour < 24 && t.minute < 60 && t.second < 61 && t.millis < 1000);
    }
}
