//! The test product running as real processes: the roles a test asks for, with or without the
//! RPC, and the test app run to its end.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::{ScheduleGroup, definition};
use uuid::Uuid;

use super::{Database, SOON, free_port};

/// The test product, running as one process with the roles asked for.
pub struct App {
    process: Child,
    /// Where its `on_event` writes a file for each finished run and event.
    pub finished_dir: std::path::PathBuf,
}

impl App {
    /// `server worker` with `DOWNBEAT_QUEUES=default=2` and the base schedules.
    pub fn start(database: &Database) -> App {
        App::with_env(database, &["server", "worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=2")])
    }

    /// `start`, writing what it logs to a file, as `logging` does.
    pub fn start_logging(database: &Database) -> App {
        App::logging_with_env(database, &["server", "worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=2")])
    }

    /// The roles in `args`, with the base schedules and those of `schedules`.
    pub fn with(database: &Database, args: &[&str], schedules: ScheduleGroup) -> App {
        App::with_env(database, args, schedules, &[])
    }

    /// The same, with extra environment variables for the test product.
    pub fn with_env(database: &Database, args: &[&str], schedules: ScheduleGroup, env: &[(&str, &str)]) -> App {
        App::spawn(database, args, schedules, env, false)
    }

    /// The same as `with`, writing what it logs, and its standard output, to a file that
    /// `wait_until_logged` reads, instead of to the test's output.
    pub fn logging(database: &Database, args: &[&str], schedules: ScheduleGroup) -> App {
        App::spawn(database, args, schedules, &[], true)
    }

    /// `logging`, with extra variables in the process's environment.
    pub fn logging_with_env(database: &Database, args: &[&str], schedules: ScheduleGroup, env: &[(&str, &str)]) -> App {
        App::spawn(database, args, schedules, env, true)
    }

    /// `with_env`, running the test product from this copy of its binary.
    pub fn from_binary(binary: &Path, database: &Database, args: &[&str], env: &[(&str, &str)]) -> App {
        App::spawn_binary(binary, database, args, ScheduleGroup::Base, env, false)
    }

    fn spawn(database: &Database, args: &[&str], schedules: ScheduleGroup, env: &[(&str, &str)], to_file: bool) -> App {
        App::spawn_binary(Path::new(env!("CARGO_BIN_EXE_e2e-app")), database, args, schedules, env, to_file)
    }

    fn spawn_binary(
        binary: &Path,
        database: &Database,
        args: &[&str],
        schedules: ScheduleGroup,
        env: &[(&str, &str)],
        to_file: bool,
    ) -> App {
        let finished_dir = std::env::temp_dir().join(format!("finished-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&finished_dir).unwrap();
        let mut command = Command::new(binary);
        command
            .args(args)
            .envs(env.iter().copied())
            .env(downbeat_e2e::FINISHED_DIR, &finished_dir)
            .env("DOWNBEAT_DATABASE_URL", &database.url)
            .env("RUST_LOG", "warn,downbeat=info")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null());
        if let Some(name) = schedules.name() {
            command.env(downbeat_e2e::SCHEDULES, name);
        }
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

    /// Waits for a short-lived command (such as `migrate`) to exit on its own within `SOON`.
    pub async fn wait_until_exited(&mut self) -> std::process::ExitStatus {
        let deadline = tokio::time::Instant::now() + SOON;
        loop {
            if let Some(status) = self.process.try_wait().unwrap() {
                return status;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the app (pid {}) did not exit in time:\n{}",
                self.pid(),
                self.log()
            );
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

    /// Sends SIGTERM and waits for the process to stop; kills it and panics if it is still running
    /// after 30 seconds, so a shutdown that hangs fails the test instead of hanging the suite.
    pub fn stop(mut self) {
        self.terminate();
    }

    fn terminate(&mut self) {
        let pid = self.process.id().to_string();
        Command::new("kill").args(["-TERM", &pid]).status().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while self.process.try_wait().unwrap().is_none() {
            if std::time::Instant::now() > deadline {
                let _ = self.process.kill();
                let _ = self.process.wait();
                panic!("the test app (pid {pid}) did not stop within 30 s of SIGTERM; killed it");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// What a process started with `logging` has logged so far.
    pub fn log(&self) -> String {
        std::fs::read_to_string(self.finished_dir.join("app.log")).unwrap_or_default()
    }

    /// `stop`, answering what the process logged, for a test that reports it on failure.
    pub fn stop_and_read_log(mut self) -> String {
        self.terminate();
        self.log()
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
        &["server", "worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "default=2"), ("DOWNBEAT_LISTEN", &listen), ("DOWNBEAT_API_KEYS", api_keys)],
    );
    let base = format!("http://{listen}");
    super::wait_until_up(&base).await;
    (app, base)
}

/// Runs the test app with these arguments, to its end: whether it
/// succeeded, and what it printed on standard output and error.
pub fn e2e_app(args: &[&str]) -> (bool, String) {
    e2e_app_with(args, &[])
}

/// `e2e_app`, with these variables in the app's environment.
pub fn e2e_app_with(args: &[&str], variables: &[(&str, &str)]) -> (bool, String) {
    let output = super::run_app(args, variables);
    (output.succeeded(), format!("{}{}", output.stdout, output.stderr))
}

/// The test product as server and worker with one slot.
pub fn one_slot(database: &Database) -> App {
    App::with_env(database, &["server", "worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")])
}

/// A fresh database, a client and the product with its default roles, started.
pub async fn started_app() -> (Database, InAppClient, App) {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);
    (database, client, app)
}
