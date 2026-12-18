//! Running the test app as a command to its end, with a time limit, so a hung command fails its
//! test instead of hanging the suite.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// What a finished run of the test app answered.
pub struct AppOutput {
    /// Its exit code; `None` when a signal ended it.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl AppOutput {
    pub fn succeeded(&self) -> bool {
        self.code == Some(0)
    }
}

/// Runs the test app with these arguments and variables (a later variable wins) and `RUST_LOG=warn`
/// until it exits. Past 30 seconds it kills the app and panics.
pub fn run_app(args: &[&str], env: &[(&str, &str)]) -> AppOutput {
    let mut process = Command::new(env!("CARGO_BIN_EXE_e2e-app"))
        .args(args)
        .envs(env.iter().copied())
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the test app starts");
    // Read both pipes while waiting, so a full pipe cannot stall the app.
    let stdout = read_in_background(process.stdout.take().unwrap());
    let stderr = read_in_background(process.stderr.take().unwrap());
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = process.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            let _ = process.kill();
            let _ = process.wait();
            late(args);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    // A child the app left behind can hold its pipes open after it exits.
    let read = |pipe: Receiver<String>| match pipe.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(output) => output,
        Err(RecvTimeoutError::Timeout) => late(args),
        Err(RecvTimeoutError::Disconnected) => panic!("reading the output of the test app with {args:?} failed"),
    };
    AppOutput { code: status.code(), stdout: read(stdout), stderr: read(stderr) }
}

fn late(args: &[&str]) -> ! {
    panic!("the test app with {args:?} did not finish within 30 seconds")
}

fn read_in_background(mut pipe: impl Read + Send + 'static) -> Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes).unwrap();
        let _ = sender.send(String::from_utf8_lossy(&bytes).into_owned());
    });
    receiver
}
