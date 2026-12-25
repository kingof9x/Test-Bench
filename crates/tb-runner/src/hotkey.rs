//! Drops markers while another program has the focus.
//!
//! On Windows this is a global hotkey. Linux desktops don't let one program grab keys everywhere
//! (Wayland forbids it), so there you bind a key to `testing-bench mark` in the desktop's own
//! settings; that command leaves a request file which the running session picks up.

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result};

use crate::{engine::Control, input::Chord};

pub const DEFAULT: &str = "ctrl+alt+m";

/// Requests older than this were meant for something else.
const STALE: Duration = Duration::from_secs(5);

/// Asks whatever session is running to drop a marker now.
pub fn request_marker(folder: &Path, label: &str) -> Result<()> {
    fs::create_dir_all(folder).with_context(|| format!("could not create {}", folder.display()))?;
    let name = tb_core::new_id();
    // Written under another name first, so that a half-written request is never read.
    let draft = folder.join(format!("{name}.tmp"));
    fs::write(&draft, label)?;
    fs::rename(&draft, folder.join(format!("{name}.mark")))?;
    Ok(())
}

/// Passes on the marker requests waiting in `folder`, with the time they were made.
pub fn collect_requests(folder: &Path, control: &Control) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    let mut requests: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "mark"))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    requests.sort();
    for (made, file) in requests {
        let label = fs::read_to_string(&file).unwrap_or_default();
        if fs::remove_file(&file).is_err() {
            continue;
        }
        let age = made.elapsed().unwrap_or_default();
        if let Some(at) = Instant::now().checked_sub(age).filter(|_| age < STALE) {
            control.marker_at(at, label.trim());
        }
    }
}

/// Calls `pressed` whenever the hotkey is pressed, until the process ends. The error explains why
/// that isn't possible.
#[cfg(windows)]
pub fn listen(keys: &str, pressed: impl Fn() + Send + 'static) -> Result<()> {
    use windows::Win32::UI::{
        Input::KeyboardAndMouse::{
            HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
            RegisterHotKey,
        },
        WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY},
    };

    let chord = Chord::parse(keys)?;
    let modifiers = chord.modifiers.iter().fold(MOD_NOREPEAT, |all, key| {
        all | match key.vk {
            0x11 => MOD_CONTROL,
            0x12 => MOD_ALT,
            0x10 => MOD_SHIFT,
            0x5B => MOD_WIN,
            _ => HOT_KEY_MODIFIERS(0),
        }
    });
    let (report, result) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // The hotkey belongs to the thread that registers it, and arrives in its message queue.
        // SAFETY: no window handle is needed; the other arguments are plain numbers.
        let registered = unsafe { RegisterHotKey(None, 1, modifiers, u32::from(chord.key.vk)) };
        let ok = registered.is_ok();
        let _ = report.send(registered);
        if !ok {
            return;
        }
        let mut message = MSG::default();
        // SAFETY: `message` is writable for the whole loop.
        while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
            if message.message == WM_HOTKEY {
                pressed();
            }
        }
    });
    result
        .recv()
        .context("the hotkey thread stopped")?
        .with_context(|| {
            format!(
                "The marker hotkey {keys} is taken by another program, so it won't work this time"
            )
        })
}

#[cfg(not(windows))]
pub fn listen(keys: &str, _pressed: impl Fn() + Send + 'static) -> Result<()> {
    Chord::parse(keys)?;
    anyhow::bail!(
        "To drop markers while the game has the focus, bind a key to \"testing-bench mark\" in \
         your desktop's keyboard settings"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_reach_the_session_once_and_in_order() {
        let folder = tempfile::tempdir().unwrap();
        let control = Control::new();
        collect_requests(&folder.path().join("missing"), &control);
        request_marker(folder.path(), "one").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        request_marker(folder.path(), "two").unwrap();
        collect_requests(folder.path(), &control);
        collect_requests(folder.path(), &control);
        let labels: Vec<_> = control
            .take_markers()
            .into_iter()
            .map(|(_, label)| label)
            .collect();
        assert_eq!(labels, ["one", "two"]);
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);
    }
}
