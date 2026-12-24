//! What crosses the pipe between a worker and a child process.
//!
//! Each message is JSON, framed by its length as four big-endian bytes. A child serves one run, so
//! no message needs to say which run it is about.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use uuid::Uuid;

/// The largest message either side accepts: inputs and outputs are capped well below this.
const MAX_MESSAGE: u32 = 4 * 1024 * 1024;

/// What a run looks like to the child.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct RunInfo {
    pub(crate) run_id: Uuid,
    pub(crate) task: String,
    /// Counts from 1, as [`Run::attempt`](crate::Run::attempt) does.
    pub(crate) attempt: u32,
    pub(crate) due_at: jiff::Timestamp,
    pub(crate) for_date: jiff::civil::Date,
    pub(crate) dry_run: bool,
}

/// The worker asks the child.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "message", rename_all = "snake_case")]
pub(crate) enum ToChild {
    /// Call the function.
    Go { run: RunInfo, input: Value, checkpoint: Option<Value> },
    /// Ask the running function to stop, with the effective grace period in milliseconds so a
    /// program step can finish or be killed before the worker kills the child.
    Cancel {
        #[serde(default)]
        grace_ms: Option<u64>,
    },
    /// The answer to a `Checkpoint`.
    Answer { request: u64, result: Result<(), String> },
}

/// The child tells the worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "message", rename_all = "snake_case")]
pub(crate) enum FromChild {
    /// The child has built the definition and is ready for its run. The worker waits for it before
    /// it takes the run's turn, because a child that cannot start then puts the run back uncounted,
    /// and the run's timeout starts only once its function can be called.
    Ready,
    Progress {
        text: String,
    },
    /// A checkpoint to store; the function waits for the answer.
    Checkpoint {
        request: u64,
        state: Value,
    },
    /// How the call ended, with what it warned about (`run.warn`), at most a run's worth.
    Ended {
        ending: ChildEnding,
        warnings: Vec<String>,
    },
}

/// How a function call ended, as the child saw it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "ended", content = "detail", rename_all = "snake_case")]
pub(crate) enum ChildEnding {
    Output(Value),
    Skip(String),
    NotReady(String),
    /// `fail_without_retry(…)`: never tried again.
    Fail(String),
    Error(String),
    Panic(String),
    /// The output, in bytes, was over the limit.
    OutputTooLarge(usize),
    /// The input did not decode into the task's type.
    BadInput(String),
    /// A program step exited with a failure status, naming the program and keeping the end of its
    /// standard error.
    ProgramFailed {
        #[serde(default)]
        message: String,
        code: Option<i32>,
        signal: Option<i32>,
        stderr_tail: String,
    },
}

impl ChildEnding {
    /// Whether the function ended with a failure that an earlier stop of its run may have caused:
    /// an error, or a program step's failure, which then reads as the stop. `fail_without_retry(…)`,
    /// a panic and a too-large output are the function's own doing.
    pub(crate) fn may_be_the_stop(&self) -> bool {
        match self {
            ChildEnding::Error(_) | ChildEnding::ProgramFailed { .. } => true,
            ChildEnding::Output(_)
            | ChildEnding::Skip(_)
            | ChildEnding::NotReady(_)
            | ChildEnding::Fail(_)
            | ChildEnding::Panic(_)
            | ChildEnding::OutputTooLarge(_)
            | ChildEnding::BadInput(_) => false,
        }
    }
}

pub(crate) async fn write<W: AsyncWrite + Unpin, M: Serialize>(writer: &mut W, message: &M) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(message).map_err(std::io::Error::other)?;
    let length = u32::try_from(bytes.len()).map_err(std::io::Error::other)?;
    if length > MAX_MESSAGE {
        return Err(std::io::Error::other(format!("a message of {length} bytes is over the limit")));
    }
    writer.write_all(&length.to_be_bytes()).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await
}

/// The next message, or `None` when the other side cleanly closed the pipe between frames. A pipe
/// closed mid-header or mid-body returns `UnexpectedEof`, so callers can distinguish a clean close
/// from a crash mid-write.
pub(crate) async fn read<R: AsyncRead + Unpin, M: for<'de> Deserialize<'de>>(
    reader: &mut R,
) -> std::io::Result<Option<M>> {
    let mut length = [0_u8; 4];
    let mut got = 0;
    while got < length.len() {
        let n = reader.read(&mut length[got..]).await?;
        if n == 0 {
            return if got == 0 {
                Ok(None)
            } else {
                Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "truncated message header"))
            };
        }
        got += n;
    }
    let length = u32::from_be_bytes(length);
    if length > MAX_MESSAGE {
        return Err(std::io::Error::other(format!("a message of {length} bytes is over the limit")));
    }
    let mut bytes = vec![0; length as usize];
    reader.read_exact(&mut bytes).await?;
    serde_json::from_slice(&bytes).map(Some).map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn messages_round_trip_through_the_framing() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        let message = FromChild::Progress { text: "41 of 200".into() };
        write(&mut a, &message).await.unwrap();
        drop(a);
        assert_eq!(read::<_, FromChild>(&mut b).await.unwrap(), Some(message));
        assert_eq!(read::<_, FromChild>(&mut b).await.unwrap(), None);
    }

    #[tokio::test]
    async fn truncated_header_is_unexpected_eof_not_clean_close() {
        let (mut a, mut b) = tokio::io::duplex(64);
        a.write_all(&[0, 0]).await.unwrap();
        drop(a);
        let error = read::<_, FromChild>(&mut b).await.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
    }

    #[tokio::test]
    async fn write_refuses_message_over_limit_without_writing() {
        let (mut a, mut b) = tokio::io::duplex(64);
        let oversized = FromChild::Progress { text: "x".repeat(MAX_MESSAGE as usize + 1) };
        assert!(write(&mut a, &oversized).await.is_err());
        drop(a);
        assert_eq!(read::<_, FromChild>(&mut b).await.unwrap(), None);
    }
}
