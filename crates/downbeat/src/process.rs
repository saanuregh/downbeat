//! Starting and stopping processes: child processes, program jobs' programs and a job's program steps.
//!
//! Every process the worker starts is put in its own process group, is marked as the kernel's
//! preferred victim when memory runs out, and gets a parent-death signal, so the operating system
//! kills it the moment the worker dies. That signal is tied to the thread that started the process,
//! so every process is started from one thread that lives as long as the worker. A child starts a
//! job's program step the same way, from a thread of its own, except that the program joins the
//! child's group, which is its run's.

#![allow(unsafe_code)]

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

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
    /// A new group it leads: a child, or a program job's program.
    Own,
    /// The group of the process that starts it: a job's program step joins its run's group, so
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
    exited: Arc<AtomicBool>,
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
    /// Starts the thread that waits for the process. When the system refuses that thread, the
    /// process is killed with its group and reaped, so none runs unwatched, and the error returns.
    fn watch(mut child: Child, group: Group) -> io::Result<Process> {
        let pid = i32::try_from(child.id()).expect("a process id fits in i32");
        let child_pipes = Pipes { stdin: child.stdin.take(), stdout: child.stdout.take(), stderr: child.stderr.take() };
        let exited = Arc::new(AtomicBool::new(false));
        let (sender, exit) = oneshot::channel();
        let flag = Arc::clone(&exited);
        let started = std::thread::Builder::new().name(format!("downbeat-wait-{pid}")).spawn(move || {
            let status = child.wait();
            flag.store(true, Ordering::SeqCst);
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
        Ok(Process { pid, group, exited, exit, status: None, child_pipes })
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
        if !self.exited.load(Ordering::SeqCst) {
            // SAFETY: kill and killpg only send a signal; the id is this process's own (and its
            // group's, when it leads one), which it still holds because it has not been reaped.
            unsafe {
                match self.group {
                    Group::Own => libc::killpg(self.pid, signal),
                    Group::Starters => libc::kill(self.pid, signal),
                };
            }
        }
    }

    /// Kills whatever is left of the process group after its leader has exited: anything a
    /// program started in the background. The group id stays valid while any member is alive. A
    /// process in its starter's group leaves that to the worker, when the run ends.
    pub(crate) fn kill_group(&self) {
        if self.group == Group::Own {
            // SAFETY: killpg only sends a signal.
            unsafe {
                libc::killpg(self.pid, libc::SIGKILL);
            }
        }
    }

    pub(crate) fn kill(&self) {
        self.signal_group(libc::SIGKILL);
    }

    pub(crate) fn has_exited(&self) -> bool {
        self.exited.load(Ordering::SeqCst)
    }

    /// The resident memory of the process's whole group, in bytes, from `/proc`: the process and
    /// everything it started that is still in its group. Pages two processes share count for
    /// each. `None` when the group has no process left. It reads every process's status, which
    /// can take tens of milliseconds on a busy host, so it runs on a blocking thread.
    pub(crate) async fn resident_bytes(&self) -> Option<u64> {
        let leader = self.pid;
        tokio::task::spawn_blocking(move || group_resident_bytes(leader)).await.ok()?
    }
}

/// The resident memory, in bytes, of every process in the group `leader` leads.
fn group_resident_bytes(leader: i32) -> Option<u64> {
    let mut pages = None;
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|name| name.bytes().all(|byte| byte.is_ascii_digit())) else {
            continue;
        };
        // A process that exited since the directory was read is skipped.
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{name}/stat")) else { continue };
        if let Some((group, resident)) = group_and_resident_pages(&stat)
            && group == leader
        {
            pages = Some(pages.unwrap_or(0) + resident);
        }
    }
    // SAFETY: sysconf reads a constant of the running system.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    pages.map(|pages: u64| pages * u64::try_from(page_size).unwrap_or(4096))
}

impl Drop for Process {
    fn drop(&mut self) {
        self.kill();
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

/// A process's group and resident pages, from its `/proc/<pid>/stat` line. The fields after the
/// command name, which is in parentheses and may hold anything, start with the state; the group
/// is the third of them and the resident pages the twenty-second.
fn group_and_resident_pages(stat: &str) -> Option<(i32, u64)> {
    let (_, fields) = stat.rsplit_once(')')?;
    let mut fields = fields.split_whitespace();
    let group = fields.nth(2)?.parse().ok()?;
    let resident = fields.nth(18)?.parse().ok()?;
    Some((group, resident))
}

/// How a process ended, in the words the engine records.
pub(crate) fn describe_exit(status: ExitStatus) -> (Option<i32>, Option<i32>) {
    use std::os::unix::process::ExitStatusExt;
    (status.code(), status.signal())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stat_line_gives_its_group_and_resident_pages_whatever_the_command_name_holds() {
        let stat = "4242 (a (b) c) S 1 4200 4200 0 -1 4194560 120 0 0 0 1 2 0 0 20 0 1 0 100 9000000 731 \
                    18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0";
        assert_eq!(group_and_resident_pages(stat), Some((4200, 731)));
        assert_eq!(group_and_resident_pages("4242 (cut"), None);
    }
}
