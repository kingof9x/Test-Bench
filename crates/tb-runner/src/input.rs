//! Replays scripted key presses and clicks, for reaching a benchmark scene.

use std::{
    path::Path,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use tb_core::{InputAction, InputStep};

use crate::engine::Control;

/// How far off a step may be.
const PRECISION: Duration = Duration::from_millis(10);
/// How long to wait for the tested program to come to the front.
const FOCUS_WAIT: Duration = Duration::from_secs(5);

/// Finds mistakes in a script: a typo should not surface ten minutes into a session.
pub fn check(script: &[InputStep]) -> Result<()> {
    for step in script {
        if !step.at_s.is_finite() || step.at_s < 0.0 {
            bail!("a scripted input step has no valid time");
        }
        if let InputAction::Key { key, .. } = &step.action {
            Chord::parse(key)?;
        }
    }
    Ok(())
}

/// What the player and the measuring loop tell each other.
#[derive(Default)]
pub struct Shared {
    pub done: AtomicBool,
    /// The measured process tree.
    pub pids: Mutex<Vec<u32>>,
}

/// Plays a script against the time since launch. Steps go to whatever window has the focus, so on
/// Windows they are only sent while that window belongs to the tested program.
pub struct Player {
    /// Soonest last.
    steps: Vec<InputStep>,
    backend: Option<os::Backend>,
}

impl Player {
    /// Call before the program is launched. `folder` is for temporary files.
    pub fn new(script: &[InputStep], folder: &Path) -> Result<Self> {
        check(script)?;
        let needs_backend = script
            .iter()
            .any(|step| !matches!(step.action, InputAction::Marker { .. }));
        let mut steps = script.to_vec();
        steps.sort_by(|a, b| b.at_s.total_cmp(&a.at_s));
        let backend = needs_backend
            .then(|| os::Backend::new(folder))
            .transpose()?;
        Ok(Self { steps, backend })
    }

    /// Plays the script until it is over or `shared.done` is set. Returns what went wrong.
    pub fn play(mut self, origin: Instant, control: &Control, shared: &Shared) -> Vec<String> {
        let mut problems = Vec::new();
        while let Some(step) = self.steps.pop() {
            let due = Duration::from_secs_f64(step.at_s.min(1e6));
            while origin.elapsed() < due {
                if shared.done.load(Ordering::Relaxed) {
                    let left = self.steps.len() + 1;
                    tracing::info!(left, "the run ended before the input script did");
                    return problems;
                }
                thread::sleep(PRECISION.min(due.saturating_sub(origin.elapsed())));
            }
            tracing::debug!(?step, "input");
            let at_s = step.at_s;
            if let Err(error) = self.act(step.action, control, shared) {
                let problem = format!("The scripted input at {at_s} s was not sent: {error:#}");
                tracing::warn!("{problem}");
                problems.push(problem);
            }
        }
        problems
    }

    fn act(&mut self, action: InputAction, control: &Control, shared: &Shared) -> Result<()> {
        if let InputAction::Marker { label } = action {
            control.marker(label);
            return Ok(());
        }
        let start = Instant::now();
        loop {
            let pids = shared.pids.lock().unwrap_or_else(PoisonError::into_inner);
            if os::in_front(&pids) {
                break;
            }
            drop(pids);
            if shared.done.load(Ordering::Relaxed) || start.elapsed() > FOCUS_WAIT {
                bail!("another program was in front of the tested one");
            }
            thread::sleep(PRECISION);
        }
        let backend = self.backend.as_mut().context("no input backend")?;
        match action {
            InputAction::Marker { .. } => Ok(()),
            InputAction::Key { key, hold_ms } => {
                // Games poll the keyboard once a frame and miss anything shorter.
                let hold = Duration::from_millis(u64::from(hold_ms.clamp(40, 60_000)));
                backend.key(&Chord::parse(&key)?, hold, &shared.done)
            }
            InputAction::Text { text } => backend.text(&text),
            InputAction::Click { x, y } => backend.click(x, y),
        }
    }
}

/// A key with modifiers, such as `ctrl+shift+p`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chord {
    pub modifiers: Vec<Key>,
    pub key: Key,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    /// Windows virtual-key code.
    pub vk: u16,
    /// Linux input event code, as in `linux/input-event-codes.h`.
    pub evdev: u16,
    /// Needs the "extended" flag on Windows (arrows and the block above them).
    pub extended: bool,
}

impl Chord {
    pub fn parse(text: &str) -> Result<Self> {
        let mut keys = Vec::new();
        for name in text.split('+') {
            let name = name.trim().to_lowercase();
            keys.push(key(&name).with_context(|| {
                format!(
                    "\"{text}\" is not a known key. Use names such as a, 5, f5, enter, esc, space, \
                     tab, up, pageup, or combinations such as ctrl+shift+p"
                )
            })?);
        }
        let key = keys.pop().expect("split gives at least one part");
        const MODIFIERS: [u16; 4] = [0x11, 0x12, 0x10, 0x5B];
        if keys.iter().any(|key| !MODIFIERS.contains(&key.vk)) {
            bail!("in \"{text}\", only ctrl, alt, shift and win can come before the +");
        }
        Ok(Self {
            modifiers: keys,
            key,
        })
    }
}

fn key(name: &str) -> Option<Key> {
    let plain = |vk, evdev| {
        Some(Key {
            vk,
            evdev,
            extended: false,
        })
    };
    let extended = |vk, evdev| {
        Some(Key {
            vk,
            evdev,
            extended: true,
        })
    };
    if let &[c] = name.as_bytes() {
        const ROWS: [(&[u8], u16); 3] = [(b"qwertyuiop", 16), (b"asdfghjkl", 30), (b"zxcvbnm", 44)];
        if c.is_ascii_lowercase() {
            let evdev = ROWS
                .iter()
                .find_map(|(row, first)| Some(first + row.iter().position(|k| *k == c)? as u16))?;
            return plain(u16::from(c.to_ascii_uppercase()), evdev);
        }
        if c.is_ascii_digit() {
            let digit = u16::from(c - b'0');
            return plain(u16::from(c), if digit == 0 { 11 } else { digit + 1 });
        }
    }
    if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<u16>().ok()) {
        let evdev = match n {
            1..=10 => 58 + n,
            11 | 12 => 76 + n,
            _ => return None,
        };
        return plain(0x6F + n, evdev);
    }
    match name {
        "ctrl" | "control" => plain(0x11, 29),
        "alt" => plain(0x12, 56),
        "shift" => plain(0x10, 42),
        "win" | "super" => extended(0x5B, 125),
        "enter" | "return" => plain(0x0D, 28),
        "esc" | "escape" => plain(0x1B, 1),
        "space" => plain(0x20, 57),
        "tab" => plain(0x09, 15),
        "backspace" => plain(0x08, 14),
        "up" => extended(0x26, 103),
        "down" => extended(0x28, 108),
        "left" => extended(0x25, 105),
        "right" => extended(0x27, 106),
        "home" => extended(0x24, 102),
        "end" => extended(0x23, 107),
        "pageup" => extended(0x21, 104),
        "pagedown" => extended(0x22, 109),
        "insert" => extended(0x2D, 110),
        "delete" => extended(0x2E, 111),
        _ => None,
    }
}

#[cfg(windows)]
mod os {
    use std::{
        path::Path,
        sync::atomic::{AtomicBool, Ordering},
        thread,
        time::{Duration, Instant},
    };

    use anyhow::{Result, bail};
    use windows::Win32::UI::{
        Input::KeyboardAndMouse::{
            INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
            KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE,
            MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
            MOUSEINPUT, MapVirtualKeyW, SendInput, VIRTUAL_KEY,
        },
        WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, SetCursorPos},
    };

    use super::{Chord, Key};

    /// Whether the window with the focus belongs to one of these processes.
    pub fn in_front(pids: &[u32]) -> bool {
        let mut pid = 0;
        // SAFETY: a null window is allowed and leaves `pid` at 0, which is never in the list.
        unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
        pid != 0 && pids.contains(&pid)
    }

    pub struct Backend;

    impl Backend {
        pub fn new(_folder: &Path) -> Result<Self> {
            Ok(Self)
        }

        pub fn key(&mut self, chord: &Chord, hold: Duration, done: &AtomicBool) -> Result<()> {
            let keys: Vec<&Key> = chord.modifiers.iter().chain([&chord.key]).collect();
            for key in &keys {
                send(&[press(key, false)])?;
            }
            let start = Instant::now();
            while start.elapsed() < hold && !done.load(Ordering::Relaxed) {
                thread::sleep(super::PRECISION.min(hold.saturating_sub(start.elapsed())));
            }
            for key in keys.iter().rev() {
                send(&[press(key, true)])?;
            }
            Ok(())
        }

        pub fn text(&mut self, text: &str) -> Result<()> {
            for unit in text.encode_utf16() {
                let event = |flags| keyboard(0, unit, KEYEVENTF_UNICODE | flags);
                send(&[event(KEYBD_EVENT_FLAGS(0)), event(KEYEVENTF_KEYUP)])?;
                thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        }

        pub fn click(&mut self, x: i32, y: i32) -> Result<()> {
            // SAFETY: takes two integers.
            unsafe { SetCursorPos(x, y)? };
            thread::sleep(Duration::from_millis(30));
            send(&[mouse(MOUSEEVENTF_LEFTDOWN)])?;
            thread::sleep(Duration::from_millis(50));
            send(&[mouse(MOUSEEVENTF_LEFTUP)])
        }
    }

    /// Games often read scan codes and ignore virtual keys.
    fn press(key: &Key, up: bool) -> INPUT {
        // SAFETY: a pure lookup.
        let scan = unsafe { MapVirtualKeyW(u32::from(key.vk), MAPVK_VK_TO_VSC) } as u16;
        let mut flags = KEYEVENTF_SCANCODE;
        if key.extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if up {
            flags |= KEYEVENTF_KEYUP;
        }
        keyboard(key.vk, scan, flags)
    }

    fn keyboard(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        }
    }

    fn mouse(flags: MOUSE_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        }
    }

    fn send(events: &[INPUT]) -> Result<()> {
        // SAFETY: `events` is a valid slice, and the size is that of its elements.
        let sent = unsafe { SendInput(events, size_of::<INPUT>() as i32) };
        if sent as usize != events.len() {
            bail!(
                "Windows blocked the scripted input. This happens when the program in front runs \
                 as administrator and TestIng-bench does not"
            );
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::{
        env,
        ffi::CString,
        fs::{self, File, OpenOptions},
        io::Write,
        os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
        path::Path,
        process::{Command, Stdio},
        sync::atomic::AtomicBool,
        thread,
        time::{Duration, Instant},
    };

    use anyhow::{Context, Result, bail};

    use super::Chord;
    use crate::launch::find;

    const HELPER_START: Duration = Duration::from_secs(5);

    /// Wayland keeps this secret, so the input goes to whatever has the focus.
    pub fn in_front(_pids: &[u32]) -> bool {
        true
    }

    /// Every process below ours counts as part of the measured program. So the input commands are
    /// run by a shell that systemd starts for us, and that reads them from a pipe.
    pub struct Backend {
        shell: File,
        ydotool: bool,
    }

    impl Backend {
        pub fn new(folder: &Path) -> Result<Self> {
            let wayland = env::var_os("WAYLAND_DISPLAY").is_some();
            let (ydotool, xdotool) = (find("ydotool").is_some(), find("xdotool").is_some());
            if !ydotool && !xdotool {
                bail!(
                    "scripted input needs ydotool (Wayland) or xdotool (X11). Install one of them"
                );
            }
            Self::start(
                folder,
                ydotool && (wayland || !xdotool),
                env::var_os("PATH").as_deref(),
            )
        }

        pub(super) fn start(
            folder: &Path,
            ydotool: bool,
            search: Option<&std::ffi::OsStr>,
        ) -> Result<Self> {
            let pipe = fs::canonicalize(folder)?.join("input.pipe");
            let _ = fs::remove_file(&pipe);
            let name = CString::new(pipe.as_os_str().as_bytes())?;
            // SAFETY: `name` is a valid C string.
            if unsafe { libc::mkfifo(name.as_ptr(), 0o600) } != 0 {
                return Err(std::io::Error::last_os_error())
                    .context("could not make the input pipe");
            }
            let mut start = Command::new("systemd-run");
            start.args(["--user", "--quiet", "--collect"]);
            let mut pass_on = |name: &str, value: &std::ffi::OsStr| {
                let mut setting = std::ffi::OsString::from(format!("--setenv={name}="));
                setting.push(value);
                start.arg(setting);
            };
            for name in ["DISPLAY", "WAYLAND_DISPLAY", "XAUTHORITY", "YDOTOOL_SOCKET"] {
                if let Some(value) = env::var_os(name) {
                    pass_on(name, &value);
                }
            }
            if let Some(search) = search {
                pass_on("PATH", search);
            }
            let status = start
                .args(["--", "/bin/sh"])
                .arg(&pipe)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .status()
                .context("scripted input needs systemd-run")?;
            if !status.success() {
                bail!("systemd did not start the helper for scripted input");
            }
            let asked = Instant::now();
            loop {
                // Without a reader, opening fails instead of waiting forever.
                let opened = OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&pipe);
                match opened {
                    Ok(shell) => {
                        let _ = fs::remove_file(&pipe);
                        return Ok(Self { shell, ydotool });
                    }
                    Err(error) if asked.elapsed() > HELPER_START => {
                        return Err(error).context("the helper for scripted input did not start");
                    }
                    Err(_) => thread::sleep(Duration::from_millis(10)),
                }
            }
        }

        fn send(&mut self, line: &str) -> Result<()> {
            // In one write, so the shell never sees half a line.
            let line = format!("{line}\n");
            self.shell
                .write_all(line.as_bytes())
                .context("the input helper has stopped")
        }

        pub fn key(&mut self, chord: &Chord, hold: Duration, _done: &AtomicBool) -> Result<()> {
            let keys: Vec<_> = chord.modifiers.iter().chain([&chord.key]).collect();
            let hold = hold.as_secs_f64();
            // xdotool takes X keycodes, which are evdev codes plus 8.
            let line = if self.ydotool {
                let events = |up: bool| {
                    let codes = keys
                        .iter()
                        .map(|key| format!("{}:{}", key.evdev, u8::from(!up)));
                    let mut codes: Vec<_> = codes.collect();
                    if up {
                        codes.reverse();
                    }
                    codes.join(" ")
                };
                format!(
                    "ydotool key {}; sleep {hold}; ydotool key {}",
                    events(false),
                    events(true)
                )
            } else {
                let codes: Vec<_> = keys.iter().map(|key| (key.evdev + 8).to_string()).collect();
                let up: Vec<_> = codes.iter().rev().cloned().collect();
                format!(
                    "xdotool keydown {}; sleep {hold}; xdotool keyup {}",
                    codes.join(" "),
                    up.join(" ")
                )
            };
            self.send(&line)
        }

        pub fn text(&mut self, text: &str) -> Result<()> {
            let quoted = text.replace('\'', r"'\''").replace('\n', " ");
            let tool = if self.ydotool { "ydotool" } else { "xdotool" };
            self.send(&format!("{tool} type -- '{quoted}'"))
        }

        pub fn click(&mut self, x: i32, y: i32) -> Result<()> {
            self.send(&if self.ydotool {
                format!("ydotool mousemove --absolute -x {x} -y {y}; ydotool click 0xC0")
            } else {
                format!("xdotool mousemove {x} {y} click 1")
            })
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod os {
    use std::{path::Path, sync::atomic::AtomicBool, time::Duration};

    use anyhow::{Result, bail};

    use super::Chord;

    pub fn in_front(_pids: &[u32]) -> bool {
        true
    }

    pub enum Backend {}

    impl Backend {
        pub fn new(_folder: &Path) -> Result<Self> {
            bail!("scripted input only works on Windows and Linux")
        }
        pub fn key(&mut self, _: &Chord, _: Duration, _: &AtomicBool) -> Result<()> {
            match *self {}
        }
        pub fn text(&mut self, _: &str) -> Result<()> {
            match *self {}
        }
        pub fn click(&mut self, _: i32, _: i32) -> Result<()> {
            match *self {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords_parse_to_both_key_codes() {
        let chord = Chord::parse("Ctrl+Shift+P").unwrap();
        assert_eq!(
            chord.modifiers.iter().map(|k| k.vk).collect::<Vec<_>>(),
            [0x11, 0x10]
        );
        assert_eq!((chord.key.vk, chord.key.evdev), (0x50, 25));
        let code = |name| Chord::parse(name).unwrap().key.evdev;
        assert_eq!(
            [
                code("0"),
                code("1"),
                code("9"),
                code("f1"),
                code("f12"),
                code("m")
            ],
            [11, 2, 10, 59, 88, 50]
        );
        for bad in ["", "a+b", "f13", "banana", "ctrl+"] {
            assert!(Chord::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn markers_play_in_time_order_and_stop_with_the_run() {
        let step = |at_s, label: &str| InputStep {
            at_s,
            action: InputAction::Marker {
                label: label.into(),
            },
        };
        let script = [step(0.06, "end"), step(0.02, "start"), step(60.0, "never")];
        let player = Player::new(&script, Path::new(".")).unwrap();
        let (control, shared) = (Control::new(), Shared::default());
        let origin = Instant::now();
        thread::scope(|scope| {
            let playing = scope.spawn(|| player.play(origin, &control, &shared));
            thread::sleep(Duration::from_millis(200));
            shared.done.store(true, Ordering::Relaxed);
            assert_eq!(playing.join().unwrap(), Vec::<String>::new());
        });
        assert!(origin.elapsed() < Duration::from_secs(5));
        let markers = control.take_markers();
        let labels: Vec<_> = markers.iter().map(|(_, label)| label.as_str()).collect();
        assert_eq!(labels, ["start", "end"]);
        assert!(markers[0].0 - origin >= Duration::from_millis(20));
    }

    #[test]
    fn a_step_without_a_real_time_is_refused() {
        let action = InputAction::Text { text: "a".into() };
        for at_s in [-1.0, f64::NAN, f64::INFINITY] {
            assert!(
                check(&[InputStep {
                    at_s,
                    action: action.clone()
                }])
                .is_err()
            );
        }
    }

    /// Needs a systemd user session, which CI has in the step that sets this variable.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_helper_shell_runs_the_input_commands() {
        use std::{fs, os::unix::fs::PermissionsExt};
        if std::env::var_os("TESTING_BENCH_EXPECT_CGROUP").is_none() {
            return;
        }
        let folder = tempfile::tempdir().unwrap();
        let (tool, log) = (folder.path().join("xdotool"), folder.path().join("log"));
        fs::write(
            &tool,
            format!("#!/bin/sh\necho \"$@\" >> '{}'\n", log.display()),
        )
        .unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        let search = format!("{}:/usr/bin:/bin", folder.path().display());
        let mut backend = os::Backend::start(folder.path(), false, Some(search.as_ref())).unwrap();
        let done = AtomicBool::new(false);
        let chord = Chord::parse("ctrl+a").unwrap();
        backend
            .key(&chord, Duration::from_millis(40), &done)
            .unwrap();
        backend.text("it's").unwrap();
        backend.click(3, 4).unwrap();
        drop(backend);
        let start = Instant::now();
        let expected = "keydown 37 38\nkeyup 38 37\ntype -- it's\nmousemove 3 4 click 1\n";
        while fs::read_to_string(&log).unwrap_or_default() != expected {
            let so_far = fs::read_to_string(&log);
            assert!(start.elapsed() < Duration::from_secs(10), "{so_far:?}");
            thread::sleep(Duration::from_millis(20));
        }
    }
}
