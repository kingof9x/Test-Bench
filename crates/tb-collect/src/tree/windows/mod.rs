mod attached;

use std::{
    ffi::c_void,
    io,
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    process::{Child, Command},
    time::{Duration, Instant},
};

use tb_core::{Sample, TreeSource};
use windows::Win32::{
    Foundation::{
        ERROR_MORE_DATA, FILETIME, HANDLE, HWND, LPARAM, WAIT_FAILED, WAIT_OBJECT_0, WPARAM,
    },
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW,
            JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOBOBJECTINFOCLASS, JobObjectBasicAndIoAccountingInformation,
            JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation,
            QueryInformationJobObject, TerminateJobObject,
        },
        ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
        },
        SystemInformation::GetSystemTimePreciseAsFileTime,
        Threading::{
            CREATE_SUSPENDED, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW,
            GetCurrentProcess, GetProcessTimes, INFINITE, OpenProcess, OpenThread,
            PROCESS_ACCESS_RIGHTS, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, ResumeThread, SetWaitableTimer,
            THREAD_SUSPEND_RESUME, TIMER_ALL_ACCESS, WaitForMultipleObjects, WaitForSingleObject,
        },
        WindowsProgramming::QueryProcessCycleTime,
    },
    UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
    },
};
use windows::core::{BOOL, PWSTR};

use super::{
    meter::{Reading, UseMeter},
    names,
};
pub(super) use attached::{AttachedTree, candidates};

/// How long to wait for processes that have been ended to be gone.
const EXIT_TIMEOUT: Duration = Duration::from_secs(1);

pub(super) struct Launcher;

impl Launcher {
    pub fn new() -> io::Result<Self> {
        Ok(Self)
    }

    pub fn limitation(&self) -> Option<&str> {
        None
    }

    pub fn launch(&mut self, command: &mut Command) -> io::Result<ProcessTree> {
        // SAFETY: no attributes and no name; the returned handle is ours to close.
        let job = unsafe { owned(CreateJobObjectW(None, None)?) };

        // Suspended, so the program cannot start a child before it is in the job.
        let mut child = command.creation_flags(CREATE_SUSPENDED.0).spawn()?;
        match assign_and_resume(&job, &child) {
            Ok(started) => Ok(ProcessTree {
                job,
                child,
                started,
                timer: high_resolution_timer().ok(),
            }),
            Err(error) => {
                // It never ran, or is outside the job and would go unmeasured.
                let _ = child.kill();
                let _ = child.wait();
                Err(error)
            }
        }
    }
}

/// Returns the moment the program was set running.
fn assign_and_resume(job: &OwnedHandle, child: &Child) -> io::Result<Instant> {
    // SAFETY: both handles are open for the duration of the call.
    unsafe { AssignProcessToJobObject(raw(job), raw(child))? };
    let threads = threads_of(child.id())?;
    // Finding the threads takes milliseconds, so the clock starts after it.
    let started = Instant::now();
    for thread in &threads {
        // SAFETY: the thread handle is open.
        if unsafe { ResumeThread(raw(thread)) } == u32::MAX {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(started)
}

/// `std` does not hand out the main thread of a new process, so look it up. A suspended process has
/// only that thread, unless a security tool added its own. Resuming one that runs does nothing.
fn threads_of(pid: u32) -> io::Result<Vec<OwnedHandle>> {
    // SAFETY: the returned snapshot handle is ours to close.
    let snapshot = unsafe { owned(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)?) };
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut threads = Vec::new();
    // SAFETY: `entry` is writable and its size field is set.
    let mut more = unsafe { Thread32First(raw(&snapshot), &mut entry) };
    while more.is_ok() {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: the returned thread handle is ours to close.
            threads.push(unsafe {
                owned(OpenThread(
                    THREAD_SUSPEND_RESUME,
                    false,
                    entry.th32ThreadID,
                )?)
            });
        }
        // SAFETY: as for `Thread32First`.
        more = unsafe { Thread32Next(raw(&snapshot), &mut entry) };
    }
    if threads.is_empty() {
        return Err(io::Error::other("the new process has no thread to resume"));
    }
    Ok(threads)
}

/// Ordinary wait timeouts are rounded up to the next system tick, up to 15.6 ms away. Needs
/// Windows 10 1803.
fn high_resolution_timer() -> windows::core::Result<OwnedHandle> {
    // SAFETY: no attributes and no name; the returned handle is ours to close.
    unsafe {
        Ok(owned(CreateWaitableTimerExW(
            None,
            None,
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS.0,
        )?))
    }
}

pub(super) struct ProcessTree {
    job: OwnedHandle,
    child: Child,
    started: Instant,
    timer: Option<OwnedHandle>,
}

impl ProcessTree {
    pub fn started(&self) -> Instant {
        self.started
    }

    pub fn source(&self) -> TreeSource {
        TreeSource::JobObject
    }

    pub fn wait(&self, timeout: Duration) -> io::Result<bool> {
        wait_for(raw(&self.child), self.timer.as_ref(), timeout)
    }

    pub fn is_empty(&mut self) -> io::Result<bool> {
        Ok(self.accounting()?.BasicInfo.ActiveProcesses == 0)
    }

    pub fn pids(&mut self) -> io::Result<Vec<u32>> {
        Ok(self.process_ids()?)
    }

    pub fn readings(&mut self, meter: &UseMeter) -> io::Result<Vec<Reading>> {
        let pids = self.process_ids()?.into_iter();
        // One that has exited since, or that we may not open, is left out.
        Ok(pids
            .filter_map(|pid| {
                let process = open(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
                reading(pid, &process, meter).ok()
            })
            .collect())
    }

    pub fn ask_to_close(&mut self) -> io::Result<usize> {
        Ok(post_close(&self.process_ids()?))
    }

    pub fn kill(&mut self) -> io::Result<()> {
        // The job forgets a process slightly before it is really gone, and until then it may keep
        // files in use. So wait for the processes themselves too.
        let pids = self.process_ids()?.into_iter();
        let processes: Vec<_> = pids
            .filter_map(|pid| open(pid, PROCESS_SYNCHRONIZE).ok())
            .collect();
        // SAFETY: the job handle is open and is ours, so it allows this.
        unsafe { TerminateJobObject(raw(&self.job), 1)? };
        let deadline = Instant::now() + EXIT_TIMEOUT;
        for process in &processes {
            let left = deadline.saturating_duration_since(Instant::now());
            wait_for(raw(process), None, left)?;
        }
        Ok(())
    }

    pub fn collect(&mut self, sample: &mut Sample) -> io::Result<()> {
        let accounting = self.accounting()?;
        let basic = &accounting.BasicInfo;
        sample.cpu_user_us = basic.TotalUserTime as u64 / 10;
        sample.cpu_system_us = basic.TotalKernelTime as u64 / 10;
        sample.processes = basic.ActiveProcesses;
        sample.page_faults = Some(basic.TotalPageFaultCount.into());
        sample.io_read_bytes = accounting.IoInfo.ReadTransferCount;
        sample.io_write_bytes = accounting.IoInfo.WriteTransferCount;

        let mut private_bytes = 0;
        for pid in self.process_ids()? {
            match open(pid, PROCESS_QUERY_LIMITED_INFORMATION).and_then(|p| memory(&p)) {
                Ok(memory) => {
                    sample.resident_bytes += memory.WorkingSetSize as u64;
                    private_bytes += memory.PrivateUsage as u64;
                }
                // It may simply have exited since it was listed.
                Err(_) if self.process_ids()?.contains(&pid) => sample.unreadable += 1,
                Err(_) => {}
            }
        }
        sample.private_bytes = Some(private_bytes);
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<super::Exit> {
        let status = self.child.wait()?;
        Ok(super::Exit {
            code: status.code().unwrap_or(1),
            os_peak_bytes: Some(self.peak_committed_bytes()?),
            left_running: self.accounting()?.BasicInfo.ActiveProcesses,
        })
    }

    fn accounting(&self) -> windows::core::Result<JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION> {
        let mut info = JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION::default();
        // SAFETY: the pointer and size describe `info`, which is the type this class returns.
        unsafe {
            self.query(
                JobObjectBasicAndIoAccountingInformation,
                (&raw mut info).cast(),
                size_of_val(&info),
            )?;
        }
        Ok(info)
    }

    /// Windows keeps this up to date even though the job has no memory limit.
    fn peak_committed_bytes(&self) -> windows::core::Result<u64> {
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // SAFETY: the pointer and size describe `info`, which is the type this class returns.
        unsafe {
            self.query(
                JobObjectExtendedLimitInformation,
                (&raw mut info).cast(),
                size_of_val(&info),
            )?;
        }
        Ok(info.PeakJobMemoryUsed as u64)
    }

    fn process_ids(&self) -> windows::core::Result<Vec<u32>> {
        // JOBOBJECT_BASIC_PROCESS_ID_LIST: two u32 counts, then one pointer-sized ID per process.
        const HEADER: usize = 8 / size_of::<usize>();
        let mut buffer = vec![0usize; HEADER + 256];
        loop {
            // SAFETY: the pointer and size describe `buffer`, which is aligned for the list.
            let result = unsafe {
                self.query(
                    JobObjectBasicProcessIdList,
                    buffer.as_mut_ptr().cast(),
                    size_of_val(buffer.as_slice()),
                )
            };
            match result {
                Err(error) if error.code() == ERROR_MORE_DATA.to_hresult() => {
                    buffer.resize(buffer.len() * 2, 0);
                }
                Err(error) => return Err(error),
                Ok(()) => {
                    // SAFETY: the buffer holds at least the two counts.
                    let listed = unsafe { *buffer.as_ptr().cast::<u32>().add(1) } as usize;
                    let ids = buffer[HEADER..].iter().take(listed);
                    return Ok(ids.map(|&id| id as u32).collect());
                }
            }
        }
    }

    /// # Safety
    /// `info` must point to `size` writable bytes laid out as `class` requires.
    unsafe fn query(
        &self,
        class: JOBOBJECTINFOCLASS,
        info: *mut c_void,
        size: usize,
    ) -> windows::core::Result<()> {
        // SAFETY: the job handle is open, and the caller vouches for `info`.
        unsafe { QueryInformationJobObject(Some(raw(&self.job)), class, info, size as u32, None) }
    }
}

/// Waits up to `timeout` for a process to exit, with the exact timer if there is one.
fn wait_for(process: HANDLE, timer: Option<&OwnedHandle>, timeout: Duration) -> io::Result<bool> {
    if let Some(timer) = timer {
        // Negative means from now, in units of 100 ns. Zero would mean a date long past.
        let due = -i64::try_from(timeout.as_nanos() / 100)
            .unwrap_or(i64::MAX)
            .max(1);
        let handles = [process, raw(timer)];
        // SAFETY: both handles are open, and `due` is only read during the call.
        let result = unsafe {
            SetWaitableTimer(raw(timer), &due, 0, None, None, false)?;
            WaitForMultipleObjects(&handles, false, INFINITE)
        };
        // When both are signalled, the lower index is reported.
        return match result {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_FAILED => Err(io::Error::last_os_error()),
            _ => Ok(false),
        };
    }
    // Round up: a wait that returns early would only be repeated.
    let millis = timeout.as_nanos().div_ceil(1_000_000);
    let millis = u32::try_from(millis).unwrap_or(u32::MAX - 1);
    // SAFETY: the caller keeps the process handle open.
    match unsafe { WaitForSingleObject(process, millis) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_FAILED => Err(io::Error::last_os_error()),
        _ => Ok(false),
    }
}

/// Needs a handle with the right to wait.
fn exited(process: &OwnedHandle) -> bool {
    // SAFETY: the handle is open.
    unsafe { WaitForSingleObject(raw(process), 0) == WAIT_OBJECT_0 }
}

fn open(pid: u32, rights: PROCESS_ACCESS_RIGHTS) -> windows::core::Result<OwnedHandle> {
    // SAFETY: the returned handle is ours to close.
    unsafe { Ok(owned(OpenProcess(rights, false, pid)?)) }
}

struct Entry {
    pid: u32,
    parent: u32,
    name: String,
}

/// Every process on the machine.
fn snapshot() -> windows::core::Result<Vec<Entry>> {
    // SAFETY: the returned snapshot handle is ours to close.
    let snapshot = unsafe { owned(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut entries = Vec::new();
    // SAFETY: `entry` is writable and its size field is set.
    let mut more = unsafe { Process32FirstW(raw(&snapshot), &mut entry) };
    while more.is_ok() {
        let name = entry.szExeFile.split(|&c| c == 0).next().unwrap_or(&[]);
        entries.push(Entry {
            pid: entry.th32ProcessID,
            parent: entry.th32ParentProcessID,
            name: String::from_utf16_lossy(name),
        });
        // SAFETY: as for `Process32FirstW`.
        more = unsafe { Process32NextW(raw(&snapshot), &mut entry) };
    }
    Ok(entries)
}

/// In units of 100 ns.
struct Times {
    /// A date, counted from 1601.
    created: u64,
    user: u64,
    kernel: u64,
}

fn times(process: &OwnedHandle) -> windows::core::Result<Times> {
    times_of(raw(process))
}

fn times_of(process: HANDLE) -> windows::core::Result<Times> {
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: the caller keeps the handle open and the four outputs are writable.
    unsafe {
        GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user)?;
    }
    Ok(Times {
        created: ticks(created),
        user: ticks(user),
        kernel: ticks(kernel),
    })
}

fn ticks(time: FILETIME) -> u64 {
    u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)
}

fn memory(process: &OwnedHandle) -> windows::core::Result<PROCESS_MEMORY_COUNTERS_EX> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    // SAFETY: the process handle is open, and the EX struct starts with the plain one.
    unsafe {
        GetProcessMemoryInfo(
            raw(process),
            (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(),
            size_of_val(&counters) as u32,
        )?;
    }
    Ok(counters)
}

fn image_name(process: &OwnedHandle) -> windows::core::Result<String> {
    let mut buffer = [0u16; 1024];
    let mut length = buffer.len() as u32;
    // SAFETY: the handle is open, and `length` is the size of `buffer`.
    unsafe {
        let text = PWSTR(buffer.as_mut_ptr());
        QueryFullProcessImageNameW(raw(process), PROCESS_NAME_WIN32, text, &mut length)?;
    }
    let path = String::from_utf16_lossy(&buffer[..length as usize]);
    Ok(names::base_name(&path).to_string())
}

fn reading(pid: u32, process: &OwnedHandle, meter: &UseMeter) -> windows::core::Result<Reading> {
    let times = times(process)?;
    // SAFETY: this only returns the time.
    let now = ticks(unsafe { GetSystemTimePreciseAsFileTime() });
    let name = meter
        .known_name(pid, times.created)
        .or_else(|| image_name(process).ok())
        .unwrap_or_else(|| format!("process {pid}"));
    Ok(Reading {
        pid,
        start: times.created,
        name,
        cpu: Duration::from_nanos((times.user + times.kernel) * 100),
        age: Duration::from_nanos(now.saturating_sub(times.created) * 100),
        resident_bytes: memory(process)?.WorkingSetSize as u64,
    })
}

/// Asks the visible windows of these processes to close, as the X button does. Returns how many
/// were asked. A program without a window cannot be asked.
fn post_close(pids: &[u32]) -> usize {
    unsafe extern "system" fn visit(window: HWND, list: LPARAM) -> BOOL {
        // SAFETY: `list` is the vector passed below, which nothing else uses during the call.
        unsafe { (*(list.0 as *mut Vec<HWND>)).push(window) };
        true.into()
    }
    let mut windows: Vec<HWND> = Vec::new();
    // SAFETY: `visit` matches what is passed to it, and is only called before this returns.
    if let Err(error) = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut windows as isize)) } {
        tracing::debug!(%error, "could not list all windows");
    }

    let mut asked = 0;
    for window in windows {
        let mut pid = 0;
        // SAFETY: these accept windows that have been closed since, and `pid` is writable.
        let result = unsafe {
            GetWindowThreadProcessId(window, Some(&mut pid));
            if !pids.contains(&pid) || !IsWindowVisible(window).as_bool() {
                continue;
            }
            PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0))
        };
        match result {
            Ok(()) => asked += 1,
            Err(error) => tracing::debug!(pid, %error, "could not ask a window to close"),
        }
    }
    asked
}

/// `GetProcessTimes` moves in steps of 15.6 ms, more than this tool uses in a short run. The cycle
/// count is exact. Windows counts it with the CPU's time stamp counter, so the share of a CPU that
/// was used is cycles counted over the counter's own advance.
#[cfg(target_arch = "x86_64")]
pub(super) struct OwnCpuMeter {
    started: Instant,
    counter: u64,
    cycles: u64,
}

#[cfg(target_arch = "x86_64")]
impl OwnCpuMeter {
    pub fn start() -> io::Result<Self> {
        Ok(Self {
            started: Instant::now(),
            counter: time_stamp_counter(),
            cycles: own_cycles()?,
        })
    }

    pub fn elapsed(&self) -> io::Result<Duration> {
        let cycles = own_cycles()?.saturating_sub(self.cycles) as f64;
        let advance = time_stamp_counter().saturating_sub(self.counter).max(1) as f64;
        Ok(self.started.elapsed().mul_f64(cycles / advance))
    }
}

#[cfg(target_arch = "x86_64")]
fn time_stamp_counter() -> u64 {
    // SAFETY: every x86-64 CPU has this instruction, and Windows lets programs use it.
    unsafe { std::arch::x86_64::_rdtsc() }
}

#[cfg(target_arch = "x86_64")]
fn own_cycles() -> windows::core::Result<u64> {
    let mut cycles = 0;
    // SAFETY: the pseudo handle is always valid and `cycles` is writable.
    unsafe { QueryProcessCycleTime(GetCurrentProcess(), &mut cycles)? };
    Ok(cycles)
}

pub(super) fn own_cpu_time() -> io::Result<Duration> {
    // SAFETY: the pseudo handle is always valid.
    let times = times_of(unsafe { GetCurrentProcess() })?;
    Ok(Duration::from_nanos((times.user + times.kernel) * 100))
}

fn raw(handle: &impl AsRawHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

/// # Safety
/// `handle` must be open, closable with `CloseHandle`, and not owned by anything else.
unsafe fn owned(handle: HANDLE) -> OwnedHandle {
    // SAFETY: guaranteed by the caller.
    unsafe { OwnedHandle::from_raw_handle(handle.0) }
}
