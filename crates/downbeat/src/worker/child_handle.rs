//! A worker's handle on one child process, which serves one run, and the spare each slot starts
//! ahead for its next run.

use std::io;
use std::os::fd::OwnedFd;
use std::process::{Command, Stdio};
use std::time::Duration;

use tokio::net::UnixStream;
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::child_process::protocol::{self, FromChild, ToChild};
use crate::env::{API_KEY, CHILD_FD, COOKIE_KEY, ENVIRONMENT, OIDC_CLIENT_SECRET};
use crate::process::{Group, Launch, Process, Spawner};

/// How long a new child may take to build the definition and say it is ready.
const READY_WITHIN: Duration = Duration::from_secs(60);

/// A child, killed with its process group when the handle is dropped.
pub(crate) struct ChildHandle {
    pub(crate) process: Process,
    writer: OwnedWriteHalf,
    messages: mpsc::UnboundedReceiver<FromChild>,
}

impl ChildHandle {
    /// Starts a child from the worker's own binary and waits until it is ready.
    pub(crate) async fn start(spawner: &Spawner, environment: Option<&str>) -> io::Result<ChildHandle> {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
        let mut command = Command::new(std::env::current_exe()?);
        // Job code has no use for the console's secrets or an operator's API key, so the child does
        // not inherit them. It can still read the worker's environment through /proc; the docs say
        // to keep the console apart.
        command
            .env(CHILD_FD, "3")
            .env_remove(COOKIE_KEY)
            .env_remove(OIDC_CLIENT_SECRET)
            .env_remove(API_KEY)
            .stdin(Stdio::null());
        match environment {
            Some(environment) => command.env(ENVIRONMENT, environment),
            None => command.env_remove(ENVIRONMENT),
        };
        let process = spawner.spawn(Launch { command, socket: Some(OwnedFd::from(theirs)), group: Group::Own }).await?;

        ours.set_nonblocking(true)?;
        let (mut reader, writer) = UnixStream::from_std(ours)?.into_split();
        let (sender, messages) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                match protocol::read::<_, FromChild>(&mut reader).await {
                    Ok(Some(message)) => {
                        if sender.send(message).is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        tracing::warn!(%error, "a message from the child could not be read; the child will be killed");
                        break;
                    }
                }
            }
        });
        let mut child = ChildHandle { process, writer, messages };
        match tokio::time::timeout(READY_WITHIN, child.next()).await {
            Ok(Some(FromChild::Ready)) => Ok(child),
            Ok(_) => Err(io::Error::other("the child process stopped before it was ready; see its output above")),
            Err(_) => Err(io::Error::other("the child process did not become ready within a minute")),
        }
    }

    pub(crate) async fn send(&mut self, message: &ToChild) -> io::Result<()> {
        protocol::write(&mut self.writer, message).await
    }

    /// The next message, or `None` once the child has closed its end (it exited or crashed).
    pub(crate) async fn next(&mut self) -> Option<FromChild> {
        self.messages.recv().await
    }
}

/// A slot's next child, started ahead so that a run does not wait for it.
pub(crate) enum Spare {
    Starting(Starting),
    /// Started for a run whose function was never called, so it is still unused.
    Ready(ChildHandle),
    /// Taken by a run, or not started: the next run starts a child itself.
    None,
}

/// A child being started in the background. Dropping it cuts the start short, which kills the
/// child; a child already started goes with the task's output.
pub(crate) struct Starting(JoinHandle<io::Result<ChildHandle>>);

impl Drop for Starting {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Spare {
    /// Starts a child in the background.
    pub(crate) fn start(spawner: &Spawner, environment: Option<&str>) -> Spare {
        let (spawner, environment) = (spawner.clone(), environment.map(str::to_owned));
        Spare::Starting(Starting(tokio::spawn(
            async move { ChildHandle::start(&spawner, environment.as_deref()).await },
        )))
    }

    /// The spare once it is ready, or a new child when it did not start or has exited since.
    pub(crate) async fn take(&mut self, spawner: &Spawner, environment: Option<&str>) -> io::Result<ChildHandle> {
        let spare = match std::mem::replace(self, Spare::None) {
            Spare::Starting(mut starting) => (&mut starting.0).await.unwrap_or_else(|join| Err(io::Error::other(join))),
            Spare::Ready(child) => Ok(child),
            Spare::None => return ChildHandle::start(spawner, environment).await,
        };
        match spare {
            Ok(child) if !child.process.has_exited() => return Ok(child),
            Ok(_) => tracing::warn!("the spare child process exited before its run; starting another"),
            Err(error) => tracing::warn!(%error, "the spare child process did not start; starting another"),
        }
        ChildHandle::start(spawner, environment).await
    }
}
