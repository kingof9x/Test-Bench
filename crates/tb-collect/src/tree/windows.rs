use std::{
    ffi::c_void,
    io,
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    process::{Child, Command},
    time::Duration,
};

use tb_core::{Sample, TreeSource};
use windows::Win32::{
    Foundation::{ERROR_MORE_DATA, FILETIME, HANDLE, WAIT_FAILED, WAIT_OBJECT_0},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW,
            JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION, JOBOBJECTINFOCLASS,
            JobObjectBasicAndIoAccountingInformation, JobObjectBasicProcessIdList,
            QueryInformationJobObject,
        },
        ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
        },
        Threading::{
            CREATE_SUSPENDED, GetCurrentProcess, GetProcessTimes, OpenProcess, OpenThread,
            PROCESS_QUERY_LIMITED_INFORMATION, ResumeThread, THREAD_SUSPEND_RESUME,
            WaitForSingleObject,
        },
    },
};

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
        if let Err(error) = assign_and_resume(&job, &child) {
            // It never ran, or is outside the job and would go unmeasured.
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(ProcessTree { job, child })
    }
}

fn assign_and_resume(job: &OwnedHandle, child: &Child) -> io::Result<()> {
    // SAFETY: both handles are open for the duration of the call.
    unsafe { AssignProcessToJobObject(raw(job), raw(child))? };
    resume(child.id())
}

/// `std` does not hand out the main thread of a new process, so look it up. A suspended process has
/// only that thread, unless a security tool added its own, and those are not suspended by us.
fn resume(pid: u32) -> io::Result<()> {
    // SAFETY: the returned snapshot handle is ours to close.
    let snapshot = unsafe { owned(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)?) };
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut resumed = false;
    // SAFETY: `entry` is writable and its size field is set.
    let mut more = unsafe { Thread32First(raw(&snapshot), &mut entry) };
    while more.is_ok() {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: the returned thread handle is ours to close, and is open while resuming.
            unsafe {
                let thread = owned(OpenThread(
                    THREAD_SUSPEND_RESUME,
                    false,
                    entry.th32ThreadID,
                )?);
                if ResumeThread(raw(&thread)) == u32::MAX {
                    return Err(io::Error::last_os_error());
                }
            }
            resumed = true;
        }
        // SAFETY: as for `Thread32First`.
        more = unsafe { Thread32Next(raw(&snapshot), &mut entry) };
    }
    if resumed {
        Ok(())
    } else {
        Err(io::Error::other("the new process has no thread to resume"))
    }
}

pub(super) struct ProcessTree {
    job: OwnedHandle,
    child: Child,
}

impl ProcessTree {
    pub fn source(&self) -> TreeSource {
        TreeSource::JobObject
    }

    pub fn wait(&self, timeout: Duration) -> io::Result<bool> {
        // Round up: a wait that returns early would only be repeated.
        let millis = timeout.as_nanos().div_ceil(1_000_000);
        let millis = u32::try_from(millis).unwrap_or(u32::MAX - 1);
        // SAFETY: the process handle stays open as long as `child`.
        match unsafe { WaitForSingleObject(raw(&self.child), millis) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_FAILED => Err(io::Error::last_os_error()),
            _ => Ok(false),
        }
    }

    pub fn is_empty(&mut self) -> io::Result<bool> {
        Ok(self.accounting()?.BasicInfo.ActiveProcesses == 0)
    }

    pub fn collect(&mut self, sample: &mut Sample) -> io::Result<()> {
        let accounting = self.accounting()?;
        let basic = &accounting.BasicInfo;
        sample.cpu_user_us = basic.TotalUserTime as u64 / 10;
        sample.cpu_system_us = basic.TotalKernelTime as u64 / 10;
        sample.processes = basic.ActiveProcesses;
        sample.io_read_bytes = accounting.IoInfo.ReadTransferCount;
        sample.io_write_bytes = accounting.IoInfo.WriteTransferCount;

        let mut private_bytes = 0;
        for pid in self.process_ids()? {
            // A process can exit, or refuse access, between listing and reading it.
            if let Ok(memory) = memory_of(pid) {
                sample.resident_bytes += memory.WorkingSetSize as u64;
                private_bytes += memory.PrivateUsage as u64;
            }
        }
        sample.private_bytes = Some(private_bytes);
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<super::Exit> {
        let status = self.child.wait()?;
        Ok(super::Exit {
            code: status.code().unwrap_or(1),
            cgroup_peak_bytes: None,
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

fn memory_of(pid: u32) -> windows::core::Result<PROCESS_MEMORY_COUNTERS_EX> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    // SAFETY: the process handle is ours to close, and the EX struct starts with the plain one.
    unsafe {
        let process = owned(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?);
        GetProcessMemoryInfo(
            raw(&process),
            (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(),
            size_of_val(&counters) as u32,
        )?;
    }
    Ok(counters)
}

pub(super) fn own_cpu_time() -> io::Result<Duration> {
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: the pseudo handle is always valid and the four outputs are writable.
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )?;
    }
    let ticks =
        |time: FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
    Ok(Duration::from_nanos((ticks(kernel) + ticks(user)) * 100))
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
