//! The test product running as real processes: the roles a test asks for, with or without the
//! RPC, and the test app run to its end.

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use uuid::Uuid;

use super::{Database, SOON, free_port};

/// The test product, running as one process with the roles asked for.
pub struct App {
    process: Child,
    /// Where its `on_event` writes a file for each finished run and event.
    pub finished_dir: std::path::PathBuf,
}

impl App {
    /// `server worker --queues default=2` in environment `test`.
    pub fn start(database: &Database) -> App {
        App::with(database, &["server", "worker", "--queues", "default=2"], "test")
    }

    pub fn with(database: &Database, args: &[&str], environment: &str) -> App {
        App::with_env(database, args, environment, &[])
    }

    /// The same, with extra environment variables for the test product.
    pub fn with_env(database: &Database, args: &[&str], environment: &str, env: &[(&str, &str)]) -> App {
        App::spawn(database, args, environment, env, false)
    }

    /// The same as `with`, writing what it logs, and its standard output, to a file that
    /// `wait_until_logged` reads, instead of to the test's output.
    pub fn logging(database: &Database, args: &[&str], environment: &str) -> App {
        App::spawn(database, args, environment, &[], true)
    }

    /// `logging`, with extra variables in the process's environment.
    pub fn logging_with_env(database: &Database, args: &[&str], environment: &str, env: &[(&str, &str)]) -> App {
        App::spawn(database, args, environment, env, true)
    }

    fn spawn(database: &Database, args: &[&str], environment: &str, env: &[(&str, &str)], to_file: bool) -> App {
        let finished_dir = std::env::temp_dir().join(format!("finished-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&finished_dir).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_e2e-app"));
        command
            .args(args)
            .envs(env.iter().copied())
            .env(downbeat_e2e::FINISHED_DIR, &finished_dir)
            .env("DOWNBEAT_DATABASE_URL", &database.url)
            .env("DOWNBEAT_ENVIRONMENT", environment)
            .env("RUST_LOG", "warn,downbeat=info")
            .stdin(Stdio::null());
        if to_file {
            // Beside the finished-run files, which `on_event` names by run id or audit id.
            let log = std::fs::File::create(finished_dir.join("app.log")).unwrap();
            command.stdout(log.try_clone().unwrap()).stderr(log);
        }
        let process = command.spawn().expect("the test app starts");
        App { process, finished_dir }
    }

    /// Waits until a process started with `logging` has logged `text`, such as "server started".
    pub async fn wait_until_logged(&self, text: &str) {
        let deadline = tokio::time::Instant::now() + SOON;
        loop {
            let log = std::fs::read_to_string(self.finished_dir.join("app.log")).unwrap_or_default();
            if log.contains(text) {
                return;
            }
            assert!(tokio::time::Instant::now() < deadline, "the app never logged {text:?}:\n{log}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub fn pid(&self) -> u32 {
        self.process.id()
    }

    /// The processes it started that are still running (not zombies waiting to be reaped).
    pub fn children(&self) -> Vec<u32> {
        let Ok(threads) = std::fs::read_dir(format!("/proc/{}/task", self.pid())) else { return Vec::new() };
        threads
            .flatten()
            .filter_map(|thread| std::fs::read_to_string(thread.path().join("children")).ok())
            .flat_map(|children| children.split_whitespace().filter_map(|child| child.parse().ok()).collect::<Vec<_>>())
            .filter(|child| running(*child))
            .collect()
    }

    /// Waits until exactly one of its running children is not in `other_than`, and returns it.
    pub async fn one_child_besides(&self, other_than: &[u32]) -> u32 {
        let deadline = tokio::time::Instant::now() + SOON;
        loop {
            let children: Vec<u32> = self.children().into_iter().filter(|child| !other_than.contains(child)).collect();
            if let [child] = children[..] {
                return child;
            }
            assert!(tokio::time::Instant::now() < deadline, "children besides {other_than:?}: {children:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Sends SIGTERM and waits for the process to stop.
    pub fn stop(mut self) {
        let pid = self.process.id().to_string();
        Command::new("kill").args(["-TERM", &pid]).status().unwrap();
        let _ = self.process.wait();
    }

    /// What a process started with `logging` has logged so far.
    pub fn log(&self) -> String {
        std::fs::read_to_string(self.finished_dir.join("app.log")).unwrap_or_default()
    }

    /// `stop`, answering what the process logged, for a test that reports it on failure.
    pub fn stop_and_read_log(self) -> String {
        let log_file = self.finished_dir.join("app.log");
        let pid = self.process.id().to_string();
        Command::new("kill").args(["-TERM", &pid]).status().unwrap();
        let mut app = self;
        let _ = app.process.wait();
        std::fs::read_to_string(log_file).unwrap_or_default()
    }

    /// Kills the process outright, as a crash or a lost machine would.
    pub fn kill(mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = std::fs::remove_dir_all(&self.finished_dir);
    }
}

/// Whether a process runs: it exists and is not a zombie waiting to be reaped.
pub fn running(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| stat.rsplit_once(')').is_some_and(|(_, rest)| !rest.trim_start().starts_with('Z')))
}

/// The test product as server and worker, with the RPC trusting the API keys in `api_keys`, as
/// `DOWNBEAT_API_KEYS` holds them (`name=<sha256>,…`). Returns the app and the RPC's base URL.
pub async fn with_api_keys(database: &Database, api_keys: &str) -> (App, String) {
    let listen = format!("127.0.0.1:{}", free_port());
    let app = App::with_env(
        database,
        &["server", "worker", "--queues", "default=2", "--listen", &listen],
        "test",
        &[("DOWNBEAT_API_KEYS", api_keys)],
    );
    let base = format!("http://{listen}");
    super::wait_until_up(&base).await;
    (app, base)
}

/// Runs the test app with these arguments in the `test` environment, to its end: whether it
/// succeeded, and what it printed on standard output and error.
pub fn e2e_app(args: &[&str]) -> (bool, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_e2e-app"))
        .args(args)
        .env("DOWNBEAT_ENVIRONMENT", "test")
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let printed = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    (output.status.success(), printed)
}

/// The test product as server and worker with one slot, in environment `test`.
pub fn one_slot(database: &Database) -> App {
    App::with(database, &["server", "worker", "--queues", "default=1"], "test")
}
