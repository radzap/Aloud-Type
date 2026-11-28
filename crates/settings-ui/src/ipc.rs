//! Client side of the resident process's named pipe (spec "Settings to resident
//! communication"). Line protocol: one command per line, one reply line.
//! The resident process is the server and must also resume Dictation keys if
//! the pipe closes while suspended (Settings may be killed mid-capture).
use aloud_type_platform_windows::pipe_security::{
    pipe_server_image, same_executable, session_pipe_name,
};
use std::io::{self, BufRead, BufReader, Write};
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;

pub use aloud_type_core::ipc::{Command, PIPE_BASE_NAME};

/// The resident executable, installed beside the Settings executable.
pub const RESIDENT_EXE: &str = "aloud-type.exe";

/// A connection (or the lack of one) to the resident process.
pub trait Transport {
    /// Send one command and wait for the reply line. Err when the resident
    /// process is not reachable.
    fn request(&mut self, line: &str) -> io::Result<String>;
}

/// Best-effort link: a missing resident process is not an error for Settings.
pub struct ResidentLink<T: Transport> {
    transport: T,
}

impl<T: Transport> ResidentLink<T> {
    pub fn new(transport: T) -> Self {
        Self { transport }
    }

    /// Returns whether the resident process acknowledged the command.
    pub fn send(&mut self, cmd: Command) -> bool {
        matches!(self.transport.request(cmd.encode()), Ok(r) if r.trim() == "ok")
    }
}

/// Real named-pipe client: connects per request, so it works whether or not
/// the resident process was started before Settings.
pub struct PipeClient {
    name: String,
    /// When set, a pipe served by any other executable is refused, so a
    /// process that took the name first cannot pose as the resident process.
    expected_server: Option<PathBuf>,
}

impl PipeClient {
    /// A client that talks to whichever process serves `name` (tests).
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            expected_server: None,
        }
    }

    /// A client that only talks to `name` when `server` is serving it.
    pub fn verified(name: impl Into<String>, server: PathBuf) -> Self {
        Self {
            name: name.into(),
            expected_server: Some(server),
        }
    }
}

impl Default for PipeClient {
    /// This session's resident pipe, served by the resident executable beside
    /// this one. If either cannot be determined, every request fails, which
    /// Settings already treats as "resident process not running".
    fn default() -> Self {
        let name = session_pipe_name(PIPE_BASE_NAME).unwrap_or_default();
        let server = std::env::current_exe()
            .map(|e| e.with_file_name(RESIDENT_EXE))
            .unwrap_or_default();
        Self::verified(name, server)
    }
}

impl Transport for PipeClient {
    fn request(&mut self, line: &str) -> io::Result<String> {
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.name)?;
        if let Some(expected) = &self.expected_server {
            let actual = pipe_server_image(f.as_raw_handle() as isize)?;
            if !same_executable(&actual, expected) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("pipe is served by {}", actual.display()),
                ));
            }
        }
        writeln!(f, "{line}")?;
        let mut reply = String::new();
        BufReader::new(f).read_line(&mut reply)?;
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_pipe_is_reported_as_not_acknowledged_not_as_a_panic() {
        let mut link = ResidentLink::new(PipeClient::new(r"\\.\pipe\AloudType-test-no-such-pipe"));
        assert!(!link.send(Command::SuspendKeys));
    }

    #[test]
    fn a_pipe_served_by_another_executable_is_refused_before_anything_is_sent() {
        use aloud_type_platform_windows::pipe_server::PipeServer;
        use std::sync::mpsc::channel;
        use std::time::Duration;
        let name = format!(r"\\.\pipe\AloudType-test-{}-imposter", std::process::id());
        let (tx, rx) = channel();
        // This test binary plays the imposter; Settings expects aloud-type.exe.
        PipeServer::start(&name, move |c| tx.send(c).unwrap()).unwrap();
        let resident = std::env::current_exe()
            .unwrap()
            .with_file_name(RESIDENT_EXE);
        let mut link = ResidentLink::new(PipeClient::verified(&name, resident));
        assert!(!link.send(Command::SuspendKeys));
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());

        let me = std::env::current_exe().unwrap();
        let mut link = ResidentLink::new(PipeClient::verified(&name, me));
        assert!(link.send(Command::SuspendKeys));
    }
}
