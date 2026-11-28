//! The one way to build a child-process command.
//!
//! Neither executable has a console, so a console child (reg.exe, a probe run of our own exe in
//! a debug build) would flash a console window. Every command is built here with
//! `CREATE_NO_WINDOW`, which has no effect on a GUI child. `clippy.toml` bans
//! `std::process::Command::new` everywhere else.

use std::ffi::OsStr;
use std::process::Command;

/// `CREATE_NO_WINDOW` process creation flag.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A [`Command`] for `program` that never opens a console window.
#[allow(clippy::disallowed_methods)] // the single sanctioned call site
pub fn hidden_command(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}
