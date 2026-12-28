use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::MeetingError;
use crate::Result;

pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

pub struct AgentProcessRequest {
    pub executable: PathBuf,
    pub arguments: Vec<String>,
    pub label: String,
    pub timeout: Duration,
}

pub trait AgentCancellationScope: Send + Sync {
    fn cancel(&self);
    fn is_cancelled(&self) -> bool;
    /// Register the current process tree before resuming its first thread.
    fn attach(&self, abort: Arc<dyn Fn() + Send + Sync>) -> Result<()>;
    /// Called when the attached process and its pipes have been reaped.
    fn detach(&self);
}

pub trait AgentProcess: Send {
    fn directory(&self) -> &Path;
    fn label(&self) -> &str;
    fn stderr_tail(&self) -> Vec<u8>;
    fn send(&mut self, payload: &[u8]) -> Result<()>;
    fn close_input(&mut self) -> Result<()>;
    fn read_line(&mut self) -> Result<Option<Vec<u8>>>;
    fn wait(&mut self) -> Result<i32>;
    fn close(&mut self, graceful: bool);
}

pub trait AgentProcessSpawner: Send + Sync {
    fn cancellation_scope(&self) -> Arc<dyn AgentCancellationScope>;
    /// Until the process is reaped, cancellation of the scope terminates its entire tree.
    fn spawn(
        &self,
        request: &AgentProcessRequest,
        cancellation: Arc<dyn AgentCancellationScope>,
    ) -> Result<Box<dyn AgentProcess>>;
}

pub(crate) fn summary_error(message: impl Into<String>) -> MeetingError {
    MeetingError::new("summary_error", message)
}

pub(crate) fn cancelled() -> MeetingError {
    MeetingError::new("cancelled", "已取消本地 Agent 查询。")
}

pub(crate) fn valid_executable(path: &Path) -> bool {
    path.is_absolute()
        && (!cfg!(windows)
            || path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")))
        && path.is_file()
}

pub(crate) fn run_process<T>(
    spawner: &dyn AgentProcessSpawner,
    request: &AgentProcessRequest,
    cancellation: Arc<dyn AgentCancellationScope>,
    operation: impl FnOnce(&mut dyn AgentProcess) -> Result<T>,
) -> Result<T> {
    if cancellation.is_cancelled() {
        return Err(cancelled());
    }
    let mut process = spawner
        .spawn(request, cancellation.clone())
        .map_err(|error| {
            if cancellation.is_cancelled() {
                cancelled()
            } else {
                error
            }
        })?;
    let result = if cancellation.is_cancelled() {
        Err(cancelled())
    } else {
        operation(process.as_mut())
    };
    process.close(result.is_ok() && !cancellation.is_cancelled());
    if cancellation.is_cancelled() {
        Err(cancelled())
    } else {
        result
    }
}

#[cfg(windows)]
#[derive(Default)]
pub struct WindowsAgentProcessSpawner;

#[cfg(windows)]
impl AgentProcessSpawner for WindowsAgentProcessSpawner {
    fn cancellation_scope(&self) -> Arc<dyn AgentCancellationScope> {
        Arc::new(windows::Cancellation::default())
    }

    fn spawn(
        &self,
        request: &AgentProcessRequest,
        cancellation: Arc<dyn AgentCancellationScope>,
    ) -> Result<Box<dyn AgentProcess>> {
        windows::spawn(request, cancellation)
    }
}

#[cfg(windows)]
mod windows {
    use std::ffi::{OsStr, c_void};
    use std::fs::{self, File};
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::mem::{offset_of, size_of, size_of_val};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::ptr::{null, null_mut};
    use std::sync::Once;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
    use std::thread::{self, JoinHandle};
    use std::time::Instant;

    use parking_lot::Mutex;
    use windows_sys::Win32::Foundation::{
        ERROR_MORE_DATA, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        GetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX,
        SetErrorMode,
    };
    use windows_sys::Win32::System::IO::CancelSynchronousIo;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectBasicAccountingInformation, JobObjectBasicProcessIdList,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        TerminateJobObject,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_SUSPENDED, CreateProcessW, DeleteProcThreadAttributeList,
        EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, InitializeProcThreadAttributeList,
        LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcess, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
        PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, ResumeThread,
        STARTF_USESHOWWINDOW, STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess,
        UpdateProcThreadAttribute, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    use super::*;

    const POLL: Duration = Duration::from_millis(100);
    const REAP_LIMIT: Duration = Duration::from_millis(500);
    const STDERR_LIMIT: usize = 32 * 1024;

    type Abort = Arc<dyn Fn() + Send + Sync>;

    #[derive(Default)]
    pub(super) struct Cancellation(Mutex<ScopeState>);

    #[derive(Default)]
    struct ScopeState {
        cancelled: bool,
        abort: Option<Abort>,
    }

    impl AgentCancellationScope for Cancellation {
        fn cancel(&self) {
            let abort = {
                let mut state = self.0.lock();
                state.cancelled = true;
                state.abort.take()
            };
            if let Some(abort) = abort {
                abort();
            }
        }

        fn is_cancelled(&self) -> bool {
            self.0.lock().cancelled
        }

        fn attach(&self, abort: Abort) -> Result<()> {
            {
                let mut state = self.0.lock();
                if !state.cancelled {
                    if state.abort.is_some() {
                        return Err(summary_error("本地 Agent 已有运行中的进程"));
                    }
                    state.abort = Some(abort);
                    return Ok(());
                }
            }
            abort();
            Err(cancelled())
        }

        fn detach(&self) {
            self.0.lock().abort = None;
        }
    }

    struct Directory {
        path: PathBuf,
        owned: bool,
    }

    impl Directory {
        fn create() -> io::Result<Self> {
            let path =
                std::env::temp_dir().join(format!("yanchuan-agent-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path)?;
            Ok(Self { path, owned: true })
        }

        fn cleanup(&mut self) {
            // This randomized directory was created exclusively for this operation.
            if self.owned && fs::remove_dir_all(&self.path).is_ok() {
                self.owned = false;
            }
        }
    }

    impl Drop for Directory {
        fn drop(&mut self) {
            self.cleanup();
        }
    }

    struct Job(Mutex<JobState>);

    struct JobState {
        handle: Option<OwnedHandle>,
        terminating: bool,
        members: Vec<OwnedHandle>,
    }

    impl Job {
        fn new() -> io::Result<Self> {
            // SAFETY: Null arguments create a private job with a non-inheritable handle.
            let raw = unsafe { CreateJobObjectW(null(), null()) };
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: CreateJobObjectW returned a new owned handle.
            let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: The handle is live and the information class matches the input struct.
            let ok = unsafe {
                SetInformationJobObject(
                    raw,
                    JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of_val(&limits) as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(Mutex::new(JobState {
                handle: Some(handle),
                terminating: false,
                members: Vec::new(),
            })))
        }

        fn assign(&self, process: &OwnedHandle) -> bool {
            let state = self.0.lock();
            let job = state
                .handle
                .as_ref()
                .expect("job is live before registration");
            // SAFETY: Both handles are live and the process has not resumed.
            unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) != 0 }
        }

        fn terminate(&self) {
            let mut state = self.0.lock();
            if state.terminating {
                return;
            }
            state.terminating = true;
            if let Some(job) = state.handle.as_ref().map(AsRawHandle::as_raw_handle) {
                // Job membership can reach zero before the corresponding process handles
                // signal. Retain handles so close can wait for those processes as well.
                state.members = job_members(job);
                // SAFETY: The mutex retains ownership of the live job handle through this call.
                if unsafe { TerminateJobObject(job, 1) } == 0 {
                    // The last close still kills the tree if explicit termination fails.
                    state.handle.take();
                }
            }
        }

        fn reap(&self, root: &OwnedHandle) {
            self.terminate();
            let started = Instant::now();
            let members = std::mem::take(&mut self.0.lock().members);
            wait_handle(root.as_raw_handle(), REAP_LIMIT);
            for member in members {
                let remaining = REAP_LIMIT.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    break;
                }
                wait_handle(member.as_raw_handle(), remaining);
            }
            // Also account for a process created while taking the membership snapshot.
            while started.elapsed() < REAP_LIMIT && self.active() {
                thread::sleep(Duration::from_millis(5));
            }
            self.0.lock().handle.take();
        }

        fn active(&self) -> bool {
            let state = self.0.lock();
            let Some(job) = state.handle.as_ref() else {
                return false;
            };
            let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            // SAFETY: The handle stays live and the buffer is the type required by the class.
            let ok = unsafe {
                QueryInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectBasicAccountingInformation,
                    (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                    size_of_val(&info) as u32,
                    null_mut(),
                )
            };
            ok != 0 && info.ActiveProcesses != 0
        }
    }

    fn job_members(job: HANDLE) -> Vec<OwnedHandle> {
        // Win32 writes a variable-length PROCESS_ID_LIST with aligned ULONG_PTR entries.
        const HEADER: usize = offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList);
        let mut buffer = vec![0usize; HEADER / size_of::<usize>() + 16];
        loop {
            let Ok(bytes) = u32::try_from(size_of_val(buffer.as_slice())) else {
                return Vec::new();
            };
            let list = buffer
                .as_mut_ptr()
                .cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
            // SAFETY: The buffer is aligned, initialized and at least as large as the fixed
            // header. The job handle is retained by the calling mutex guard.
            let ok = unsafe {
                QueryInformationJobObject(
                    job,
                    JobObjectBasicProcessIdList,
                    list.cast(),
                    bytes,
                    null_mut(),
                )
            };
            if ok != 0 {
                // SAFETY: The fixed part of the struct is inside the initialized buffer.
                let count = unsafe { (*list).NumberOfProcessIdsInList } as usize;
                let ids = &buffer[HEADER / size_of::<usize>()..];
                return ids
                    .iter()
                    .take(count)
                    .filter_map(|&pid| open_job_member(job, pid))
                    .collect();
            }
            if io::Error::last_os_error().raw_os_error() != Some(ERROR_MORE_DATA as i32) {
                return Vec::new();
            }
            buffer.resize(buffer.len() * 2, 0);
        }
    }

    fn open_job_member(job: HANDLE, pid: usize) -> Option<OwnedHandle> {
        // SAFETY: Opens a new non-inheritable wait/query handle, or returns null.
        let raw = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid as u32,
            )
        };
        if raw.is_null() {
            return None;
        }
        // SAFETY: A successful OpenProcess transferred ownership.
        let member = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut in_job = 0;
        // SAFETY: Both handles are valid and in_job is a valid out-parameter. Checking
        // membership avoids waiting on an unrelated process if Windows reused a PID.
        let ok = unsafe { IsProcessInJob(raw, job, &mut in_job) };
        (ok != 0 && in_job != 0).then_some(member)
    }

    fn pipe(child_reads: bool) -> io::Result<(OwnedHandle, OwnedHandle)> {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: null_mut(),
            bInheritHandle: 1,
        };
        let (mut read, mut write) = (null_mut(), null_mut());
        // SAFETY: The security attributes and the two handle out-pointers are valid.
        if unsafe { CreatePipe(&mut read, &mut write, &attributes, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreatePipe succeeded and transferred ownership of two distinct handles.
        let (read, write) = unsafe {
            (
                OwnedHandle::from_raw_handle(read),
                OwnedHandle::from_raw_handle(write),
            )
        };
        let (parent, child) = if child_reads {
            (write, read)
        } else {
            (read, write)
        };
        // SAFETY: Parent owns the pipe handle, which is never passed to the child.
        if unsafe { SetHandleInformation(parent.as_raw_handle(), HANDLE_FLAG_INHERIT, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((parent, child))
    }

    struct Attributes {
        storage: Vec<usize>,
    }

    impl Attributes {
        fn new(handles: &[HANDLE; 3]) -> io::Result<Self> {
            let mut bytes = 0;
            // SAFETY: Null first argument requests the required size for one attribute.
            unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes) };
            if bytes == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
            // SAFETY: Storage is word-aligned and provides at least the queried number of bytes.
            if unsafe {
                InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), 1, 0, &mut bytes)
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            let mut attributes = Self { storage };
            // SAFETY: The list is initialized and the array of inheritable handles stays live
            // through CreateProcessW and deletion of the attribute list.
            let ok = unsafe {
                UpdateProcThreadAttribute(
                    attributes.raw(),
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                    handles.as_ptr().cast::<c_void>(),
                    size_of_val(handles),
                    null_mut(),
                    null(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(attributes)
        }

        fn raw(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
            self.storage.as_mut_ptr().cast()
        }
    }

    impl Drop for Attributes {
        fn drop(&mut self) {
            // SAFETY: Initialization succeeded and the list has not been deleted.
            unsafe { DeleteProcThreadAttributeList(self.raw()) };
        }
    }

    fn no_error_boxes() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            // SAFETY: These flags only set the process error mode; children inherit that mode.
            unsafe {
                SetErrorMode(
                    GetErrorMode()
                        | SEM_FAILCRITICALERRORS
                        | SEM_NOGPFAULTERRORBOX
                        | SEM_NOOPENFILEERRORBOX,
                );
            }
        });
    }

    fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
        let mut result: Vec<_> = value.encode_wide().collect();
        if result.contains(&0) {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        result.push(0);
        Ok(result)
    }

    // Quote a normal Windows argv entry using the Microsoft CRT backslash rules.
    fn append_argument(command: &mut Vec<u16>, argument: &str) -> io::Result<()> {
        const QUOTE: u16 = b'"' as u16;
        const SLASH: u16 = b'\\' as u16;
        command.extend([b' ' as u16, QUOTE]);
        let mut backslashes = 0;
        for unit in argument.encode_utf16() {
            match unit {
                0 => return Err(io::Error::from(io::ErrorKind::InvalidInput)),
                SLASH => backslashes += 1,
                _ => {
                    let count = if unit == QUOTE {
                        backslashes * 2 + 1
                    } else {
                        backslashes
                    };
                    command.extend(std::iter::repeat_n(SLASH, count));
                    command.push(unit);
                    backslashes = 0;
                }
            }
        }
        command.extend(std::iter::repeat_n(SLASH, backslashes * 2));
        command.push(QUOTE);
        Ok(())
    }

    fn start_suspended(
        request: &AgentProcessRequest,
        directory: &Path,
        handles: &[HANDLE; 3],
    ) -> io::Result<(OwnedHandle, OwnedHandle)> {
        let executable = wide(request.executable.as_os_str())?;
        let current_directory = wide(directory.as_os_str())?;
        let mut command = Vec::new();
        // The first argument is the executable path; the CRT handles it as a quoted path.
        command.push(b'"' as u16);
        command.extend_from_slice(&executable[..executable.len() - 1]);
        command.push(b'"' as u16);
        for arg in &request.arguments {
            append_argument(&mut command, arg)?;
        }
        command.push(0);
        let mut attributes = Attributes::new(handles)?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES | STARTF_USESHOWWINDOW;
        startup.StartupInfo.wShowWindow = SW_HIDE as u16;
        startup.StartupInfo.hStdInput = handles[0];
        startup.StartupInfo.hStdOutput = handles[1];
        startup.StartupInfo.hStdError = handles[2];
        startup.lpAttributeList = attributes.raw();
        let mut information = PROCESS_INFORMATION::default();
        no_error_boxes();
        // SAFETY: All strings are NUL-terminated, command is writable, startup points to the
        // leading field of STARTUPINFOEXW, and the allowlisted handles and out-buffer are live.
        let ok = unsafe {
            CreateProcessW(
                executable.as_ptr(),
                command.as_mut_ptr(),
                null(),
                null(),
                1,
                CREATE_NO_WINDOW | CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT,
                null(),
                current_directory.as_ptr(),
                &startup.StartupInfo,
                &mut information,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: Successful CreateProcessW transfers both handles to the parent.
        Ok(unsafe {
            (
                OwnedHandle::from_raw_handle(information.hProcess),
                OwnedHandle::from_raw_handle(information.hThread),
            )
        })
    }

    pub(super) fn spawn(
        request: &AgentProcessRequest,
        cancellation: Arc<dyn AgentCancellationScope>,
    ) -> Result<Box<dyn AgentProcess>> {
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        let launch_error =
            || summary_error(format!("无法启动 {}，请检查命令行程序路径", request.label));
        if !valid_executable(&request.executable) {
            return Err(launch_error());
        }

        let prepare = || -> io::Result<_> {
            let directory = Directory::create()?;
            let job = Job::new()?;
            let (input, stdin) = pipe(true)?;
            let (output, stdout) = pipe(false)?;
            let (errors, stderr) = pipe(false)?;
            let handles = [
                stdin.as_raw_handle(),
                stdout.as_raw_handle(),
                stderr.as_raw_handle(),
            ];
            let (process, thread) = start_suspended(request, &directory.path, &handles)?;
            Ok((directory, job, process, thread, input, output, errors))
        };
        let (directory, job, process, thread, input, output, errors) =
            prepare().map_err(|_| launch_error())?;
        if !job.assign(&process) {
            // SAFETY: The unassigned process is still suspended and the handle is valid.
            unsafe { TerminateProcess(process.as_raw_handle(), 1) };
            wait_handle(process.as_raw_handle(), REAP_LIMIT);
            return Err(launch_error());
        }

        let job = Arc::new(job);
        let mut agent = WindowsProcess {
            directory,
            label: request.label.clone(),
            started: Instant::now(),
            timeout: request.timeout,
            cancellation,
            attached: false,
            process: Some(process),
            job,
            input: None,
            output: None,
            stderr: Arc::new(Mutex::new(Vec::new())),
            stopping: Arc::new(AtomicBool::new(false)),
            workers: Vec::with_capacity(3),
        };
        let tree = Arc::downgrade(&agent.job);
        agent.cancellation.attach(Arc::new(move || {
            if let Some(tree) = tree.upgrade() {
                tree.terminate();
            }
        }))?;
        agent.attached = true;
        agent
            .start_pipes(input, output, errors)
            .map_err(|_| launch_error())?;
        if agent.cancellation.is_cancelled() {
            return Err(cancelled());
        }
        // SAFETY: The handle refers to the suspended primary thread; the job and pipes are ready.
        if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
            return Err(if agent.cancellation.is_cancelled() {
                cancelled()
            } else {
                launch_error()
            });
        }
        Ok(Box::new(agent))
    }

    enum Output {
        Line(Vec<u8>),
        TooLong,
        ReadError,
    }

    fn output_pump(file: File, sender: mpsc::SyncSender<Output>, stopping: Arc<AtomicBool>) {
        let mut reader = BufReader::new(file);
        while !stopping.load(Ordering::Acquire) {
            let mut line = Vec::new();
            let result = reader
                .by_ref()
                .take((MAX_LINE_BYTES + 1) as u64)
                .read_until(b'\n', &mut line);
            let output = match result {
                Ok(0) => break,
                Ok(size) if size > MAX_LINE_BYTES => Output::TooLong,
                Ok(_) => Output::Line(line),
                Err(_) => Output::ReadError,
            };
            let failed = !matches!(output, Output::Line(_));
            if sender.send(output).is_err() || failed {
                break;
            }
        }
    }

    fn error_pump(mut file: File, stderr: Arc<Mutex<Vec<u8>>>, stopping: Arc<AtomicBool>) {
        let mut buffer = [0u8; 8192];
        while !stopping.load(Ordering::Acquire) {
            match file.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(amount) => {
                    let mut tail = stderr.lock();
                    let discard = (tail.len() + amount).saturating_sub(STDERR_LIMIT);
                    tail.drain(..discard);
                    tail.extend_from_slice(&buffer[..amount]);
                }
            }
        }
    }

    fn pipe_thread(f: impl FnOnce() + Send + 'static) -> io::Result<JoinHandle<()>> {
        thread::Builder::new()
            .name("meeting-agent-pipe".into())
            .spawn(move || {
                let _ = catch_unwind(AssertUnwindSafe(f));
            })
    }

    struct WindowsProcess {
        directory: Directory,
        label: String,
        started: Instant,
        timeout: Duration,
        cancellation: Arc<dyn AgentCancellationScope>,
        attached: bool,
        process: Option<OwnedHandle>,
        job: Arc<Job>,
        input: Option<Sender<Vec<u8>>>,
        output: Option<Receiver<Output>>,
        stderr: Arc<Mutex<Vec<u8>>>,
        stopping: Arc<AtomicBool>,
        workers: Vec<JoinHandle<()>>,
    }

    impl WindowsProcess {
        fn start_pipes(
            &mut self,
            input: OwnedHandle,
            output: OwnedHandle,
            errors: OwnedHandle,
        ) -> io::Result<()> {
            let (input_tx, input_rx) = mpsc::channel::<Vec<u8>>();
            let (output_tx, output_rx) = mpsc::sync_channel(16);
            self.input = Some(input_tx);
            self.output = Some(output_rx);

            let stopping = self.stopping.clone();
            self.workers.push(pipe_thread(move || {
                let mut file = File::from(input);
                while let Ok(bytes) = input_rx.recv() {
                    if stopping.load(Ordering::Acquire) || file.write_all(&bytes).is_err() {
                        // An early exit can still have a useful error on stdout or stderr.
                        break;
                    }
                }
            })?);

            let stopping = self.stopping.clone();
            self.workers.push(pipe_thread(move || {
                output_pump(File::from(output), output_tx, stopping)
            })?);
            let stopping = self.stopping.clone();
            let tail = self.stderr.clone();
            self.workers.push(pipe_thread(move || {
                error_pump(File::from(errors), tail, stopping)
            })?);
            Ok(())
        }

        fn remaining(&self) -> Result<Duration> {
            if self.cancellation.is_cancelled() {
                self.job.terminate();
                return Err(cancelled());
            }
            if self.process.is_none() {
                return Err(self.pipe_error());
            }
            let remaining = self.timeout.saturating_sub(self.started.elapsed());
            if remaining.is_zero() {
                self.job.terminate();
                return Err(summary_error(format!("{} 等待超时，请重试", self.label)));
            }
            Ok(remaining)
        }

        fn pipe_error(&self) -> MeetingError {
            summary_error(format!("{} 通信失败，请重试", self.label))
        }

        fn settle_stderr(&self, duration: Duration) {
            if let Some(worker) = self.workers.get(2) {
                // After EOF/exit, allow already-written stderr to reach the bounded tail.
                wait_handle(worker.as_raw_handle(), duration.min(POLL));
            }
        }
    }

    impl AgentProcess for WindowsProcess {
        fn directory(&self) -> &Path {
            &self.directory.path
        }

        fn label(&self) -> &str {
            &self.label
        }

        fn stderr_tail(&self) -> Vec<u8> {
            self.stderr.lock().clone()
        }

        fn send(&mut self, payload: &[u8]) -> Result<()> {
            self.remaining()?;
            if let Some(sender) = &self.input {
                // Like Python, allow the reader to report a provider error after stdin breaks.
                let _ = sender.send(payload.to_vec());
            }
            Ok(())
        }

        fn close_input(&mut self) -> Result<()> {
            self.input.take();
            Ok(())
        }

        fn read_line(&mut self) -> Result<Option<Vec<u8>>> {
            loop {
                let remaining = self.remaining()?;
                let item = self
                    .output
                    .as_ref()
                    .ok_or_else(|| self.pipe_error())?
                    .recv_timeout(remaining.min(POLL));
                match item {
                    Ok(Output::Line(line)) => {
                        self.remaining()?;
                        return Ok(Some(line));
                    }
                    Ok(Output::TooLong) => {
                        self.remaining()?;
                        self.job.terminate();
                        return Err(summary_error(format!("{} 返回的事件过大", self.label)));
                    }
                    Ok(Output::ReadError) => {
                        self.remaining()?;
                        self.job.terminate();
                        return Err(self.pipe_error());
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        self.settle_stderr(remaining);
                        self.remaining()?;
                        return Ok(None);
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                }
            }
        }

        fn wait(&mut self) -> Result<i32> {
            loop {
                let remaining = self.remaining()?;
                let raw = self
                    .process
                    .as_ref()
                    .expect("remaining checked an active process")
                    .as_raw_handle();
                match wait_handle(raw, remaining.min(POLL)) {
                    WAIT_OBJECT_0 => {
                        let mut code = 0;
                        // SAFETY: The process is signalled and code is a valid out-pointer.
                        if unsafe { GetExitCodeProcess(raw, &mut code) } == 0 {
                            return Err(self.pipe_error());
                        }
                        self.settle_stderr(self.remaining()?);
                        self.remaining()?;
                        return Ok(code as i32);
                    }
                    WAIT_TIMEOUT => {}
                    _ => return Err(self.pipe_error()),
                }
            }
        }

        fn close(&mut self, graceful: bool) {
            let Some(process) = self.process.take() else {
                return;
            };
            self.stopping.store(true, Ordering::Release);
            self.input.take();
            self.output.take();
            if graceful && !self.cancellation.is_cancelled() {
                let allowance = self
                    .timeout
                    .saturating_sub(self.started.elapsed())
                    .min(Duration::from_secs(1));
                wait_handle(process.as_raw_handle(), allowance);
            }
            self.job.reap(&process);

            for worker in self.workers.drain(..) {
                let started = Instant::now();
                while !worker.is_finished() && started.elapsed() < REAP_LIMIT {
                    // SAFETY: The join handle owns the thread handle. This only cancels I/O
                    // on this pump, which owns its pipe until it returns.
                    unsafe { CancelSynchronousIo(worker.as_raw_handle()) };
                    if wait_handle(worker.as_raw_handle(), Duration::from_millis(10))
                        == WAIT_OBJECT_0
                    {
                        break;
                    }
                }
                if worker.is_finished()
                    || wait_handle(worker.as_raw_handle(), Duration::ZERO) == WAIT_OBJECT_0
                {
                    let _ = worker.join();
                }
            }
            if self.attached {
                self.cancellation.detach();
                self.attached = false;
            }
            self.directory.cleanup();
        }
    }

    impl Drop for WindowsProcess {
        fn drop(&mut self) {
            self.close(false);
        }
    }

    fn wait_handle(handle: HANDLE, timeout: Duration) -> u32 {
        let milliseconds = timeout.as_nanos().div_ceil(1_000_000);
        // SAFETY: All callers borrow a process or thread handle they own. The wait is finite.
        unsafe { WaitForSingleObject(handle, milliseconds.min(u128::from(u32::MAX - 1)) as u32) }
    }
}
