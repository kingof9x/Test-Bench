//! Turns a variant's launch recipe into something that can be started.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail};
use tb_core::{LaunchSpec, Os, Priority, Variant};

pub enum Recipe {
    /// Start this; it and everything it starts is the measured tree.
    Launch(Command),
    /// Wait for a program with this name, after running the command (if any) that makes it start.
    Attach {
        process_name: String,
        trigger: Option<Command>,
    },
}

/// `extra_env` is added first, so the variant's own variables win. Only the MangoHud settings are
/// combined, because the capture needs its own.
pub fn recipe(variant: &Variant, extra_env: &[(String, String)]) -> Result<Recipe> {
    if !variant.launch.runs_on(Os::current()) {
        bail!(
            "\"{}\" can't run on {}",
            variant.name,
            Os::current().label()
        );
    }
    let mut env: Vec<(String, String)> = extra_env.to_vec();
    for (key, value) in &variant.env {
        let ours = env.iter_mut().find(|(k, _)| k == key);
        match ours {
            Some((_, ours)) if key == "MANGOHUD_CONFIG" => {
                *ours = tb_frames::merge_mangohud_config(value, ours);
            }
            _ => env.push((key.clone(), value.clone())),
        }
    }

    let mut command = match &variant.launch {
        LaunchSpec::Exe { path, args, cwd } => {
            let program = PathBuf::from(path);
            // A bare name such as "7z" is looked up on PATH; anything with a folder must exist.
            if program.components().count() > 1 && !program.exists() {
                bail!(
                    "{path} doesn't exist. Check the path in the variant \"{}\"",
                    variant.name
                );
            }
            let mut command = Command::new(&program);
            command.args(args);
            // Most programs, games above all, expect to start in their own folder.
            let own_folder = program.parent().filter(|p| !p.as_os_str().is_empty());
            if let Some(folder) = cwd.as_deref().map(Path::new).or(own_folder) {
                command.current_dir(folder);
            }
            command
        }
        LaunchSpec::Command { line, cwd } => {
            let mut command = shell(line);
            if let Some(folder) = cwd {
                command.current_dir(folder);
            }
            command
        }
        LaunchSpec::Umu {
            exe,
            args,
            proton_path,
            prefix,
            game_id,
        } => {
            let mut command = Command::new(find("umu-run").context(
                "umu-run isn't installed. Install the package umu-launcher, or launch through Steam",
            )?);
            command.arg(exe).args(args);
            command.env("GAMEID", game_id.as_deref().unwrap_or("umu-default"));
            if let Some(path) = proton_path {
                command.env("PROTONPATH", path);
            }
            if let Some(prefix) = prefix {
                command.env("WINEPREFIX", prefix);
            }
            if let Some(folder) = Path::new(exe).parent().filter(|p| p.is_dir()) {
                command.current_dir(folder);
            }
            command
        }
        LaunchSpec::Wine {
            exe,
            args,
            prefix,
            wine_bin,
        } => {
            let wine = match wine_bin {
                Some(path) => PathBuf::from(path),
                None => find("wine").context("wine isn't installed")?,
            };
            let mut command = Command::new(wine);
            command.arg(exe).args(args);
            if let Some(prefix) = prefix {
                command.env("WINEPREFIX", prefix);
            }
            if let Some(folder) = Path::new(exe).parent().filter(|p| p.is_dir()) {
                command.current_dir(folder);
            }
            command
        }
        LaunchSpec::Steam {
            app_id,
            process_name,
            args,
        } => {
            let steam = steam().context("Steam wasn't found on this machine")?;
            // Steam must not become part of the measured tree or be stopped with it.
            let mut trigger = if cfg!(target_os = "linux") && find("systemd-run").is_some() {
                let mut command = Command::new("systemd-run");
                command
                    .args(["--user", "--quiet", "--collect", "--"])
                    .arg(steam);
                command
            } else {
                Command::new(steam)
            };
            trigger.arg("-applaunch").arg(app_id.to_string()).args(args);
            return Ok(Recipe::Attach {
                process_name: process_name.clone(),
                trigger: Some(trigger),
            });
        }
        LaunchSpec::Attach { process_name } => {
            return Ok(Recipe::Attach {
                process_name: process_name.clone(),
                trigger: None,
            });
        }
    };
    command.envs(env);
    on_linux_set_scheduling(&mut command, variant);
    Ok(Recipe::Launch(command))
}

#[cfg(windows)]
fn shell(line: &str) -> Command {
    use std::os::windows::process::CommandExt;
    let mut command = Command::new("cmd");
    // /S with outer quotes makes cmd take the line exactly as written.
    command.raw_arg(format!("/D /S /C \"{line}\""));
    command
}

#[cfg(not(windows))]
fn shell(line: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", line]);
    command
}

/// Looks a program up on PATH.
pub fn find(name: &str) -> Option<PathBuf> {
    let file = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    let path: OsString = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|folder| folder.join(&file))
        .find(|p| p.is_file())
}

#[cfg(windows)]
fn steam() -> Option<PathBuf> {
    use windows_registry::{CURRENT_USER, LOCAL_MACHINE};
    let user = CURRENT_USER
        .open(r"Software\Valve\Steam")
        .and_then(|key| key.get_string("SteamExe"))
        .ok()
        .map(PathBuf::from);
    let machine = LOCAL_MACHINE
        .open(r"SOFTWARE\WOW6432Node\Valve\Steam")
        .and_then(|key| key.get_string("InstallPath"))
        .ok()
        .map(|folder| PathBuf::from(folder).join("steam.exe"));
    user.into_iter().chain(machine).find(|path| path.is_file())
}

#[cfg(not(windows))]
fn steam() -> Option<PathBuf> {
    find("steam")
}

#[cfg(not(target_os = "linux"))]
fn on_linux_set_scheduling(_command: &mut Command, _variant: &Variant) {}

#[cfg(target_os = "linux")]
fn on_linux_set_scheduling(command: &mut Command, variant: &Variant) {
    use std::os::unix::process::CommandExt;
    let nice = match variant.priority {
        Priority::Low => 10,
        Priority::Normal => 0,
        Priority::High => -5,
    };
    let affinity = variant.affinity.filter(|mask| *mask != 0);
    if nice == 0 && affinity.is_none() {
        return;
    }
    // SAFETY: runs between fork and exec, and only makes system calls on local data. Failing to
    // raise the priority needs no handling: it takes rights most users don't have.
    unsafe {
        command.pre_exec(move || {
            if nice != 0 {
                libc::setpriority(libc::PRIO_PROCESS, 0, nice);
            }
            if let Some(mask) = affinity {
                let mut set: libc::cpu_set_t = std::mem::zeroed();
                for cpu in (0..64).filter(|cpu| mask >> cpu & 1 == 1) {
                    libc::CPU_SET(cpu, &mut set);
                }
                if libc::sched_setaffinity(0, size_of_val(&set), &set) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

/// Windows gives a new process its parent's CPU affinity, so ours is changed around the launch.
/// The priority class is not inherited and is set on the program right after.
#[cfg(windows)]
pub struct Scheduling {
    restore: Option<usize>,
}

#[cfg(windows)]
impl Scheduling {
    pub fn before(variant: &Variant) -> Self {
        use windows::Win32::System::Threading::{
            GetCurrentProcess, GetProcessAffinityMask, SetProcessAffinityMask,
        };
        let mut restore = None;
        if let Some(mask) = variant.affinity.filter(|mask| *mask != 0) {
            let (mut own, mut system) = (0, 0);
            // SAFETY: the pseudo handle is always valid and both outputs are writable.
            let set = unsafe {
                GetProcessAffinityMask(GetCurrentProcess(), &mut own, &mut system)
                    .and_then(|()| SetProcessAffinityMask(GetCurrentProcess(), mask as usize))
            };
            match set {
                Ok(()) => restore = Some(own),
                Err(error) => tracing::warn!(%error, mask, "could not set the CPU affinity"),
            }
        }
        Self { restore }
    }

    pub fn after(self, variant: &Variant, pid: Option<u32>) {
        use windows::Win32::{
            Foundation::CloseHandle,
            System::Threading::{
                BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, HIGH_PRIORITY_CLASS, OpenProcess,
                PROCESS_SET_INFORMATION, SetPriorityClass, SetProcessAffinityMask,
            },
        };
        if let Some(own) = self.restore {
            // SAFETY: the pseudo handle is always valid.
            if let Err(error) = unsafe { SetProcessAffinityMask(GetCurrentProcess(), own) } {
                tracing::warn!(%error, "could not restore our own CPU affinity");
            }
        }
        let class = match variant.priority {
            Priority::Normal => return,
            Priority::Low => BELOW_NORMAL_PRIORITY_CLASS,
            Priority::High => HIGH_PRIORITY_CLASS,
        };
        let Some(pid) = pid else { return };
        // SAFETY: the handle returned by `OpenProcess` is used and closed here only.
        let set = unsafe {
            OpenProcess(PROCESS_SET_INFORMATION, false, pid).and_then(|process| {
                let set = SetPriorityClass(process, class);
                let _ = CloseHandle(process);
                set
            })
        };
        if let Err(error) = set {
            tracing::warn!(%error, pid, "could not set the priority");
        }
    }
}

#[cfg(not(windows))]
pub struct Scheduling;

#[cfg(not(windows))]
impl Scheduling {
    pub fn before(_variant: &Variant) -> Self {
        Self
    }
    pub fn after(self, _variant: &Variant, _pid: Option<u32>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exe(path: &str) -> Variant {
        Variant::new(
            "v",
            LaunchSpec::Exe {
                path: path.into(),
                args: vec!["a b".into()],
                cwd: None,
            },
        )
    }

    #[test]
    fn a_missing_program_is_explained() {
        let error = recipe(&exe("/no/such/program"), &[])
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("doesn't exist"), "{error}");
    }

    #[test]
    fn a_program_starts_in_its_own_folder_with_its_environment() {
        let own = std::env::current_exe().unwrap();
        let mut variant = exe(own.to_str().unwrap());
        variant.env.insert("X".into(), "variant".into());
        let extra = [
            ("X".to_string(), "extra".to_string()),
            ("Y".to_string(), "1".to_string()),
        ];
        let Ok(Recipe::Launch(command)) = recipe(&variant, &extra) else {
            panic!()
        };
        assert_eq!(command.get_current_dir(), own.parent());
        let value = |name: &str| {
            command
                .get_envs()
                .find(|(key, _)| *key == name)
                .and_then(|(_, value)| value?.to_str())
        };
        assert_eq!((value("X"), value("Y")), (Some("variant"), Some("1")));
    }

    #[test]
    fn shell_lines_keep_their_quotes() {
        let line = if cfg!(windows) {
            r#"echo "a  b" & echo c"#
        } else {
            r#"echo '"a  b"'; echo c"#
        };
        let variant = Variant::new(
            "v",
            LaunchSpec::Command {
                line: line.into(),
                cwd: None,
            },
        );
        let Ok(Recipe::Launch(mut command)) = recipe(&variant, &[]) else {
            panic!()
        };
        let out = String::from_utf8(command.output().unwrap().stdout).unwrap();
        assert!(
            out.contains("\"a  b\"") && out.trim_end().ends_with('c'),
            "{out}"
        );
    }
}
