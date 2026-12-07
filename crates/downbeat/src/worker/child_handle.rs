//! A worker's handle on one child process, which serves one run.

use std::io;
use std::os::fd::OwnedFd;
use std::process::{Command, Stdio};
use std::time::Duration;

use tokio::net::UnixStream;
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::mpsc;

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
        // Task code has no use for the console's secrets or an operator's API key, so the child does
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
