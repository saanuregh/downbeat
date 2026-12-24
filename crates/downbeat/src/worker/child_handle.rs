//! A worker's handle on one child process, which serves one run.

use std::ffi::OsString;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::net::UnixStream;
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::mpsc;

use crate::child_process::protocol::{self, FromChild, ToChild};
use crate::env::{BUILD, CHILD_FD, LOG_FORMAT};
use crate::process::{Group, Launch, Process, Spawner};

/// Bounded IPC buffer from a child to its worker, so a chatty child hits socket backpressure
/// instead of growing worker memory without bound.
const CHILD_MESSAGE_BUFFER: usize = 32;

/// `DOWNBEAT_` variables a child process needs; every other `DOWNBEAT_` variable (database URL,
/// API keys, console secrets, and any future engine setting) is stripped before spawning.
const ALLOWED_DOWNBEAT_VARS: &[&str] = &[CHILD_FD, LOG_FORMAT, BUILD];

/// Returns the `DOWNBEAT_` variable names from `keys` that a child process must not inherit.
fn stripped_downbeat_vars(keys: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    keys.into_iter()
        .filter(|key| {
            let bytes = key.as_encoded_bytes();
            bytes.starts_with(b"DOWNBEAT_") && !ALLOWED_DOWNBEAT_VARS.iter().any(|allowed| bytes == allowed.as_bytes())
        })
        .collect()
}

/// Why the child's reader task stopped with an error.
#[derive(Debug, Clone)]
pub(crate) enum ReadFailure {
    /// EOF arrived mid-header or mid-body (typically a crash or OOM kill while writing).
    Truncated(String),
    /// A malformed, oversized, or non-EOF-failed message.
    Broken(String),
}

/// Process-wide launch inputs captured once when a worker starts, avoiding repeated `readlink`
/// and full environment scans on every run spawn.
pub(crate) struct ChildLaunch {
    exe: Option<PathBuf>,
    stripped_env: Vec<OsString>,
}

impl ChildLaunch {
    pub(crate) fn capture() -> Self {
        ChildLaunch {
            exe: std::env::current_exe().ok(),
            stripped_env: stripped_downbeat_vars(std::env::vars_os().map(|(key, _)| key)),
        }
    }
}

/// A child, killed with its process group when the handle is dropped.
pub(crate) struct ChildHandle {
    pub(crate) process: Process,
    writer: OwnedWriteHalf,
    messages: mpsc::Receiver<FromChild>,
    /// Why a message from the child could not be read, once one could not.
    failure: Arc<OnceLock<ReadFailure>>,
}

impl ChildHandle {
    /// Starts a child from the worker's own binary and waits until it is ready. The binary is the
    /// one the worker runs, through /proc, so a deploy that replaces the file on disk does not stop
    /// the worker's runs; the child is named after the file, as the worker is.
    pub(crate) async fn start(
        spawner: &Spawner,
        launch: &ChildLaunch,
        ready_within: Duration,
    ) -> io::Result<ChildHandle> {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
        let socket = crate::process::ensure_non_stdio(OwnedFd::from(theirs))?;
        let mut command = Command::new("/proc/self/exe");
        match &launch.exe {
            Some(exe) => {
                command.arg0(exe);
            }
            None => {
                command.arg0(std::env::current_exe()?);
            }
        }
        // Task code has no use for the engine's database URL, API keys, console secrets, or other
        // engine settings, so the child inherits only the `DOWNBEAT_` variables it needs. Nor can it
        // read the worker's own environment through /proc, because the worker forbids that
        // (`process::forbid_inspection`).
        for key in &launch.stripped_env {
            command.env_remove(key);
        }
        command.env(CHILD_FD, socket.as_raw_fd().to_string()).stdin(Stdio::null());
        let process = spawner.spawn(Launch { command, socket: Some(socket), group: Group::Own }).await?;

        ours.set_nonblocking(true)?;
        let (mut reader, writer) = UnixStream::from_std(ours)?.into_split();
        let (sender, messages) = mpsc::channel(CHILD_MESSAGE_BUFFER);
        let failure = Arc::new(OnceLock::new());
        let noted = Arc::clone(&failure);
        tokio::spawn(async move {
            loop {
                match protocol::read::<_, FromChild>(&mut reader).await {
                    Ok(Some(message)) => {
                        if sender.send(message).await.is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        let recorded = if error.kind() == io::ErrorKind::UnexpectedEof {
                            ReadFailure::Truncated(error.to_string())
                        } else {
                            tracing::warn!(%error, "a message from the child could not be read; the child will be killed");
                            ReadFailure::Broken(error.to_string())
                        };
                        let _ = noted.set(recorded);
                        break;
                    }
                }
            }
        });
        let mut child = ChildHandle { process, writer, messages, failure };
        match tokio::time::timeout(ready_within, child.next()).await {
            Ok(Some(FromChild::Ready)) => Ok(child),
            Ok(Some(other)) => Err(io::Error::other(format!(
                "the child process sent an unexpected message before it was ready ({other:?})"
            ))),
            Ok(None) => match child.read_failure() {
                Some(ReadFailure::Broken(error)) => {
                    Err(io::Error::other(format!("the child process sent a message that could not be read ({error})")))
                }
                Some(ReadFailure::Truncated(_)) | None => {
                    Err(io::Error::other("the child process stopped before it was ready; see its output above"))
                }
            },
            Err(_) => Err(io::Error::other(format!("the child process did not become ready within {ready_within:?}"))),
        }
    }

    pub(crate) async fn send(&mut self, message: &ToChild) -> io::Result<()> {
        protocol::write(&mut self.writer, message).await
    }

    /// The next message, or `None` once the child has closed its end (it exited or crashed) or sent
    /// a message that could not be read ([`ChildHandle::read_failure`]).
    pub(crate) async fn next(&mut self) -> Option<FromChild> {
        self.messages.recv().await
    }

    /// Why a message from the child could not be read, if one could not.
    pub(crate) fn read_failure(&self) -> Option<&ReadFailure> {
        self.failure.get()
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    use super::{ALLOWED_DOWNBEAT_VARS, stripped_downbeat_vars};
    use crate::env;

    #[test]
    fn strips_all_downbeat_vars_except_allowlist() {
        let mut keys: Vec<OsString> = env::ALL.iter().map(OsString::from).collect();
        let non_utf8_downbeat = OsString::from_vec(b"DOWNBEAT_\xff_SECRET".to_vec());
        keys.extend([
            OsString::from("DOWNBEAT_FUTURE_SECRET"),
            non_utf8_downbeat.clone(),
            OsString::from("PATH"),
            OsString::from("RUST_LOG"),
            OsString::from("APP_DATABASE_URL"),
            OsString::from("DOWNBEAT"),
            OsString::from("downbeat_database_url"),
        ]);

        let removed = stripped_downbeat_vars(keys);

        for allowed in ALLOWED_DOWNBEAT_VARS {
            assert!(!removed.contains(&OsString::from(allowed)), "allowlisted {allowed} was stripped");
        }
        for kept in ["PATH", "RUST_LOG", "APP_DATABASE_URL", "DOWNBEAT", "downbeat_database_url"] {
            assert!(!removed.contains(&OsString::from(kept)), "non-DOWNBEAT_ var {kept} was stripped");
        }
        for var in env::ALL {
            if !ALLOWED_DOWNBEAT_VARS.contains(var) {
                assert!(removed.contains(&OsString::from(var)), "engine var {var} was not stripped");
            }
        }
        assert!(removed.contains(&OsString::from("DOWNBEAT_FUTURE_SECRET")));
        assert!(removed.contains(&non_utf8_downbeat));
    }
}
