//! Starting and stopping processes: child processes and a task's program steps.
//!
//! Every process the worker starts is put in its own process group, is marked as the kernel's
//! preferred victim when memory runs out, and gets a parent-death signal, so the operating system
//! kills it the moment the worker dies. That signal is tied to the thread that started the process,
//! so every process is started from one thread that lives as long as the worker. A child starts a
//! task's program step the same way, from a thread of its own, except that the program joins the
//! child's group, which is its run's.
//!
//! The worker forbids other processes to inspect it ([`forbid_inspection`]), and a process it forks
//! keeps that until it execs, so until then its own `/proc` files are not its to write. A child
//! therefore marks itself as the preferred victim once it runs ([`prefer_as_victim`]); a program
//! step is marked before it execs, because the child that starts it may be inspected.

#![allow(unsafe_code)]

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus};
use std::sync::{Arc, Mutex, mpsc};

use tokio::sync::oneshot;

/// What to start.
pub(crate) struct Launch {
    pub(crate) command: Command,
    /// A socket end (descriptor >= 3) whose `FD_CLOEXEC` flag is cleared so the new process
    /// inherits it on its own descriptor number.
    pub(crate) socket: Option<OwnedFd>,
    pub(crate) group: Group,
}

/// Ensures `fd` is on a descriptor >= 3 (outside stdio), duplicating it with `FD_CLOEXEC` if it
/// landed on 0, 1, or 2 (such as when a daemonized process starts with stdin closed).
pub(crate) fn ensure_non_stdio(fd: OwnedFd) -> io::Result<OwnedFd> {
    if fd.as_raw_fd() >= 3 {
        return Ok(fd);
    }
    // SAFETY: `fd` is a valid open descriptor owned by `fd`; `F_DUPFD_CLOEXEC` allocates a new
    // descriptor >= 3 with close-on-exec set, which we immediately wrap in `OwnedFd`.
    let dup = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
    if dup == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `dup` is a freshly duplicated open descriptor with no other owner.
    Ok(unsafe { OwnedFd::from_raw_fd(dup) })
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

type Request = (Launch, oneshot::Sender<io::Result<Started>>);

/// A process just started, killed with its group and reaped if it is dropped before a [`Process`]
/// watches it, such as when the start was given up on while the spawner thread started it.
struct Started {
    child: Option<Child>,
    group: Group,
    spawn_gate: Arc<Mutex<()>>,
}

impl Drop for Started {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            let pid = i32::try_from(child.id()).expect("a process id fits in i32");
            let group = self.group;
            let spawn_gate = Arc::clone(&self.spawn_gate);
            // SAFETY: kill only sends a signal, to a process this worker started and has not
            // reaped, or to the group it leads.
            unsafe {
                libc::kill(if group == Group::Own { -pid } else { pid }, libc::SIGKILL);
            }
            // Offload blocking reaping off the single spawner thread so a cancelled start never
            // stalls spawns for other slots; fall back to inline reaping if a thread cannot start.
            let offloaded = std::thread::Builder::new().name(format!("downbeat-reap-{pid}")).spawn({
                let spawn_gate = Arc::clone(&spawn_gate);
                move || reap_abandoned(pid, group, &spawn_gate)
            });
            if offloaded.is_err() {
                reap_abandoned(pid, group, &spawn_gate);
            }
        }
    }
}

/// Starts processes from one dedicated thread.
#[derive(Clone)]
pub(crate) struct Spawner {
    requests: mpsc::Sender<Request>,
    /// Serializes `Command::spawn` against leader reaping + initial `WNOHANG` group checks so the
    /// OS cannot recycle a reaped leader's PID/PGID into a new child before we verify whether any
    /// reparented member still pins that process group.
    spawn_gate: Arc<Mutex<()>>,
}

impl Spawner {
    pub(crate) fn new() -> Spawner {
        let (requests, receiver) = mpsc::channel::<Request>();
        let spawn_gate = Arc::new(Mutex::new(()));
        let gate = Arc::clone(&spawn_gate);
        std::thread::Builder::new()
            .name("downbeat-spawner".into())
            .spawn(move || {
                for (launch, answer) in receiver {
                    let group = launch.group;
                    let result = {
                        let _guard = gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        spawn(launch)
                    };
                    let _ = answer.send(result.map(|child| Started {
                        child: Some(child),
                        group,
                        spawn_gate: Arc::clone(&gate),
                    }));
                }
            })
            .expect("the spawner thread starts");
        Spawner { requests, spawn_gate }
    }

    pub(crate) async fn spawn(&self, launch: Launch) -> io::Result<Process> {
        let group = launch.group;
        let (answer, receiver) = oneshot::channel();
        self.requests.send((launch, answer)).map_err(|_| io::Error::other("the spawner thread has stopped"))?;
        let mut started = receiver.await.map_err(|_| io::Error::other("the spawner thread has stopped"))??;
        let child = started.child.take().expect("a started process is watched once");
        Process::watch(child, group, &self.spawn_gate)
    }
}

const OOM_SCORE_ADJ: &std::ffi::CStr = c"/proc/self/oom_score_adj";
/// The score that makes a process the kernel's first choice when memory runs out.
const PREFERRED_VICTIM: &[u8] = b"1000";

/// Makes this process the kernel's first choice when memory runs out: a child, as it starts. A
/// failure is ignored, as it is for a program step, whose start it never stops.
pub(crate) fn prefer_as_victim() {
    let _ = std::fs::write(OOM_SCORE_ADJ.to_str().expect("the path is text"), PREFERRED_VICTIM);
}

/// Stops other processes of this user, such as the processes that run task code, from reading this
/// process's memory and environment through `/proc` or attaching a debugger, and stops it from
/// leaving a core dump. A process it starts may be inspected again once it execs a program.
pub(crate) fn forbid_inspection() -> io::Result<()> {
    // SAFETY: prctl(PR_SET_DUMPABLE, 0) changes only this process's own dump flag.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn spawn(mut launch: Launch) -> io::Result<Child> {
    let parent = std::process::id();
    let socket = launch.socket.as_ref().map(AsRawFd::as_raw_fd);
    let own_group = launch.group == Group::Own;
    // SAFETY: the closure runs in the forked child before exec and only makes async-signal-safe
    // calls (fcntl, setpgid, prctl, getppid, open, write, close, _exit) on values copied in.
    // A child marks itself as the preferred victim once it runs (see the module's doc).
    unsafe {
        launch.command.pre_exec(move || {
            if let Some(fd) = socket
                && libc::fcntl(fd, libc::F_SETFD, 0) == -1
            {
                return Err(io::Error::last_os_error());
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
            if !own_group {
                let file = libc::open(OOM_SCORE_ADJ.as_ptr(), libc::O_WRONLY);
                if file >= 0 {
                    libc::write(file, PREFERRED_VICTIM.as_ptr().cast(), PREFERRED_VICTIM.len());
                    libc::close(file);
                }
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
    fn watch(mut child: Child, group: Group, spawn_gate: &Arc<Mutex<()>>) -> io::Result<Process> {
        let pid = i32::try_from(child.id()).expect("a process id fits in i32");
        let child_pipes = Pipes { stdin: child.stdin.take(), stdout: child.stdout.take(), stderr: child.stderr.take() };
        let reaped = Arc::new(Mutex::new(false));
        let (sender, exit) = oneshot::channel();
        let flag = Arc::clone(&reaped);
        let wait_gate = Arc::clone(spawn_gate);
        let started = std::thread::Builder::new().name(format!("downbeat-wait-{pid}")).spawn(move || {
            // Wait until the child exits without reaping it, so `pid` stays reserved until we hold
            // `flag` and prevent concurrent `signal_group` calls from racing against PID reuse.
            let waited = wait_without_reaping(libc::P_PID, pid).is_ok();
            let mut guard = flag.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = true;
            if group == Group::Own && waited {
                // SAFETY: killpg only sends a signal. The leader has exited but is not reaped, so
                // it still holds its id, and the group id cannot have been given to another group.
                unsafe {
                    libc::killpg(pid, libc::SIGKILL);
                }
            }
            let status = if group == Group::Own && can_reap_orphans() {
                let gate = wait_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let status = child.wait();
                drop(guard);
                let has_live_member = reap_group_nonblocking(pid);
                drop(gate);
                if has_live_member {
                    reap_group_serialized(pid, &wait_gate);
                }
                status
            } else {
                let status = child.wait();
                drop(guard);
                status
            };
            let _ = sender.send(status);
        });
        if let Err(error) = started {
            // SAFETY: plain system calls on the process group and the process this worker started,
            // which no other thread waits for, since the waiting thread never started.
            unsafe {
                libc::kill(if group == Group::Own { -pid } else { pid }, libc::SIGKILL);
            }
            reap_abandoned(pid, group, spawn_gate);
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

/// Reaps a killed direct child and, when running as PID 1 or a subreaper, any reparented members
/// of its process group, serialized against `spawn_gate` so the OS cannot recycle `pid`/`pgid`
/// while we are checking for remaining members. Waits with `WNOWAIT` before locking `spawn_gate`
/// so a stuck child never blocks spawns for other slots.
fn reap_abandoned(pid: i32, group: Group, spawn_gate: &Mutex<()>) {
    let reap_orphans = group == Group::Own && can_reap_orphans();
    let _ = wait_without_reaping(libc::P_PID, pid);
    let gate = spawn_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    reap_pid(pid);
    let has_live_member = reap_orphans && reap_group_nonblocking(pid);
    drop(gate);
    if has_live_member {
        reap_group_serialized(pid, spawn_gate);
    }
}

/// Reaps a single direct child, retrying on `EINTR`.
fn reap_pid(pid: i32) {
    loop {
        // SAFETY: waitpid waits for a direct child we started, writing nowhere.
        if unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) } != -1
            || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
        {
            return;
        }
    }
}

/// Whether this process can receive reparented orphans (PID 1 or a Linux child subreaper).
fn can_reap_orphans() -> bool {
    if std::process::id() == 1 {
        return true;
    }
    let mut subreaper: libc::c_int = 0;
    // SAFETY: PR_GET_CHILD_SUBREAPER writes a single c_int flag into `subreaper`.
    unsafe { libc::prctl(libc::PR_GET_CHILD_SUBREAPER, &raw mut subreaper) == 0 && subreaper != 0 }
}

/// Reaps any already-exited reparented members of process group `pgid` without blocking.
///
/// Returns `true` if at least one live member still exists in `pgid` (which pins `pgid` in the
/// kernel so it cannot be reused until reaped), and `false` once no members remain (`ECHILD`).
fn reap_group_nonblocking(pgid: i32) -> bool {
    loop {
        // SAFETY: waitpid(-pgid, null, WNOHANG) only reaps this process's own exited children in
        // group `pgid`, writing nowhere.
        let result = unsafe { libc::waitpid(-pgid, std::ptr::null_mut(), libc::WNOHANG) };
        if result > 0 {
            continue;
        }
        if result == 0 {
            return true;
        }
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return false;
        }
    }
}

/// Finishes reaping reparented members of `pgid` after [`reap_group_nonblocking`] confirmed at
/// least one live member still pins `pgid`. Blocks with `WNOWAIT` so the last exiting member keeps
/// `pgid` pinned until `spawn_gate` is acquired, preventing `Spawner` from recycling `pgid` into a
/// new child before we observe `ECHILD`.
fn reap_group_serialized(pgid: i32, spawn_gate: &Mutex<()>) {
    while wait_without_reaping(libc::P_PGID, pgid).is_ok() {
        let gate = spawn_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let has_live_member = reap_group_nonblocking(pgid);
        drop(gate);
        if !has_live_member {
            return;
        }
    }
}

/// Waits until a process (`P_PID`) or process-group member (`P_PGID`) exits and leaves it unreaped,
/// so its id (and process group id) stays pinned until the caller reaps it under synchronization.
fn wait_without_reaping(idtype: libc::idtype_t, pid: i32) -> io::Result<()> {
    let id = libc::id_t::try_from(pid).expect("a process id is positive");
    loop {
        // SAFETY: waitid writes only into `info`, a zeroed siginfo_t, which is a plain C struct;
        // WNOWAIT leaves the exited process unreaped.
        let result = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            libc::waitid(idtype, id, &raw mut info, libc::WEXITED | libc::WNOWAIT)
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

#[cfg(test)]
mod tests {
    use std::io::Read as _;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    use super::{Group, Launch, Spawner};

    struct SubreaperGuard;

    impl SubreaperGuard {
        fn enable() -> Self {
            // SAFETY: PR_SET_CHILD_SUBREAPER takes a plain integer flag (1 = on).
            assert_eq!(unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) }, 0, "PR_SET_CHILD_SUBREAPER failed");
            Self
        }
    }

    impl Drop for SubreaperGuard {
        fn drop(&mut self) {
            // SAFETY: restores the test process's subreaper flag to 0.
            unsafe {
                libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 0);
            }
        }
    }

    #[tokio::test]
    async fn killing_a_group_leader_reaps_reparented_members_when_subreaper() {
        let _subreaper = SubreaperGuard::enable();
        // As a worker is, which must still reap what it started.
        super::forbid_inspection().unwrap();
        let spawner = Spawner::new();
        let mut command = std::process::Command::new("/bin/sh");
        command
            .args(["-c", "sleep 60 & echo $!; exec sleep 60"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut process = spawner.spawn(Launch { command, socket: None, group: Group::Own }).await.unwrap();
        let mut stdout = process.child_pipes.stdout.take().unwrap();
        let mut line = [0_u8; 32];
        let mut buf = Vec::new();
        loop {
            let n = stdout.read(&mut line).unwrap();
            assert!(n > 0, "child exited before printing grandchild pid");
            buf.extend_from_slice(&line[..n]);
            if buf.contains(&b'\n') {
                break;
            }
        }
        let grandchild_pid: i32 = String::from_utf8(buf).unwrap().trim().parse().unwrap();
        let proc_status = format!("/proc/{grandchild_pid}/status");
        assert!(std::path::Path::new(&proc_status).exists(), "grandchild {grandchild_pid} should be running");

        // Kill the group leader directly so it dies before reaping its own child, forcing the
        // kernel to reparent the grandchild to this subreaper process (just as PID 1 does).
        // SAFETY: sending SIGKILL to a direct child we spawned and have not yet reaped.
        unsafe {
            libc::kill(process.pid, libc::SIGKILL);
        }
        let _ = process.wait().await.unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if !std::path::Path::new(&proc_status).exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let status = std::fs::read_to_string(&proc_status).unwrap_or_default();
        // Clean up the leaked zombie before panicking so the test process stays tidy.
        unsafe {
            libc::waitpid(grandchild_pid, std::ptr::null_mut(), libc::WNOHANG);
        }
        panic!("grandchild {grandchild_pid} was not reaped after leader died:\n{status}");
    }

    #[test]
    fn ensure_non_stdio_keeps_descriptors_above_stdio() {
        use std::os::fd::{AsRawFd, OwnedFd};
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        let raw = a.as_raw_fd();
        assert!(raw >= 3);
        let kept = super::ensure_non_stdio(OwnedFd::from(a)).unwrap();
        assert_eq!(kept.as_raw_fd(), raw);
    }
}
