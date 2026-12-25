//! Where things live on disk, the log file, and the diagnostics bundle.

use std::{
    backtrace::Backtrace,
    env,
    ffi::OsString,
    fmt::Write as _,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write as _},
    panic,
    path::{Path, PathBuf},
    process,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime},
};

use chrono::Utc;
use serde::Serialize;
use tb_core::{Run, RunMeta, Session};
use tracing_subscriber::{EnvFilter, fmt::time::FormatTime};

use crate::{
    Result, Store,
    redact::Redactor,
    zip_file::{self, Zip, safe_name},
};

/// `%LOCALAPPDATA%\testing-bench` or `~/.local/share/testing-bench`; `TESTING_BENCH_DATA` overrides it.
pub fn data_dir() -> Result<PathBuf> {
    data_dir_from(cfg!(windows), env::home_dir(), |name| env::var_os(name))
}

fn data_dir_from(
    windows: bool,
    home: Option<PathBuf>,
    var: impl Fn(&str) -> Option<OsString>,
) -> Result<PathBuf> {
    let var = |name| {
        var(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    if let Some(folder) = var("TESTING_BENCH_DATA") {
        // Stays the same place for a child process started in another folder.
        return Ok(std::path::absolute(folder)?);
    }
    let (from_system, usual) = if windows {
        (var("LOCALAPPDATA"), "AppData/Local")
    } else {
        // The specification says to ignore a relative path here.
        (
            var("XDG_DATA_HOME").filter(|folder| folder.has_root()),
            ".local/share",
        )
    };
    from_system
        .or_else(|| Some(home?.join(usual)))
        .map(|base| base.join("testing-bench"))
        .ok_or_else(|| {
            "Cannot find your home folder to store results in. \
             Set TESTING_BENCH_DATA to the folder to use."
                .into()
        })
}

pub fn default_db() -> Result<PathBuf> {
    Ok(data_dir()?.join("runs.db"))
}
/// `data_dir()/logs`
pub fn log_dir() -> Result<PathBuf> {
    Ok(data_dir()?.join("logs"))
}

/// Our own crates in more detail than the libraries.
const DEFAULT_LOG: &str = "info,tb_=debug,testing_bench=debug";
const KEEP_LOGS: usize = 100;
const KEEP_LOGS_FOR: Duration = Duration::from_secs(30 * 24 * 60 * 60);

struct UtcMillis;

impl FormatTime for UtcMillis {
    fn format_time(&self, to: &mut tracing_subscriber::fmt::format::Writer) -> std::fmt::Result {
        write!(to, "{}", Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ"))
    }
}

/// Starts logging to a file in `log_dir()`, and records panics there. `program` names the file.
///
/// `TESTING_BENCH_LOG` sets the level, such as `trace` or `warn,tb_runner=debug`. Later calls
/// change nothing and return the same file.
pub fn start_logging(program: &str, version: &str) -> Result<PathBuf> {
    static STARTED: Mutex<Option<PathBuf>> = Mutex::new(None);
    let mut started = STARTED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(path) = &*started {
        return Ok(path.clone());
    }

    let folder = log_dir()?;
    fs::create_dir_all(&folder)?;
    let path = folder.join(format!(
        "{}-{}-{}.log",
        safe_name(program),
        Utc::now().format("%Y%m%d-%H%M%S"),
        process::id()
    ));
    // Nothing is buffered here: every line is with the system before the program goes on, so a
    // crash loses none.
    let mut file = File::options().create(true).append(true).open(&path)?;
    // Written directly, so that it is there whatever level was chosen.
    writeln!(
        file,
        "{program} {version} on {}\ncommand line: {:?}\ndata folder: {}",
        os_description(),
        env::args_os().collect::<Vec<_>>(),
        data_dir()?.display()
    )?;

    let wanted = env::var("TESTING_BENCH_LOG").unwrap_or_default();
    let wanted = wanted.trim();
    let (filter, bad_filter) = match EnvFilter::try_new(wanted) {
        Ok(filter) if !wanted.is_empty() => (filter, None),
        Ok(_) => (EnvFilter::new(DEFAULT_LOG), None),
        Err(error) => (EnvFilter::new(DEFAULT_LOG), Some(error)),
    };
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_timer(UtcMillis)
        .with_ansi(false)
        .with_writer(Arc::new(file))
        .try_init()?;

    let before = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        tracing::error!(
            thread = thread.name().unwrap_or("unnamed"),
            "{info}\n{}",
            Backtrace::force_capture()
        );
        before(info);
    }));

    if let Some(error) = bad_filter {
        tracing::warn!("TESTING_BENCH_LOG is not valid ({error}), using {DEFAULT_LOG}");
    }
    delete_old_logs(&folder, &path, SystemTime::now());
    *started = Some(path.clone());
    Ok(path)
}

fn os_description() -> String {
    let arch = env::consts::ARCH;
    #[cfg(windows)]
    {
        let key =
            windows_registry::LOCAL_MACHINE.open(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
        let read = |name| {
            let value = key.as_ref().ok().and_then(|key| key.get_string(name).ok());
            value.unwrap_or_else(|| "unknown".into())
        };
        format!(
            "Windows build {} ({}), {arch}",
            read("CurrentBuildNumber"),
            read("DisplayVersion")
        )
    }
    #[cfg(not(windows))]
    {
        let read = |path| fs::read_to_string(path).unwrap_or_default();
        let release = read("/etc/os-release");
        let name = release
            .lines()
            .find_map(|line| line.strip_prefix("PRETTY_NAME="))
            .unwrap_or("unknown")
            .trim_matches('"');
        let kernel = read("/proc/sys/kernel/osrelease");
        format!("{name}, {} {}, {arch}", env::consts::OS, kernel.trim())
    }
}

struct Found {
    path: PathBuf,
    modified: SystemTime,
    bytes: u64,
}

/// Files in a folder, newest first. Links are not followed.
fn files_in(folder: &Path, depth: u32) -> Vec<Found> {
    fn walk(folder: &Path, depth: u32, found: &mut Vec<Found>) {
        let entries = match fs::read_dir(folder) {
            Ok(entries) => entries,
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound {
                    tracing::warn!(?folder, %error, "cannot list a folder");
                }
                return;
            }
        };
        for entry in entries.flatten() {
            let Ok(info) = entry.metadata() else { continue };
            if info.is_dir() && depth > 0 {
                walk(&entry.path(), depth - 1, found);
            } else if info.is_file() {
                found.push(Found {
                    path: entry.path(),
                    modified: info.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    bytes: info.len(),
                });
            }
        }
    }
    let mut found = Vec::new();
    walk(folder, depth, &mut found);
    found.sort_by(|a, b| (b.modified, &b.path).cmp(&(a.modified, &a.path)));
    found
}

fn logs_in(folder: &Path) -> Vec<Found> {
    let mut logs = files_in(folder, 0);
    logs.retain(|file| file.path.extension().is_some_and(|e| e == "log"));
    logs
}

fn delete_old_logs(folder: &Path, current: &Path, now: SystemTime) {
    for (index, log) in logs_in(folder).into_iter().enumerate() {
        let age = now.duration_since(log.modified).unwrap_or_default();
        if log.path == current || (index < KEEP_LOGS && age <= KEEP_LOGS_FOR) {
            continue;
        }
        match fs::remove_file(&log.path) {
            Ok(()) => tracing::debug!(path = ?log.path, "deleted an old log"),
            Err(error) => tracing::debug!(path = ?log.path, %error, "cannot delete an old log"),
        }
    }
}

/// Collects everything needed to work out what went wrong into one zip. `doctor` is its text output.
///
/// Home folder, user name and computer name are replaced in all of it.
pub fn write_diagnostics(file: &Path, doctor: &str) -> Result<()> {
    diagnostics(&data_dir()?, file, doctor, &Redactor::for_this_computer())
}

const NEWEST_LOGS: usize = 20;
const NEWEST_SESSIONS: usize = 100;
const NEWEST_RUNS: i64 = 50;
const LOG_BYTES: u64 = 4 << 20;
const ALL_LOG_BYTES: u64 = 40 << 20;
const CAPTURE_BYTES: u64 = 10 << 20;
const ALL_CAPTURE_BYTES: u64 = 50 << 20;

/// A session as it goes into the diagnostics.
#[derive(Serialize)]
struct SessionReport {
    session: Session,
    runs: Vec<RunReport>,
}

#[derive(Serialize)]
struct RunReport {
    meta: RunMeta,
    /// Without its samples.
    run: Option<Run>,
}

fn diagnostics(data: &Path, file: &Path, doctor: &str, redactor: &Redactor) -> Result<()> {
    zip_file::write(file, |zip| {
        let mut about = format!(
            "TestIng-bench {} diagnostics, made {}\n{}\n\n\
             Home folder, user name and computer name were replaced in every file.\n",
            env!("CARGO_PKG_VERSION"),
            Utc::now().format("%Y-%m-%d %H:%M:%S UTC"),
            os_description(),
        );
        zip.add("doctor.txt", redactor.clean(doctor).as_bytes())?;

        let mut logs = logs_in(&data.join("logs"));
        if logs.len() > NEWEST_LOGS {
            let _ = writeln!(about, "Left out {} older logs.", logs.len() - NEWEST_LOGS);
            logs.truncate(NEWEST_LOGS);
        }
        let logs_from = data.join("logs");
        add_texts(
            zip,
            &mut about,
            redactor,
            "logs",
            &logs_from,
            logs,
            LOG_BYTES,
            ALL_LOG_BYTES,
        )?;

        let work = data.join("work");
        let captures = files_in(&work, 4);
        add_texts(
            zip,
            &mut about,
            redactor,
            "work",
            &work,
            captures,
            CAPTURE_BYTES,
            ALL_CAPTURE_BYTES,
        )?;

        // A broken database is one of the things this is for, so carry on without it.
        let database = data.join("runs.db");
        if !database.exists() {
            about.push_str("There is no database yet.\n");
        } else {
            let size = fs::metadata(&database).map_or(0, |info| info.len());
            let _ = writeln!(about, "Database: {size} bytes.");
            match Store::open(&database).and_then(|store| results(&store)) {
                Ok((sessions, runs)) => {
                    for (name, json) in [("sessions.json", sessions), ("runs.json", runs)] {
                        zip.add(name, redactor.clean(&json).as_bytes())?;
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "no results in the diagnostics");
                    let _ = writeln!(about, "The database could not be read: {error}");
                }
            }
        }
        zip.add("about.txt", redactor.clean(&about).as_bytes())
    })?;
    tracing::info!(?file, "wrote diagnostics");
    Ok(())
}

/// Sessions, and runs that belong to none, as JSON without sample streams.
fn results(store: &Store) -> Result<(String, String)> {
    let mut details = store
        .db
        .prepare("SELECT run FROM session_run WHERE id = ?1")?;
    let mut sessions = Vec::new();
    for entry in store.sessions()?.into_iter().take(NEWEST_SESSIONS) {
        let mut session = entry.session;
        // An imported one has the name of another computer.
        session.machine = "<host>".into();
        let runs = entry.runs.into_iter().map(|meta| {
            let text: Option<String> = details.query_row([&meta.id], |row| row.get(0)).ok();
            let run = text.and_then(|text| serde_json::from_str(&text).ok());
            RunReport { meta, run }
        });
        let runs = runs.collect();
        sessions.push(SessionReport { session, runs });
    }

    let mut query = store
        .db
        .prepare("SELECT id FROM run ORDER BY id DESC LIMIT ?1")?;
    let ids: Vec<i64> = query
        .query_map([NEWEST_RUNS], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut runs = Vec::new();
    for id in ids {
        match store.run(id) {
            Ok(Some(mut run)) => {
                run.samples.clear();
                runs.push(run);
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(id, %error, "a run in the database is damaged"),
        }
    }
    Ok((
        serde_json::to_string_pretty(&sessions)?,
        serde_json::to_string_pretty(&runs)?,
    ))
}

#[allow(clippy::too_many_arguments)]
fn add_texts(
    zip: &mut Zip,
    about: &mut String,
    redactor: &Redactor,
    folder: &str,
    from: &Path,
    files: Vec<Found>,
    each: u64,
    mut total: u64,
) -> Result<()> {
    for file in files {
        let name = file.path.strip_prefix(from).unwrap_or(&file.path);
        let name = redactor.clean(&name.to_string_lossy().replace('\\', "/"));
        if total == 0 {
            let _ = writeln!(about, "Left out for size: {folder}/{name}");
            continue;
        }
        match read_text(&file, each.min(total)) {
            Ok(Some(text)) => {
                total = total.saturating_sub(file.bytes.min(each));
                zip.add(
                    &format!("{folder}/{name}"),
                    redactor.clean(&text).as_bytes(),
                )?;
            }
            Ok(None) => {
                // Names inside it could not be replaced.
                let _ = writeln!(
                    about,
                    "Left out because it is not text: {folder}/{name} ({} bytes)",
                    file.bytes
                );
            }
            Err(error) => {
                let _ = writeln!(about, "Could not read {folder}/{name}: {error}");
            }
        }
    }
    Ok(())
}

/// The whole file, or its beginning and its end if it is over the limit. `None` if it is not text.
fn read_text(file: &Found, limit: u64) -> io::Result<Option<String>> {
    let mut opened = File::open(&file.path)?;
    let length = opened.metadata()?.len();
    let mut start = Vec::new();
    let mut end = Vec::new();
    if length <= limit {
        opened.take(limit).read_to_end(&mut start)?;
    } else {
        let head = limit / 8;
        (&mut opened).take(head).read_to_end(&mut start)?;
        opened.seek(SeekFrom::Start(length - (limit - head)))?;
        opened.take(limit - head).read_to_end(&mut end)?;
        // A name cut in two at the join would not be recognised, so keep whole lines only.
        start.truncate(start.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1));
        end.drain(
            ..end
                .iter()
                .position(|b| *b == b'\n')
                .map_or(end.len(), |i| i + 1),
        );
    }
    if start.contains(&0) || end.contains(&0) {
        return Ok(None);
    }
    let mut text = String::from_utf8_lossy(&start).into_owned();
    if length > limit {
        let _ = write!(text, "\n[... shortened from {length} bytes ...]\n\n");
        text.push_str(&String::from_utf8_lossy(&end));
    }
    Ok(Some(text))
}

#[cfg(test)]
mod tests {
    use tb_core::demo;

    use super::*;
    use crate::testing::session_of;

    #[test]
    fn data_goes_where_the_system_wants_it() {
        let root = env::temp_dir();
        let home = root.join("home");
        let dir = |windows, home: Option<&Path>, vars: &[(&str, &Path)]| {
            data_dir_from(windows, home.map(Into::into), |name| {
                let found = vars.iter().find(|(var, _)| *var == name);
                found.map(|(_, value)| value.as_os_str().to_owned())
            })
        };
        let local = root.join("local");
        assert_eq!(
            dir(true, Some(&home), &[("LOCALAPPDATA", &local)]).unwrap(),
            local.join("testing-bench")
        );
        assert_eq!(
            dir(true, Some(&home), &[]).unwrap(),
            home.join("AppData/Local/testing-bench")
        );
        assert_eq!(
            dir(false, Some(&home), &[("XDG_DATA_HOME", &local)]).unwrap(),
            local.join("testing-bench")
        );
        for vars in [&[][..], &[("XDG_DATA_HOME", Path::new("relative"))]] {
            assert_eq!(
                dir(false, Some(&home), vars).unwrap(),
                home.join(".local/share/testing-bench")
            );
        }
        let vars = [("TESTING_BENCH_DATA", &*root), ("LOCALAPPDATA", &*local)];
        assert_eq!(dir(true, None, &vars).unwrap(), root);
        assert!(dir(false, None, &[("TESTING_BENCH_DATA", Path::new(""))]).is_err());
    }

    fn write_aged(path: &Path, content: &[u8], age: Duration) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
        let file = File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - age).unwrap();
    }

    #[test]
    fn old_logs_are_deleted() {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name);
        for index in 0..KEEP_LOGS + 5 {
            let name = format!("{index}.log");
            write_aged(&path(&name), b"", Duration::from_secs(60 * index as u64));
        }
        let old = KEEP_LOGS_FOR + Duration::from_secs(60);
        write_aged(&path("notes.txt"), b"", old);
        write_aged(&path("current.log"), b"", old);
        delete_old_logs(folder.path(), &path("current.log"), SystemTime::now());
        assert!(path("notes.txt").exists() && path("current.log").exists());
        assert!(path("99.log").exists() && !path("100.log").exists());

        let later = SystemTime::now() + KEEP_LOGS_FOR - Duration::from_secs(60 * 50 + 30);
        delete_old_logs(folder.path(), &path("current.log"), later);
        assert!(path("50.log").exists() && !path("51.log").exists());
    }

    fn unzip(file: &Path) -> Vec<(String, String)> {
        let mut zip = zip::ZipArchive::new(File::open(file).unwrap()).unwrap();
        (0..zip.len())
            .map(|index| {
                let mut entry = zip.by_index(index).unwrap();
                let mut text = String::new();
                entry.read_to_string(&mut text).unwrap();
                (entry.name().unwrap().into_owned(), text)
            })
            .collect()
    }

    #[test]
    fn diagnostics_have_everything_but_names_and_samples() {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path().join("data");
        let store = Store::open(&data.join("runs.db")).unwrap();
        let (mut session, mut runs) = session_of(demo::game(), 0);
        session.machine = "other-tower".into();
        session.workload.variants[0].launch = tb_core::LaunchSpec::Exe {
            path: r"C:\Users\samex\game.exe".into(),
            args: vec![],
            cwd: None,
        };
        runs[0].meta.output_tail = "samex logged in at SAM-TOWER".into();
        store.save_session(&session).unwrap();
        for run in &runs {
            store.save_run_data(run).unwrap();
        }
        store.add_run(&runs[0].run).unwrap();

        let logs = data.join("logs");
        let line = "opened C:\\\\Users\\\\samex\\\\x by samex on SAM-TOWER\n";
        for index in 0..NEWEST_LOGS as u64 + 3 {
            let path = logs.join(format!("{index:02}.log"));
            write_aged(&path, line.as_bytes(), Duration::from_secs(index * 60));
        }
        let long = line.repeat((LOG_BYTES as usize / line.len()) * 2);
        write_aged(&logs.join("00.log"), long.as_bytes(), Duration::ZERO);
        let work = data.join("work");
        write_aged(&work.join("run 1/samex.csv"), b"a,b\n", Duration::ZERO);
        write_aged(&work.join("trace.etl"), b"samex\0\x01", Duration::ZERO);

        let redactor = Redactor::new(
            Some(Path::new(r"C:\Users\samex")),
            &["samex".into()],
            &["SAM-TOWER".into()],
        );
        let file = folder.path().join("diagnostics.zip");
        diagnostics(&data, &file, "doctor on sam-tower", &redactor).unwrap();

        let entries = unzip(&file);
        for (name, text) in &entries {
            for secret in ["samex", "sam-tower", "other-tower"] {
                assert!(!name.to_lowercase().contains(secret), "{secret} in {name}");
                assert!(!text.to_lowercase().contains(secret), "{secret} in {name}");
            }
        }
        let text = |name: &str| &entries.iter().find(|(n, _)| n == name).expect(name).1;
        assert_eq!(text("doctor.txt"), "doctor on <host>");
        assert_eq!(
            text("logs/01.log"),
            "opened <home>\\\\x by <user> on <host>\n"
        );
        assert!(text("logs/00.log").contains("shortened from"));
        assert!(text("logs/00.log").len() <= LOG_BYTES as usize);
        assert_eq!(text("work/run 1/<user>.csv"), "a,b\n");
        assert!(text("about.txt").contains("not text: work/trace.etl"));
        assert!(text("about.txt").contains("Left out 3 older logs"));
        let logs = entries.iter().filter(|(n, _)| n.starts_with("logs/"));
        assert_eq!(logs.count(), NEWEST_LOGS);

        let sessions: serde_json::Value = serde_json::from_str(text("sessions.json")).unwrap();
        assert_eq!(sessions[0]["runs"].as_array().unwrap().len(), runs.len());
        assert_eq!(
            sessions[0]["runs"][3]["run"]["samples"],
            serde_json::json!([])
        );
        assert!(sessions[0]["runs"][3]["run"]["wall_time"].is_object());
        let singles: serde_json::Value = serde_json::from_str(text("runs.json")).unwrap();
        assert_eq!(singles.as_array().unwrap().len(), 1);
    }

    #[test]
    fn diagnostics_work_with_a_broken_or_missing_database() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("diagnostics.zip");
        let redactor = Redactor::new(None, &[], &[]);
        for (content, expected) in [
            (None, "no database yet"),
            (
                Some("this is not a database, it is just text"),
                "could not be read",
            ),
        ] {
            if let Some(content) = content {
                fs::write(folder.path().join("runs.db"), content.repeat(100)).unwrap();
            }
            diagnostics(folder.path(), &file, "fine", &redactor).unwrap();
            let entries = unzip(&file);
            let about = entries.iter().find(|(name, _)| name == "about.txt");
            assert!(about.unwrap().1.contains(expected));
        }
    }
}
