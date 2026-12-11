//! Starting and stopping processes: child processes and a task's program steps.
//!
//! Every process the worker starts is put in its own process group, is marked as the kernel's
//! preferred victim when memory runs out, and gets a parent-death signal, so the operating system
//! kills it the moment the worker dies. That signal is tied to the thread that started the process,
//! so every process is started from one thread that lives as long as the worker. A child starts a
//! task's program step the same way, from a thread of its own, except that the program joins the
//! child's group, which is its run's.

#![allow(unsafe_code)]

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus};
use std::sync::{Arc, Mutex, mpsc};

use tokio::sync::oneshot;

/// What to start.
pub(crate) struct Launch {
    pub(crate) command: Command,
    /// A socket end to place on descriptor 3 in the new process.
    pub(crate) socket: Option<OwnedFd>,
    pub(crate) group: Group,
}

/// Which process group a new process is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Group {
    /// A new group it leads: a child.
    Own,
    /// The group of the process that starts it: a task's program step joins its run's group, so
    /// stopping and measuring the run covers it.
    Starters,
}

type Request = (Launch, oneshot::Sender<io::Result<Child>>);

/// Starts processes from one dedicated thread.
#[derive(Clone)]
pub(crate) struct Spawner {
    requests: mpsc::Sender<Request>,
}

impl Spawner {
    pub(crate) fn new() -> Spawner {
        let (requests, receiver) = mpsc::channel::<Request>();
        std::thread::Builder::new()
            .name("downbeat-spawner".into())
            .spawn(move || {
                for (launch, answer) in receiver {
                    let _ = answer.send(spawn(launch));
                }
            })
            .expect("the spawner thread starts");
        Spawner { requests }
    }

    pub(crate) async fn spawn(&self, launch: Launch) -> io::Result<Process> {
        let group = launch.group;
        let (answer, receiver) = oneshot::channel();
        self.requests.send((launch, answer)).map_err(|_| io::Error::other("the spawner thread has stopped"))?;
        let child = receiver.await.map_err(|_| io::Error::other("the spawner thread has stopped"))??;
        Process::watch(child, group)
    }
}

fn spawn(mut launch: Launch) -> io::Result<Child> {
    let parent = std::process::id();
    let socket = launch.socket.as_ref().map(AsRawFd::as_raw_fd);
    let own_group = launch.group == Group::Own;
    // SAFETY: the closure runs in the forked child before exec and only makes async-signal-safe
    // calls (dup2, fcntl, setpgid, prctl, getppid, open, write, close, _exit) on values copied in.
    unsafe {
        launch.command.pre_exec(move || {
            if let Some(fd) = socket {
                if fd == 3 {
                    if libc::fcntl(3, libc::F_SETFD, 0) == -1 {
                        return Err(io::Error::last_os_error());
                    }
                } else if libc::dup2(fd, 3) == -1 {
                    return Err(io::Error::last_os_error());
                }
            }
            if own_group && libc::setpgid(0, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                return Err(io::Error::last_os_error());
            }
            // The worker may have died between the fork and the call above.
            if u32::try_from(libc::getppid()).unwrap_or(0) != parent {
                libc::_exit(1);
            }
            let path = c"/proc/self/oom_score_adj";
            let file = libc::open(path.as_ptr(), libc::O_WRONLY);
            if file >= 0 {
                let preferred_victim = b"1000";
                libc::write(file, preferred_victim.as_ptr().cast(), preferred_victim.len());
                libc::close(file);
            }
            Ok(())
        });
    }
    let child = launch.command.spawn();
    drop(launch.socket);
    child
}

/// A started process: its id, and its exit once it has happened.
pub(crate) struct Process {
    pid: i32,
    group: Group,
    /// True once the waiting thread has begun reaping `pid`. Held across `kill`/`killpg` in
    /// [`Process::signal_group`] so the OS cannot reap and reuse `pid` mid-signal.
    reaped: Arc<Mutex<bool>>,
    exit: oneshot::Receiver<io::Result<ExitStatus>>,
    status: Option<ExitStatus>,
    pub(crate) child_pipes: Pipes,
}

/// The pipes of a process started with piped standard streams.
#[derive(Default)]
pub(crate) struct Pipes {
    pub(crate) stdin: Option<std::process::ChildStdin>,
    pub(crate) stdout: Option<std::process::ChildStdout>,
    pub(crate) stderr: Option<std::process::ChildStderr>,
}

impl Process {
    /// Starts the thread that waits for the process. When a process that leads its own group
    /// exits, the thread kills the rest of the group before it reaps the leader, so nothing the
    /// process left behind outlives it. When the system refuses that thread, the process is killed
    /// with its group and reaped, so none runs unwatched, and the error returns.
    fn watch(mut child: Child, group: Group) -> io::Result<Process> {
        let pid = i32::try_from(child.id()).expect("a process id fits in i32");
        let child_pipes = Pipes { stdin: child.stdin.take(), stdout: child.stdout.take(), stderr: child.stderr.take() };
        let reaped = Arc::new(Mutex::new(false));
        let (sender, exit) = oneshot::channel();
        let flag = Arc::clone(&reaped);
        let started = std::thread::Builder::new().name(format!("downbeat-wait-{pid}")).spawn(move || {
            // Wait until the child exits without reaping it, so `pid` stays reserved until we hold
            // `flag` and prevent concurrent `signal_group` calls from racing against PID reuse.
            let waited = wait_without_reaping(pid).is_ok();
            let mut guard = flag.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = true;
            if group == Group::Own && waited {
                // SAFETY: killpg only sends a signal. The leader has exited but is not reaped, so
                // it still holds its id, and the group id cannot have been given to another group.
                unsafe {
                    libc::killpg(pid, libc::SIGKILL);
                }
            }
            let status = child.wait();
            drop(guard);
            let _ = sender.send(status);
        });
        if let Err(error) = started {
            // SAFETY: plain system calls on the process group and the process this worker started,
            // which no other thread waits for, since the waiting thread never started.
            unsafe {
                libc::kill(if group == Group::Own { -pid } else { pid }, libc::SIGKILL);
                libc::waitpid(pid, std::ptr::null_mut(), 0);
            }
            return Err(error);
        }
        Ok(Process { pid, group, reaped, exit, status: None, child_pipes })
    }

    /// Waits for the process to exit. Returns at once if it already has. Safe to cancel, so it
    /// can sit in a `select!` beside other branches.
    pub(crate) async fn wait(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.status {
            return Ok(status);
        }
        let status = (&mut self.exit).await.unwrap_or_else(|_| Err(io::Error::other("the waiting thread stopped")))?;
        self.status = Some(status);
        Ok(status)
    }

    /// Sends a signal to the whole process group, unless the process has already exited. A
    /// process in its starter's group gets it alone: that group is its run's, which the worker
    /// signals.
    pub(crate) fn signal_group(&self, signal: i32) {
        let reaped = self.reaped.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !*reaped {
            // SAFETY: kill and killpg only send a signal; `reaped` is held and false, so the
            // waiting thread has not reaped `self.pid`, and the OS cannot have reused the id.
            unsafe {
                match self.group {
                    Group::Own => libc::killpg(self.pid, signal),
                    Group::Starters => libc::kill(self.pid, signal),
                };
            }
        }
    }

    pub(crate) fn kill(&self) {
        self.signal_group(libc::SIGKILL);
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Waits until the process exits and leaves it unreaped, so its id stays its own.
fn wait_without_reaping(pid: i32) -> io::Result<()> {
    let id = libc::id_t::try_from(pid).expect("a process id is positive");
    loop {
        // SAFETY: waitid writes only into `info`, a zeroed siginfo_t, which is a plain C struct;
        // WNOWAIT leaves the process to be reaped by `Child::wait`.
        let result = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            libc::waitid(libc::P_PID, id, &raw mut info, libc::WEXITED | libc::WNOWAIT)
        };
        if result == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Sends SIGTERM to every other process in this process's group: a run's child asking its program
/// step, and anything the run started, to stop. The caller must have set SIGTERM to be caught first,
/// or this process ends too.
pub(crate) fn terminate_own_group() {
    // SAFETY: killpg only sends a signal; 0 names this process's own group.
    unsafe {
        libc::killpg(0, libc::SIGTERM);
    }
}

/// How a process ended, in the words the engine records.
pub(crate) fn describe_exit(status: ExitStatus) -> (Option<i32>, Option<i32>) {
    use std::os::unix::process::ExitStatusExt;
    (status.code(), status.signal())
}
