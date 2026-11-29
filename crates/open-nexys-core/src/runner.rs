//! Run external tools while streaming their output line by line, with cancellation.

use std::io::{BufRead, BufReader, Read};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

/// Shared flag that front-ends set to stop a running build.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("could not start `{program}`: {source}")]
    Spawn { program: String, source: std::io::Error },
    #[error("cancelled")]
    Cancelled,
    #[error("`{program}` printed nothing for {seconds} s after starting and was stopped")]
    Silent { program: String, seconds: u64 },
    #[error("i/o error while running tool: {0}")]
    Io(#[from] std::io::Error),
}

/// Run `cmd`, calling `on_line` for every line of stdout and stderr (interleaved in arrival
/// order). Returns the exit status, or [`RunError::Cancelled`] after killing the process.
pub fn run_streaming(
    cmd: Command,
    cancel: &CancelToken,
    on_line: &mut dyn FnMut(String),
) -> Result<ExitStatus, RunError> {
    run_streaming_watched(cmd, cancel, None, on_line)
}

/// Like [`run_streaming`], but kills the process and returns [`RunError::Silent`] when it
/// prints nothing at all within `first_output` (a tool that hangs while starting up).
pub fn run_streaming_watched(
    mut cmd: Command,
    cancel: &CancelToken,
    first_output: Option<Duration>,
    on_line: &mut dyn FnMut(String),
) -> Result<ExitStatus, RunError> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Do not flash a console window for every tool when launched from the GUI.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let program = cmd.get_program().to_string_lossy().into_owned();
    let mut child = cmd.spawn().map_err(|source| RunError::Spawn { program: program.clone(), source })?;
    let group = ProcessGroup::new(&child);

    let (tx, rx) = mpsc::channel::<String>();
    let mut readers = Vec::new();
    if let Some(out) = child.stdout.take() {
        readers.push(spawn_reader(out, tx.clone()));
    }
    if let Some(err) = child.stderr.take() {
        readers.push(spawn_reader(err, tx.clone()));
    }
    drop(tx);

    let started = std::time::Instant::now();
    let mut seen_output = false;
    // When the tool has exited but something it started still holds our pipes open (ISE's
    // bitgen launches the WebTalk client `wbtc.exe`, which can hang forever), stop waiting.
    let mut exited_at: Option<std::time::Instant> = None;
    let mut stragglers_killed = false;
    loop {
        if cancel.is_cancelled() {
            kill_tree(&mut child, &group);
            return Err(RunError::Cancelled);
        }
        if let Some(limit) = first_output.filter(|_| !seen_output) {
            if started.elapsed() > limit && matches!(child.try_wait(), Ok(None)) {
                kill_tree(&mut child, &group);
                return Err(RunError::Silent { program, seconds: limit.as_secs() });
            }
        }
        if exited_at.is_none() && matches!(child.try_wait(), Ok(Some(_))) {
            exited_at = Some(std::time::Instant::now());
        }
        if let Some(t) = exited_at {
            if t.elapsed() > EXIT_GRACE {
                if stragglers_killed {
                    break; // they could not be killed (or not on Windows): leave the readers behind
                }
                group.kill();
                stragglers_killed = true;
                exited_at = Some(std::time::Instant::now());
            }
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => {
                seen_output = true;
                on_line(line)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                for r in readers {
                    let _ = r.join();
                }
                break;
            }
        }
    }
    Ok(child.wait()?)
}

/// How long to keep reading after the tool exits, before processes it left behind are killed.
const EXIT_GRACE: Duration = Duration::from_secs(3);

/// Kill `child` and everything it started. ISE's Windows tools are wrappers
/// (`bin\nt64\map.exe` runs `bin\nt64\unwrapped\map.exe`); killing only the wrapper would leave
/// the real tool running and holding our output pipes open.
fn kill_tree(child: &mut std::process::Child, group: &ProcessGroup) {
    group.kill();
    let _ = child.kill();
    let _ = child.wait();
}

/// The process and everything it starts. On Windows this is a job object: killing it reaches
/// grandchildren even after their parent has exited, and closing it (when the run is over)
/// kills whatever is still left. Elsewhere it does nothing.
struct ProcessGroup {
    #[cfg(windows)]
    job: Option<job::Job>,
}

impl ProcessGroup {
    #[cfg(windows)]
    fn new(child: &std::process::Child) -> Self {
        use std::os::windows::io::AsRawHandle;
        ProcessGroup { job: job::Job::new(child.as_raw_handle()) }
    }

    #[cfg(not(windows))]
    fn new(_child: &std::process::Child) -> Self {
        ProcessGroup {}
    }

    fn kill(&self) {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.terminate();
        }
    }
}

#[cfg(windows)]
mod job {
    //! Minimal bindings for Win32 job objects (kernel32).
    use std::ffi::c_void;

    type Handle = *mut c_void;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimits {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimits {
        basic: BasicLimits,
        io_counters: [u64; 6],
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> Handle;
        fn SetInformationJobObject(job: Handle, class: i32, info: *const c_void, len: u32) -> i32;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        fn TerminateJobObject(job: Handle, exit_code: u32) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }

    pub struct Job(Handle);

    impl Job {
        /// A job holding `process` and, from now on, every process it starts.
        pub fn new(process: std::os::windows::io::RawHandle) -> Option<Job> {
            // SAFETY: plain Win32 calls with valid arguments. The job handle is owned by `Job`
            // and closed exactly once, in `drop`.
            unsafe {
                let h = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
                if h.is_null() {
                    return None;
                }
                let job = Job(h);
                let mut info = ExtendedLimits::default();
                info.basic.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    h,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    &info as *const ExtendedLimits as *const c_void,
                    std::mem::size_of::<ExtendedLimits>() as u32,
                );
                if ok == 0 || AssignProcessToJobObject(h, process as Handle) == 0 {
                    return None;
                }
                Some(job)
            }
        }

        pub fn terminate(&self) {
            // SAFETY: `self.0` is a live job handle.
            unsafe {
                TerminateJobObject(self.0, 1);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: closing our own handle, once. KILL_ON_JOB_CLOSE ends any leftovers.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

fn spawn_reader<R: Read + Send + 'static>(r: R, tx: mpsc::Sender<String>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(r);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    // ISE on Windows writes CP-1252; lossy UTF-8 keeps the log readable.
                    let line = String::from_utf8_lossy(&buf).trim_end_matches(['\r', '\n']).to_string();
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            }
        }
    })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// A tool that exits while a process it started keeps our pipes open (like ISE's bitgen
    /// and its WebTalk client) must not stall the run, and the leftover must be killed.
    #[test]
    fn leftover_child_does_not_block() {
        let mut cmd = Command::new("cmd");
        // `start /b` runs ping in the background, inheriting stdout; cmd itself exits at once.
        cmd.args(["/c", "echo started & start /b ping -n 60 127.0.0.1 >nul"]);
        let t0 = std::time::Instant::now();
        let mut lines = Vec::new();
        let status = run_streaming(cmd, &CancelToken::new(), &mut |l| lines.push(l)).unwrap();
        assert!(status.success());
        assert!(lines.iter().any(|l| l.contains("started")), "{lines:?}");
        assert!(t0.elapsed() < Duration::from_secs(20), "took {:?}", t0.elapsed());
    }
}
