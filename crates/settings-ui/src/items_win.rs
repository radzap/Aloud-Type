//! Windows adapters for the Settings items: the HKCU Run key and the capture
//! device list. Only the platform crate tests exercise them headlessly.
use crate::items::{LoginItem, MicLister};
use aloud_type_platform_windows::audio::cpal_backend::CpalBackend;
use aloud_type_platform_windows::audio::session::Backend;
use aloud_type_platform_windows::autostart::{AutoStart, WinRunKey};
use std::io;

pub struct WinLogin(AutoStart<WinRunKey>);

impl WinLogin {
    pub fn new() -> Self {
        let mut login = Self(AutoStart::new(WinRunKey));
        // Earlier builds registered this Settings executable instead of the
        // resident one, so sign-in opened Settings. Re-point an existing entry.
        if login.is_enabled() {
            let _ = login.set_enabled(true);
        }
        login
    }
}

/// Launch at login starts the resident app, not this Settings executable.
fn resident_exe() -> io::Result<std::path::PathBuf> {
    Ok(std::env::current_exe()?.with_file_name(crate::ipc::RESIDENT_EXE))
}

impl Default for WinLogin {
    fn default() -> Self {
        Self::new()
    }
}

impl LoginItem for WinLogin {
    fn is_enabled(&self) -> bool {
        self.0.is_enabled()
    }
    fn set_enabled(&mut self, enabled: bool) -> io::Result<()> {
        self.0.set_enabled(enabled, &resident_exe()?)
    }
}

/// Lists microphones when the window opens (re-enumerated on each launch).
pub struct WinMics(Vec<(String, String)>);

impl WinMics {
    pub fn new() -> Self {
        Self(
            CpalBackend
                .list_inputs()
                .into_iter()
                .map(|d| (d.id, d.name))
                .collect(),
        )
    }
}

impl Default for WinMics {
    fn default() -> Self {
        Self::new()
    }
}

impl MicLister for WinMics {
    fn list(&self) -> Vec<(String, String)> {
        self.0.clone()
    }
}
