//! Runs a session by starting `testing-bench session` and speaking JSON lines with it.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tb_runner::session::{Command, Event, SessionRequest};

/// Asks the window to look for news.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug)]
pub enum LiveMsg {
    Event(Box<Event>),
    /// Nothing more will come. `problem` is set when it ended without finishing the session.
    Ended {
        problem: Option<String>,
    },
}

pub struct LiveHandle {
    pub events: Receiver<LiveMsg>,
    pub commands: Sender<Command>,
    /// Stops the session program without giving it a chance to save the current run.
    pub force_stop: Box<dyn Fn() + Send>,
}

const STDERR_LINES: usize = 12;

/// The command line tool, which has to be in the same folder as this app.
pub fn find_cli() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("TESTING_BENCH_CLI") {
        return Ok(path.into());
    }
    let folder = std::env::current_exe()?
        .parent()
        .context("this app has no folder")?
        .to_owned();
    let names = [
        format!("testing-bench{}", std::env::consts::EXE_SUFFIX),
        // The names CI gives the single-file downloads.
        "testing-bench-windows-x64.exe".into(),
        "testing-bench-linux-x64".into(),
    ];
    for name in &names {
        let path = folder.join(name);
        if path.is_file() {
            return Ok(path);
        }
    }
    bail!(
        "{} was not found in {}. It does the measuring, so keep it in the same folder as this app.",
        names[0],
        folder.display()
    )
}

/// Keeps Windows from opening a console window for the child.
pub fn quiet(command: &mut Process) -> &mut Process {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

pub fn spawn(
    request: &SessionRequest,
    cli: &Path,
    log_dir: Option<PathBuf>,
    wake: Wake,
) -> Result<LiveHandle> {
    let file = std::env::temp_dir().join(format!("testing-bench-{}.json", tb_core::new_id()));
    std::fs::write(&file, serde_json::to_vec(request)?)
        .with_context(|| format!("could not write {}", file.display()))?;
    tracing::info!(cli = %cli.display(), workload = request.workload.name, "starting a session");
    let mut command = Process::new(cli);
    command
        .arg("session")
        .arg("--request")
        .arg(&file)
        .arg("--json");
    watch(command, Some(file), log_dir, wake)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts `command` and turns its output into messages.
fn watch(
    mut command: Process,
    request_file: Option<PathBuf>,
    log_dir: Option<PathBuf>,
    wake: Wake,
) -> Result<LiveHandle> {
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child: Child = quiet(&mut command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("{program} could not be started"))?;
    let (events, receiver) = mpsc::channel();
    let (commands, to_send) = mpsc::channel::<Command>();
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().context("no output pipe")?;
    let stderr = child.stderr.take().context("no error pipe")?;
    let child = Arc::new(Mutex::new(child));
    // Whoever sets this first says how the session ended.
    let ended = Arc::new(AtomicBool::new(false));
    let output_done = Arc::new(AtomicBool::new(false));
    let last_errors = Arc::new(Mutex::new(VecDeque::new()));

    thread::spawn(move || {
        let Some(mut stdin) = stdin else { return };
        for command in to_send {
            let sent = serde_json::to_string(&command)
                .map_err(Into::into)
                .and_then(|json| writeln!(stdin, "{json}").and_then(|()| stdin.flush()));
            match sent {
                Ok(()) => tracing::info!(?command, "sent to the session"),
                Err(error) => {
                    tracing::warn!(%error, ?command, "could not reach the session");
                    return;
                }
            }
        }
    });

    {
        let last_errors = last_errors.clone();
        thread::spawn(move || {
            for line in lines(stderr) {
                tracing::info!(target: "session", "{line}");
                let mut last = lock(&last_errors);
                if last.len() == STDERR_LINES {
                    last.pop_front();
                }
                last.push_back(line);
            }
        });
    }

    {
        let (events, wake) = (events.clone(), wake.clone());
        let (ended, output_done) = (ended.clone(), output_done.clone());
        thread::spawn(move || {
            for line in lines(stdout) {
                match serde_json::from_str::<Event>(&line) {
                    Ok(event) => {
                        let last = matches!(event, Event::SessionFinished { .. });
                        let _ = events.send(LiveMsg::Event(Box::new(event)));
                        if last && !ended.swap(true, Ordering::SeqCst) {
                            tracing::info!("the session finished");
                            let _ = events.send(LiveMsg::Ended { problem: None });
                        }
                        wake();
                    }
                    Err(error) => {
                        tracing::warn!(%error, line, "unexpected output from the session");
                    }
                }
            }
            output_done.store(true, Ordering::SeqCst);
        });
    }

    let waiting = child.clone();
    thread::spawn(move || {
        let status = loop {
            // Not `wait`, which would hold the lock that force_stop needs.
            match lock(&waiting).try_wait() {
                Ok(None) => {}
                Ok(Some(status)) => break status.to_string(),
                Err(error) => break error.to_string(),
            }
            thread::sleep(Duration::from_millis(100));
        };
        // Give the readers time to catch up, but a tested program that is still running can hold
        // the pipes open for good.
        for _ in 0..20 {
            thread::sleep(Duration::from_millis(50));
            if output_done.load(Ordering::SeqCst) {
                break;
            }
        }
        if let Some(file) = request_file {
            let _ = std::fs::remove_file(file);
        }
        if !ended.swap(true, Ordering::SeqCst) {
            let mut problem = format!(
                "The measuring program (testing-bench) stopped before the session was finished ({status}). Runs that had finished are kept."
            );
            let last = lock(&last_errors);
            if !last.is_empty() {
                problem += "\n\nIts last messages were:\n";
                problem += &last.iter().cloned().collect::<Vec<_>>().join("\n");
            }
            if let Some(folder) = &log_dir {
                problem += &format!("\n\nThe log files are in {}", folder.display());
            }
            tracing::error!("{problem}");
            let _ = events.send(LiveMsg::Ended {
                problem: Some(problem),
            });
            wake();
        }
    });

    Ok(LiveHandle {
        events: receiver,
        commands,
        force_stop: Box::new(move || {
            tracing::warn!("force-stopping the session");
            if let Err(error) = lock(&child).kill() {
                tracing::warn!(%error, "could not stop the session program");
            }
        }),
    })
}

/// Lines of text, whatever bytes they contain.
fn lines(pipe: impl std::io::Read) -> impl Iterator<Item = String> {
    BufReader::new(pipe)
        .split(b'\n')
        .map_while(Result::ok)
        .map(|line| String::from_utf8_lossy(&line).trim_end().to_owned())
        .filter(|line| !line.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(script: &str) -> Process {
        let mut command = if cfg!(windows) {
            Process::new("cmd")
        } else {
            Process::new("sh")
        };
        command
            .arg(if cfg!(windows) { "/C" } else { "-c" })
            .arg(script);
        command
    }

    fn all(handle: LiveHandle) -> Vec<LiveMsg> {
        let mut messages = Vec::new();
        while let Ok(message) = handle.events.recv_timeout(Duration::from_secs(10)) {
            let last = matches!(message, LiveMsg::Ended { .. });
            messages.push(message);
            if last {
                break;
            }
        }
        messages
    }

    #[test]
    fn a_crash_is_explained_with_the_last_messages() {
        let handle = watch(
            shell("echo not-json&& echo sad story 1>&2&& exit 3"),
            None,
            Some("the-log-folder".into()),
            Arc::new(|| {}),
        )
        .unwrap();
        let messages = all(handle);
        let [
            LiveMsg::Ended {
                problem: Some(text),
            },
        ] = &messages[..]
        else {
            panic!("{messages:?}");
        };
        assert!(
            text.contains("sad story") && text.contains("the-log-folder"),
            "{text}"
        );
        assert!(text.contains('3'), "{text}");
    }

    #[test]
    fn events_and_commands_are_json_lines() {
        // Prints one event from a file, then echoes back the command it is sent.
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("event.json");
        std::fs::write(&file, "{\"event\":\"note\",\"text\":\"hello\"}\n").unwrap();
        let script = if cfg!(windows) {
            "type event.json&& findstr abort 1>&2&& exit 1"
        } else {
            "cat event.json; head -n 1 >&2; exit 1"
        };
        let mut command = shell(script);
        command.current_dir(folder.path());
        let handle = watch(command, None, None, Arc::new(|| {})).unwrap();
        handle.commands.send(Command::Abort).unwrap();
        let LiveHandle {
            events, commands, ..
        } = handle;
        drop(commands);
        let messages = all(LiveHandle {
            events,
            commands: mpsc::channel().0,
            force_stop: Box::new(|| {}),
        });
        assert!(
            matches!(&messages[0], LiveMsg::Event(e) if matches!(&**e, Event::Note { text } if text == "hello")),
            "{messages:?}"
        );
        assert!(
            matches!(&messages[1], LiveMsg::Ended { problem: Some(p) } if p.contains(r#"{"command":"abort"}"#)),
            "{messages:?}"
        );
    }
}
