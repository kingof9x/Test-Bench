//! Finding other programs, and asking them questions without getting stuck.

use std::{
    env,
    ffi::OsStr,
    path::{Path, PathBuf},
};

/// Looks a program up in `PATH`. On Windows `.exe` may be left out.
pub(crate) fn find(name: &str) -> Option<PathBuf> {
    find_in(env::var_os("PATH")?.as_os_str(), name)
}

fn find_in(path: &OsStr, name: &str) -> Option<PathBuf> {
    env::split_paths(path)
        .filter(|folder| folder.is_absolute())
        .find_map(|folder| runnable(&folder.join(name)))
}

/// The file that would be started for this path, if there is one.
pub(crate) fn runnable(path: &Path) -> Option<PathBuf> {
    if cfg!(windows) && path.extension().is_none() {
        let with_exe = path.with_extension("exe");
        if with_exe.is_file() {
            return Some(with_exe);
        }
    }
    (path.is_file() && is_executable(path)).then(|| path.to_owned())
}

#[cfg(unix)]
pub(crate) fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
}

#[cfg(windows)]
pub(crate) fn is_executable(_path: &Path) -> bool {
    true
}

#[cfg(target_os = "linux")]
pub(crate) use run::output;

#[cfg(target_os = "linux")]
mod run {
    use std::{
        collections::HashSet,
        io::Read,
        process::{Command, Stdio},
        sync::{Mutex, PoisonError, mpsc},
        thread,
        time::{Duration, Instant},
    };

    use tracing::{debug, warn};

    const TIMEOUT: Duration = Duration::from_secs(2);

    /// Programs that once took too long. Asking again before every run would only cost time.
    static STUCK: Mutex<Option<HashSet<String>>> = Mutex::new(None);

    /// What a program prints. `None` if it is not installed, fails, or takes longer than two
    /// seconds.
    pub(crate) fn output(program: &str, args: &[&str]) -> Option<String> {
        output_within(program, args, TIMEOUT)
    }

    fn output_within(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
        let stuck = || STUCK.lock().unwrap_or_else(PoisonError::into_inner);
        if stuck().as_ref().is_some_and(|set| set.contains(program)) {
            return None;
        }

        let start = Instant::now();
        let mut child = match Command::new(program)
            .args(args)
            .env("LC_ALL", "C.UTF-8")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                debug!(program, %error, "could not start a helper program");
                return None;
            }
        };

        // Read on a thread of its own. It may stay blocked when a grandchild keeps the pipe open,
        // so nothing waits for the thread itself.
        let (sender, receiver) = mpsc::channel();
        let mut stdout = child.stdout.take()?;
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stdout.read_to_end(&mut bytes);
            let _ = sender.send(bytes);
        });

        let bytes = receiver.recv_timeout(timeout).ok();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if bytes.is_some() && start.elapsed() < timeout => {
                    thread::sleep(Duration::from_millis(2));
                }
                _ => break None,
            }
        };
        let (Some(bytes), Some(status)) = (bytes, status) else {
            warn!(
                program,
                ?args,
                ?timeout,
                "a helper program did not finish in time"
            );
            let _ = child.kill();
            let _ = child.wait();
            stuck().get_or_insert_default().insert(program.to_owned());
            return None;
        };
        debug!(program, ?args, %status, elapsed = ?start.elapsed(), "asked a helper program");
        status
            .success()
            .then(|| String::from_utf8_lossy(&bytes).into_owned())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn returns_output_and_survives_a_hang() {
            assert_eq!(output("echo", &["hi"]).as_deref(), Some("hi\n"));
            assert_eq!(output("false", &[]), None);
            assert_eq!(output("no-such-program-here", &[]), None);

            let start = Instant::now();
            assert_eq!(
                output_within("sleep", &["5"], Duration::from_millis(100)),
                None
            );
            assert!(start.elapsed() < Duration::from_secs(2));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn finds_a_program_in_the_search_path() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder
            .path()
            .join(if cfg!(windows) { "demo.exe" } else { "demo" });
        fs::write(&file, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(find_in(folder.path().as_os_str(), "demo"), None);
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(find_in(folder.path().as_os_str(), "demo"), Some(file));
        assert_eq!(find_in(folder.path().as_os_str(), "other"), None);
    }
}
