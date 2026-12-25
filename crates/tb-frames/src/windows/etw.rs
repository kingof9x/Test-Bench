//! The Windows trace sessions that PresentMon records with. They belong to Windows, not to a
//! process, so they stay behind when PresentMon is killed.

use std::mem;

use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_INVALID_PARAMETER, ERROR_SUCCESS, FILETIME, HANDLE, WIN32_ERROR,
        },
        System::{
            Diagnostics::Etw::{
                CONTROLTRACE_HANDLE, ControlTraceW, EVENT_TRACE_CONTROL, EVENT_TRACE_CONTROL_QUERY,
                EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_PROPERTIES, EnumerateTraceGuidsEx,
                QueryAllTracesW, TRACE_ENABLE_INFO, TRACE_GUID_INFO, TRACE_PROVIDER_INSTANCE_INFO,
                TraceGuidQueryInfo,
            },
            Threading::{
                GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        },
    },
    core::{GUID, HSTRING},
};

const PREFIX: &str = "TestIng-bench-";
/// Windows runs at most 64 sessions.
const MAX_SESSIONS: usize = 64;
/// Microsoft-Windows-DXGI. PresentMon asks for it after everything that follows a frame to the
/// screen, so once it is on, whole frames are recorded.
const DXGI: GUID = GUID::from_u128(0xca11c036_0102_4a2d_a6ad_f03cfed5d3c9);

/// A name that tells whether the process that made it still exists.
pub fn session_name() -> String {
    // SAFETY: The pseudo handle is always valid.
    let started = start_time(unsafe { GetCurrentProcess() }).unwrap_or(0);
    let (pid, number) = (super::our_pid(), super::next_number());
    format!("{PREFIX}{pid}-{started:x}-{number}")
}

/// The process id and start time in a session name.
fn owner(session: &str) -> Option<(u32, u64)> {
    let mut parts = session.strip_prefix(PREFIX)?.split('-');
    let pid = parts.next()?.parse().ok()?;
    let started = u64::from_str_radix(parts.next()?, 16).ok()?;
    Some((pid, started))
}

fn is_running((pid, started): (u32, u64)) -> bool {
    // SAFETY: Takes no pointers. The handle is closed below.
    match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(process) => {
            let now = start_time(process);
            // SAFETY: The handle was opened above and is not used again.
            let _ = unsafe { CloseHandle(process) };
            // Process ids are used again.
            now.is_none_or(|now| now == started)
        }
        // Anything but "no such process" means there is one.
        Err(error) => error.code() != ERROR_INVALID_PARAMETER.to_hresult(),
    }
}

/// `None` if unknown.
fn start_time(process: HANDLE) -> Option<u64> {
    let (mut started, mut exited) = (FILETIME::default(), FILETIME::default());
    let (mut kernel, mut user) = (FILETIME::default(), FILETIME::default());
    // SAFETY: The handle is open and the pointers are valid for the duration of the call.
    unsafe { GetProcessTimes(process, &mut started, &mut exited, &mut kernel, &mut user) }.ok()?;
    let time = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    Some(time(started))
}

/// Room for the names that Windows writes after the properties.
#[repr(C)]
#[derive(Clone)]
struct Properties {
    head: EVENT_TRACE_PROPERTIES,
    name: [u16; 1024],
    file: [u16; 1024],
}

impl Properties {
    fn new() -> Self {
        let mut new = Self {
            head: EVENT_TRACE_PROPERTIES::default(),
            name: [0; 1024],
            file: [0; 1024],
        };
        new.head.Wnode.BufferSize = size_of::<Self>() as u32;
        new.head.LoggerNameOffset = mem::offset_of!(Self, name) as u32;
        new.head.LogFileNameOffset = mem::offset_of!(Self, file) as u32;
        new
    }

    fn name(&self) -> String {
        let length = self.name.iter().position(|c| *c == 0);
        String::from_utf16_lossy(&self.name[..length.unwrap_or(self.name.len())])
    }
}

fn control(session: &str, action: EVENT_TRACE_CONTROL) -> Result<Box<Properties>, WIN32_ERROR> {
    let mut properties = Box::new(Properties::new());
    // SAFETY: The properties start with the header, which holds the size of the whole buffer and
    // where in it the names go. The name outlives the call.
    let result = unsafe {
        ControlTraceW(
            CONTROLTRACE_HANDLE::default(),
            &HSTRING::from(session),
            (&raw mut *properties).cast(),
            action,
        )
    };
    if result == ERROR_SUCCESS {
        Ok(properties)
    } else {
        Err(result)
    }
}

/// Whether the session exists and receives frames.
pub fn capturing(session: &str) -> bool {
    let Ok(properties) = control(session, EVENT_TRACE_CONTROL_QUERY) else {
        return false;
    };
    // SAFETY: Every bit pattern is valid for both fields of this union.
    let id = unsafe { properties.head.Wnode.Anonymous1.HistoricalContext } as u16;
    match sessions_of(&DXGI) {
        Ok(sessions) => sessions.contains(&id),
        Err(error) => {
            tracing::debug!(?error, "cannot ask which sessions receive frames");
            false
        }
    }
}

/// The sessions that a provider sends events to.
fn sessions_of(provider: &GUID) -> Result<Vec<u16>, WIN32_ERROR> {
    // u64 for the alignment of TRACE_ENABLE_INFO.
    let mut buffer = vec![0u64; 2048];
    let length = loop {
        let mut needed = 0;
        let size = (buffer.len() * 8) as u32;
        // SAFETY: Both buffers have the given sizes and outlive the call.
        let result = unsafe {
            EnumerateTraceGuidsEx(
                TraceGuidQueryInfo,
                Some((&raw const *provider).cast()),
                size_of::<GUID>() as u32,
                Some(buffer.as_mut_ptr().cast()),
                size,
                &mut needed,
            )
        };
        if result == ERROR_SUCCESS {
            break needed.min(size) as usize;
        }
        if needed <= size {
            return Err(result);
        }
        buffer.resize(needed as usize / 8 + 256, 0);
    };

    let read = |at: usize, size: usize| (at + size <= length).then(|| buffer.as_ptr().cast::<u8>());
    let mut sessions = Vec::new();
    let Some(start) = read(0, size_of::<TRACE_GUID_INFO>()) else {
        return Ok(sessions);
    };
    // SAFETY: `read` checked that this many bytes were written, and any bytes are valid.
    let info: TRACE_GUID_INFO = unsafe { start.cast::<TRACE_GUID_INFO>().read_unaligned() };
    let mut at = size_of::<TRACE_GUID_INFO>();
    for _ in 0..info.InstanceCount {
        let Some(start) = read(at, size_of::<TRACE_PROVIDER_INSTANCE_INFO>()) else {
            break;
        };
        // SAFETY: As above.
        let instance: TRACE_PROVIDER_INSTANCE_INFO = unsafe {
            start
                .add(at)
                .cast::<TRACE_PROVIDER_INSTANCE_INFO>()
                .read_unaligned()
        };
        let mut entry = at + size_of::<TRACE_PROVIDER_INSTANCE_INFO>();
        for _ in 0..instance.EnableCount {
            let Some(start) = read(entry, size_of::<TRACE_ENABLE_INFO>()) else {
                break;
            };
            // SAFETY: As above.
            let enabled: TRACE_ENABLE_INFO = unsafe {
                start
                    .add(entry)
                    .cast::<TRACE_ENABLE_INFO>()
                    .read_unaligned()
            };
            if enabled.IsEnabled != 0 {
                sessions.push(enabled.LoggerId);
            }
            entry += size_of::<TRACE_ENABLE_INFO>();
        }
        if instance.NextOffset == 0 {
            break;
        }
        at += instance.NextOffset as usize;
    }
    Ok(sessions)
}

/// False if there was nothing to stop.
pub fn stop(session: &str) -> bool {
    control(session, EVENT_TRACE_CONTROL_STOP)
        .inspect_err(|error| tracing::debug!(session, ?error, "session not stopped"))
        .is_ok()
}

/// Stops the sessions of TestIng-bench processes that no longer exist. Returns their names.
pub fn stop_abandoned() -> Vec<String> {
    let mut sessions = sessions();
    sessions.retain(|name| owner(name).is_some_and(|owner| !is_running(owner)) && stop(name));
    sessions
}

/// The names of the open sessions that we may see.
pub fn sessions() -> Vec<String> {
    let mut all = vec![Properties::new(); MAX_SESSIONS];
    let mut pointers: Vec<*mut EVENT_TRACE_PROPERTIES> = all
        .iter_mut()
        .map(|properties| (&raw mut *properties).cast())
        .collect();
    let mut count = 0;
    // SAFETY: Every pointer is to a buffer that says how large it is, and all of them outlive the
    // call.
    let result = unsafe { QueryAllTracesW(&mut pointers, &mut count) };
    if result != ERROR_SUCCESS {
        tracing::warn!(?result, "cannot list trace sessions");
    }
    all.iter()
        .take(count as usize)
        .map(Properties::name)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_belong_to_the_process_that_made_them() {
        let name = session_name();
        assert_ne!(name, session_name());
        let (pid, started) = owner(&name).unwrap();
        assert_eq!(pid, std::process::id());
        assert!(is_running((pid, started)));
        assert!(!is_running((pid, started + 1)));
        assert_eq!(owner("PresentMon"), None);
        assert_eq!(owner("TestIng-bench-x"), None);
        assert!(!capturing(&name));
        assert!(!stop(&name));
    }
}
