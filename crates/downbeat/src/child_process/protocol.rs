//! What crosses the pipe between a worker and a child process.
//!
//! Each message is JSON, framed by its length as four big-endian bytes. A child serves one run, so
//! no message needs to say which run it is about.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use uuid::Uuid;

use crate::task::Started;

/// The largest message either side accepts: inputs and outputs are capped well below this.
const MAX_MESSAGE: u32 = 4 * 1024 * 1024;

/// What a run looks like to the child.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct RunInfo {
    pub(crate) run_id: Uuid,
    pub(crate) task: String,
    pub(crate) attempt: u32,
    pub(crate) due_at: chrono::DateTime<chrono::Utc>,
    pub(crate) for_date: Option<chrono::NaiveDate>,
    pub(crate) dry_run: bool,
}

/// The worker asks the child.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "message", rename_all = "snake_case")]
pub(crate) enum ToChild {
    /// Call the function.
    Go { run: RunInfo, input: Value, checkpoint: Option<Value> },
    /// Ask the running function to stop.
    Cancel,
    /// The answer to a `Start` or a `Checkpoint`.
    Answer { request: u64, result: Result<Option<Started>, String> },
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
    /// `run.start(…)`, with the input already checked and hashed.
    Start {
        request: u64,
        start: ChildStart,
    },
    /// How the call ended, with what it warned about (`run.warn`), at most a run's worth.
    Ended {
        ending: ChildEnding,
        warnings: Vec<String>,
    },
}

/// A `run.start(…)` request, checked in the child where the input's type is known.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ChildStart {
    pub(crate) task: String,
    /// The input, decoded and encoded again by its type, and the options the task asked for.
    pub(crate) request: crate::rpc::types::StartRequest,
    pub(crate) input_hash: String,
    pub(crate) turn_value: Option<String>,
    /// The position of this call within the run, so a later attempt does not start it again.
    pub(crate) position: u64,
}

/// How a function call ended, as the child saw it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "ended", content = "detail", rename_all = "snake_case")]
pub(crate) enum ChildEnding {
    Output(Value),
    Skip(String),
    NotReady(String),
    /// `fail(…)`: never tried again.
    Fail(String),
    Error(String),
    Panic(String),
    /// The output, in bytes, was over the limit.
    OutputTooLarge(usize),
    /// The input did not decode into the task's type.
    BadInput(String),
    /// A program step exited with a failure status, and the end of its standard error.
    ProgramFailed {
        code: Option<i32>,
        signal: Option<i32>,
        stderr_tail: String,
    },
}

impl ChildEnding {
    /// Whether the function ended with a failure that an earlier stop of its run may have caused:
    /// an error, or a program step's failure, which then reads as the stop (spec 11.2). `fail(…)`,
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
    writer.write_all(&length.to_be_bytes()).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await
}

/// The next message, or `None` when the other side has closed the pipe.
pub(crate) async fn read<R: AsyncRead + Unpin, M: for<'de> Deserialize<'de>>(
    reader: &mut R,
) -> std::io::Result<Option<M>> {
    let mut length = [0_u8; 4];
    match reader.read_exact(&mut length).await {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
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
}
