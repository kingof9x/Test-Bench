//! Which tools and permissions are available, and how to fix what is missing.

use serde::{Deserialize, Serialize};
use tracing::info;

use crate::env::{
    power::{self, Power},
    steam,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Ok,
    /// Works, but something could affect results or a feature is limited.
    Warn,
    /// A feature is unavailable, or the setup would spoil the results.
    Bad,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    pub level: Level,
    /// What was found, in plain language.
    pub detail: String,
    /// What to do about it.
    pub fix: Option<String>,
}

impl Check {
    pub(crate) fn ok(name: &str, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            level: Level::Ok,
            detail: detail.into(),
            fix: None,
        }
    }

    pub(crate) fn warn(name: &str, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            level: Level::Warn,
            fix: Some(fix.into()),
            ..Self::ok(name, detail)
        }
    }

    pub(crate) fn bad(name: &str, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            level: Level::Bad,
            ..Self::warn(name, detail, fix)
        }
    }
}

/// Everything `testing-bench doctor` reports beyond the machine itself.
pub fn all() -> Vec<Check> {
    let mut checks = vec![power(&power::read())];
    checks.extend(frame_capture());
    checks.push(match steam::root() {
        Some(path) => Check::ok("Steam", format!("found in {}", path.display())),
        None => Check::warn(
            "Steam",
            "not found",
            "Only needed to test Steam games: install Steam and start it once.",
        ),
    });
    checks.extend(imp::more());
    for check in &checks {
        info!(name = check.name, level = ?check.level, detail = check.detail, "check");
    }
    checks
}

/// Whether frame times can be recorded.
pub(crate) fn frame_capture() -> Vec<Check> {
    imp::frame_capture()
}

pub(crate) fn power(power: &Power) -> Check {
    const NAME: &str = "Power";
    let profile = power.profile.as_deref();
    let detail = match (power.on_battery, profile) {
        (Some(true), Some(profile)) => format!("on battery, {profile}"),
        (Some(true), None) => "on battery".into(),
        (Some(false), Some(profile)) => format!("mains power, {profile}"),
        (Some(false), None) => "mains power".into(),
        (None, Some(profile)) => profile.to_owned(),
        (None, None) => "the system does not say how it is powered".into(),
    };
    if power.on_battery == Some(true) {
        return Check::warn(
            NAME,
            format!("{detail}. Laptops run slower on battery, and slow down as it drains."),
            "Plug in the charger.",
        );
    }
    if power.fast == Some(false) {
        return Check::warn(
            NAME,
            format!("{detail}. This setting may hold the processor back, which adds noise."),
            imp::POWER_FIX,
        );
    }
    Check::ok(NAME, detail)
}

#[cfg(windows)]
mod imp {
    use windows::Win32::{
        Foundation::{CloseHandle, HANDLE},
        Security::{
            CheckTokenMembership, CreateWellKnownSid, GetTokenInformation, PSID,
            SECURITY_MAX_SID_SIZE, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
            WinBuiltinPerfLoggingUsersSid,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    use super::Check;

    pub const POWER_FIX: &str = "Open Settings > System > Power (on laptops: Power & battery) and \
                                 set Power mode to Best performance while testing.";

    pub fn more() -> Vec<Check> {
        Vec::new()
    }

    pub fn frame_capture() -> Vec<Check> {
        let tool = match tb_frames::find_presentmon() {
            Some(path) => Check::ok("PresentMon", format!("found at {}", path.display())),
            None => Check::bad(
                "PresentMon",
                "not found, so frame times and FPS cannot be recorded",
                "Download PresentMon-<version>-x64.exe from \
                 https://github.com/GameTechDev/PresentMon/releases and put it in the same folder \
                 as testing-bench.exe.",
            ),
        };
        let permission = if is_elevated() {
            Check::ok("Frame permission", "running as administrator")
        } else if in_performance_log_users() {
            Check::ok(
                "Frame permission",
                "you are in the Performance Log Users group",
            )
        } else {
            Check::bad(
                "Frame permission",
                "Windows does not let your account record frame times",
                "Open PowerShell as administrator, run this, then sign out of Windows and back in: \
                 Add-LocalGroupMember -SID S-1-5-32-559 -Member (whoami)",
            )
        };
        vec![tool, permission]
    }

    fn is_elevated() -> bool {
        let mut token = HANDLE::default();
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0;
        // SAFETY: the process handle needs no closing, all pointers are valid for the calls, and
        // the length is that of the struct the token is asked for.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
                return false;
            }
            let result = GetTokenInformation(
                token,
                TokenElevation,
                Some((&raw mut elevation).cast()),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            );
            let _ = CloseHandle(token);
            result.is_ok() && elevation.TokenIsElevated != 0
        }
    }

    /// Asks about this sign-in. Someone who was added to the group a moment ago is not in it yet.
    fn in_performance_log_users() -> bool {
        // Room for any SID, aligned as one.
        let mut buffer = [0_u32; SECURITY_MAX_SID_SIZE as usize / 4];
        let sid = PSID(buffer.as_mut_ptr().cast());
        let mut len = SECURITY_MAX_SID_SIZE;
        let mut is_member = false.into();
        // SAFETY: `len` is the size of the buffer behind `sid`, and all pointers are valid for the
        // calls. Without a token the second call checks this thread's user.
        unsafe {
            CreateWellKnownSid(WinBuiltinPerfLoggingUsersSid, None, Some(sid), &mut len)
                .and_then(|()| CheckTokenMembership(None, sid, &mut is_member))
                .is_ok()
                && is_member.as_bool()
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::{env, fs, io, path::Path};

    use super::Check;
    use crate::env::tool;

    pub const POWER_FIX: &str = "Choose the Performance power profile in your desktop's settings, \
                                 or run: powerprofilesctl set performance";

    const RAPL: &str = "/sys/class/powercap/intel-rapl:0/energy_uj";

    pub fn more() -> Vec<Check> {
        vec![
            program(
                "umu-run",
                "umu-run",
                "Only needed to run Windows programs with Proton outside Steam: install the \
                 package umu-launcher.",
            ),
            program(
                "Wine",
                "wine",
                "Only needed for variants that use Wine: install the package wine.",
            ),
            cgroup(),
            cpu_power(),
            input(),
        ]
    }

    /// An optional program and the version it reports.
    fn program(name: &str, command: &str, fix: &str) -> Check {
        let Some(path) = tool::find(command) else {
            return Check::warn(name, "not found", fix);
        };
        let version = tool::output(command, &["--version"]);
        let version = version.as_deref().and_then(|text| text.lines().next());
        Check::ok(
            name,
            match version.map(str::trim).filter(|v| !v.is_empty()) {
                Some(version) => format!("{version} ({})", path.display()),
                None => format!("found at {}", path.display()),
            },
        )
    }

    pub fn frame_capture() -> Vec<Check> {
        let check = program("MangoHud", "mangohud", "");
        vec![if check.fix.is_none() {
            check
        } else {
            Check::bad(
                "MangoHud",
                "not found, so frame times and FPS cannot be recorded",
                "Install the package mangohud (and lib32-mangohud for 32-bit games).",
            )
        }]
    }

    fn cgroup() -> Check {
        const NAME: &str = "Process tracking";
        // SAFETY: always succeeds.
        let uid = unsafe { libc::getuid() };
        let manager = format!("/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service");
        let problem = if !Path::new("/sys/fs/cgroup/cgroup.controllers").exists() {
            "this system does not use cgroup v2"
        } else if !Path::new(&manager).is_dir() {
            "there is no systemd user session"
        } else if tool::find("busctl").is_none() {
            "the program busctl is missing"
        } else if tool::output("busctl", &["--user", "--quiet", "status"]).is_none() {
            "the systemd user session does not answer"
        } else {
            let controllers = fs::read_to_string(format!("{manager}/cgroup.controllers"));
            let controllers = controllers.unwrap_or_default();
            return if controllers.split_whitespace().any(|c| c == "memory") {
                Check::ok(NAME, "cgroup v2 through your systemd user session")
            } else {
                Check::warn(
                    NAME,
                    "cgroup v2 works, but your session may not measure memory peaks",
                    "Run this and restart: sudo mkdir -p /etc/systemd/system/user@.service.d && \
                     printf '[Service]\\nDelegate=cpu cpuset io memory pids\\n' | \
                     sudo tee /etc/systemd/system/user@.service.d/delegate.conf",
                )
            };
        };
        Check::warn(
            NAME,
            format!(
                "{problem}. Totals are added up from /proc instead, which can miss programs that \
                 run very briefly."
            ),
            "Sign in through a normal desktop or SSH session on a distribution that uses systemd.",
        )
    }

    fn cpu_power() -> Check {
        const NAME: &str = "CPU power";
        match fs::read_to_string(RAPL) {
            Ok(_) => Check::ok(NAME, "the processor's energy counter is readable"),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Check::warn(
                NAME,
                "only root may read the processor's energy counter",
                "This allows it for every user, also after a restart: \
                 echo 'z /sys/class/powercap/intel-rapl:*/energy_uj 0444 root root - -' | \
                 sudo tee /etc/tmpfiles.d/testing-bench.conf && \
                 sudo systemd-tmpfiles --create /etc/tmpfiles.d/testing-bench.conf",
            ),
            Err(error) => Check::warn(
                NAME,
                format!("this machine has no energy counter for the processor ({error})"),
                "Nothing to do on most virtual machines. Otherwise try: sudo modprobe \
                 intel_rapl_msr (it also covers AMD).",
            ),
        }
    }

    /// Wayland lets no program type into another one, so there it takes a virtual keyboard.
    fn input() -> Check {
        const NAME: &str = "Scripted input";
        let ydotool = tool::find("ydotool").is_some();
        let xdotool = tool::find("xdotool").is_some();
        let wayland = env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        const FIX: &str = "Only needed to replay key presses: install the package ydotool and run \
                           systemctl --user enable --now ydotool";
        match (ydotool, xdotool, wayland) {
            (true, ..) => Check::ok(NAME, "ydotool found (its service must be running)"),
            (false, true, false) => Check::ok(NAME, "xdotool found"),
            (false, true, true) => Check::warn(
                NAME,
                "only xdotool found, which does not reach Wayland windows",
                FIX,
            ),
            (false, false, _) => Check::warn(NAME, "neither ydotool nor xdotool found", FIX),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_problem_comes_with_a_fix() {
        let checks = all();
        assert!(checks.len() >= 3);
        for check in checks {
            assert!(!check.detail.is_empty());
            let has_fix = check.fix.as_ref().is_some_and(|fix| !fix.is_empty());
            assert_eq!(has_fix, check.level != Level::Ok, "{check:?}");
        }
    }

    #[test]
    fn power_states() {
        let level = |on_battery, fast| {
            power(&Power {
                profile: Some("Plan".into()),
                fast,
                on_battery,
            })
            .level
        };
        assert_eq!(level(Some(false), Some(true)), Level::Ok);
        assert_eq!(level(Some(true), Some(true)), Level::Warn);
        assert_eq!(level(None, Some(false)), Level::Warn);
        assert_eq!(level(None, None), Level::Ok);
    }
}
