//! Optional diagnostic log. Off by default: no file is created unless the
//! `--verbose` command-line flag is present. The API cannot carry audio or
//! dictated text: events hold only fixed labels and numbers.
use crate::{Fs, LocalTime};
use std::path::{Path, PathBuf};

pub const VERBOSE_FLAG: &str = "--verbose";
/// Log files are named `YYYYMMDD_aloud-type.log`, by the local date the logger was created.
pub const LOG_FILE_NAME: &str = "aloud-type.log";

/// `YYYYMMDD_aloud-type.log` for the given local date.
pub fn log_file_name(t: &LocalTime) -> String {
    format!("{}_{LOG_FILE_NAME}", t.date_stamp())
}

/// True when the command line asks for the verbose log.
pub fn verbose_requested<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter().any(|a| a.as_ref() == VERBOSE_FLAG)
}

/// A loggable event. Free-form strings are deliberately impossible: labels are
/// `&'static str` literals and details are numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Event {
    pub label: &'static str,
    /// Optional numeric detail such as a platform error code or a count.
    pub code: Option<i64>,
}

impl Event {
    pub const fn new(label: &'static str) -> Self {
        Self { label, code: None }
    }
    pub const fn with_code(label: &'static str, code: i64) -> Self {
        Self {
            label,
            code: Some(code),
        }
    }
}

pub struct Logger<F: Fs> {
    fs: F,
    path: Option<PathBuf>,
    now: fn() -> LocalTime,
}

impl<F: Fs> Logger<F> {
    /// `dir` is the app data folder. Without the verbose flag the logger is
    /// inert and never touches the file system.
    pub fn new(fs: F, dir: &Path, verbose: bool) -> Self {
        Self::with_clock(fs, dir, verbose, LocalTime::now)
    }

    /// As [`Logger::new`], reading local time from `now` (for tests).
    pub fn with_clock(fs: F, dir: &Path, verbose: bool, now: fn() -> LocalTime) -> Self {
        Self {
            fs,
            path: verbose.then(|| dir.join(log_file_name(&now()))),
            now,
        }
    }

    /// The file this logger appends to, when enabled.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn enabled(&self) -> bool {
        self.path.is_some()
    }

    /// Appends one line `<local time> t=<ms> <label>[ code=<n>]`, where `ms`
    /// is the app clock (milliseconds since start). Failures are ignored:
    /// logging must never disturb a Dictation.
    pub fn log(&self, at_ms: u64, e: Event) {
        let Some(path) = &self.path else { return };
        let at = (self.now)();
        let line = match e.code {
            Some(c) => format!(
                "{at} t={at_ms} {} code={c}
",
                e.label
            ),
            None => format!(
                "{at} t={at_ms} {}
",
                e.label
            ),
        };
        if let Some(dir) = path.parent() {
            let _ = self.fs.create_dir_all(dir);
        }
        let _ = self.fs.append(path, line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StdFs;

    #[test]
    fn flag_is_recognised_only_when_present() {
        assert!(!verbose_requested(["aloud-type.exe"]));
        assert!(verbose_requested(["aloud-type.exe", "--verbose"]));
        assert!(!verbose_requested(["aloud-type.exe", "--verbosee"]));
    }

    #[test]
    fn no_file_or_folder_is_created_without_the_flag() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("AloudType");
        let log = Logger::new(StdFs, &app, false);
        assert!(!log.enabled());
        log.log(1, Event::new("dictation started"));
        log.log(2, Event::with_code("microphone error", 5));
        assert!(!app.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    fn fixed() -> LocalTime {
        LocalTime {
            year: 2026,
            month: 11,
            day: 28,
            hour: 14,
            minute: 3,
            second: 21,
            millis: 7,
        }
    }

    #[test]
    fn with_the_flag_events_are_appended_as_labels_and_numbers_only() {
        let dir = tempfile::tempdir().unwrap();
        let log = Logger::with_clock(StdFs, dir.path(), true, fixed);
        log.log(10, Event::new("dictation started"));
        log.log(25, Event::with_code("microphone error", -2147024891));
        let text = std::fs::read_to_string(log.path().unwrap()).unwrap();
        assert_eq!(
            text,
            concat!(
                "2026-11-28 14:03:21.007 t=10 dictation started\n",
                "2026-11-28 14:03:21.007 t=25 microphone error code=-2147024891\n",
            )
        );
    }

    #[test]
    fn a_second_logger_appends_to_the_same_days_file() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("AloudType");
        Logger::with_clock(StdFs, &app, true, fixed).log(1, Event::new("start"));
        Logger::with_clock(StdFs, &app, true, fixed).log(2, Event::new("again"));
        let text = std::fs::read_to_string(app.join("20261128_aloud-type.log")).unwrap();
        assert_eq!(
            text,
            "2026-11-28 14:03:21.007 t=1 start\n2026-11-28 14:03:21.007 t=2 again\n"
        );
        assert!(!app.join("20261128_aloud-type.log.tmp").exists());
    }

    #[test]
    fn the_real_logger_names_its_file_by_todays_local_date() {
        let dir = tempfile::tempdir().unwrap();
        let log = Logger::new(StdFs, dir.path(), true);
        let name = log
            .path()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert_eq!(name, log_file_name(&LocalTime::now()));
    }
}
