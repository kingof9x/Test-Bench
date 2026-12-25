//! MangoHud writes one CSV file per program that draws frames. It is told what to do through
//! environment variables, so there is no process to look after.
//!
//! Two limits come with it:
//! - It starts logging 1 to 1.5 seconds after the program opens its window, as one second is the
//!   shortest delay it accepts. Earlier frames are missing, so the first frame looks that late.
//! - Its times count from the start of the log. They are tied to the launch through the moment the
//!   file was created, which happens with the first frame in it. Linux records that to within one
//!   timer tick (1 to 10 ms).
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::{
    collections::HashMap,
    env, fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Instant, SystemTime},
};

use anyhow::{Context, Result, bail};
use tb_core::{Frame, FrameLog, FrameSource};

use crate::{CaptureRequest, FrameCapture, Started};

/// MangoHud copies each setting into a buffer of 256 bytes without checking the length.
const LONGEST_VALUE: usize = 250;

pub fn check() -> Result<String> {
    if let Some(version) = version() {
        return Ok(version);
    }
    match layer_file() {
        Some(layer) => Ok(format!("MangoHud ({})", layer.display())),
        None => bail!(
            "MangoHud was not found, and frame times need it. Install the package \"mangohud\" with your system's software manager."
        ),
    }
}

pub fn start(request: &CaptureRequest) -> Result<Started> {
    let source = check()?;
    let ours = settings(&request.work_dir)?;
    let theirs = env::var("MANGOHUD_CONFIG").unwrap_or_default();
    let mut vars = vec![
        ("MANGOHUD".to_owned(), "1".to_owned()),
        (
            "MANGOHUD_CONFIG".to_owned(),
            merge_mangohud_config(&theirs, &ours),
        ),
    ];
    // Vulkan programs load MangoHud because of MANGOHUD=1. OpenGL ones need it preloaded, and only
    // its own start script knows from where.
    if let Some(preload) = output("mangohud", &["printenv", "LD_PRELOAD"]) {
        vars.push(("LD_PRELOAD".to_owned(), preload));
    }

    let steam = steam_dir();
    if let Err(error) = fs::create_dir_all(&steam) {
        tracing::debug!(%error, ?steam, "no folder for frame logs of Steam games");
    }
    tracing::info!(source, ?vars, ?steam, "MangoHud will log frames");
    Ok(Started {
        capture: Box::new(Capture::new(vec![request.work_dir.clone(), steam])),
        env: vars,
        source,
    })
}

/// Combines the MANGOHUD_CONFIG a program should have with the one from [`crate::start`]. Settings
/// that the capture needs win, all others are kept.
pub fn merge_mangohud_config(theirs: &str, ours: &str) -> String {
    let ours = split_settings(ours);
    let theirs = split_settings(theirs);
    let is_ours = |setting: &str| ours.iter().any(|our| key(our) == key(setting));
    let mut merged: Vec<&str> = theirs
        .iter()
        .copied()
        .filter(|setting| !setting.trim().is_empty())
        // Hiding the display this way also stops the log from starting in versions up to 0.8.4.
        .filter(|setting| key(setting) != "no_display" && !is_ours(setting))
        .collect();
    merged.extend(ours.iter().copied());
    merged.join(",")
}

/// What to enter as the launch options of a Steam game. Steam starts games by itself, so they do
/// not get the environment that [`crate::start`] asks for. The logs go to a fixed folder, where
/// the capture looks too.
pub fn steam_launch_options() -> String {
    let settings = settings(&steam_dir()).unwrap_or_default();
    let quoted = settings.replace('\'', r"'\''");
    format!("MANGOHUD=1 MANGOHUD_CONFIG='{quoted}' %command%")
}

fn steam_dir() -> PathBuf {
    let absolute = |name| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    absolute("XDG_DATA_HOME")
        .or_else(|| Some(absolute("HOME")?.join(".local/share")))
        .unwrap_or_else(env::temp_dir)
        .join("testing-bench/mangohud")
}

fn settings(folder: &Path) -> Result<String> {
    let folder = folder
        .to_str()
        .context("MangoHud cannot write to a folder whose name is not valid text")?;
    if folder.len() > LONGEST_VALUE {
        bail!(
            "MangoHud cannot write to {folder}, because the path is longer than {LONGEST_VALUE} characters."
        );
    }
    let mut escaped = String::new();
    for c in folder.chars() {
        if matches!(c, ',' | ':' | ';' | '=') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    // - log_interval=0 logs every frame, log_duration=0 never stops.
    // - The display is made invisible instead of turned off, see `merge_mangohud_config`.
    Ok(format!(
        "output_folder={escaped},autostart_log=1,log_interval=0,log_duration=0,log_versioning,alpha=0,background_alpha=0"
    ))
}

/// Splits at commas that are not escaped with a backslash. MangoHud also accepts `:` and `;`.
fn split_settings(settings: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut start, mut escaped) = (0, false);
    for (i, c) in settings.char_indices() {
        if matches!(c, ',' | ':' | ';') && !escaped {
            parts.push(&settings[start..i]);
            start = i + 1;
        }
        escaped = c == '\\' && !escaped;
    }
    parts.push(&settings[start..]);
    parts
}

fn key(setting: &str) -> &str {
    setting.split('=').next().unwrap_or(setting).trim()
}

/// For example "MangoHud 0.8.1".
fn version() -> Option<String> {
    let version = output("mangohud", &["--version"])?;
    let number = version.split_whitespace().last()?.trim_start_matches('v');
    Some(format!("MangoHud {number}"))
}

fn output(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .inspect_err(|error| tracing::debug!(program, %error, "could not be started"))
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    tracing::debug!(program, ?args, status = %output.status, text);
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// The file that makes Vulkan load MangoHud. It is there even without the `mangohud` command.
fn layer_file() -> Option<PathBuf> {
    let home = env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"));
    let system = ["/usr/share", "/usr/local/share", "/etc"].map(PathBuf::from);
    home.into_iter()
        .chain(system)
        .filter_map(|dir| fs::read_dir(dir.join("vulkan/implicit_layer.d")).ok())
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            name.to_lowercase().starts_with("mangohud") && name.ends_with(".json")
        })
}

/// One CSV file, read as it grows.
#[derive(Default)]
struct Log {
    version: Option<String>,
    columns: Option<(usize, usize)>,
    /// Nanoseconds since MangoHud started logging, and the frame time in milliseconds.
    rows: Vec<(f64, f64)>,
    /// An unfinished last line.
    rest: Vec<u8>,
    read: u64,
    /// Seconds between the launch and the first row.
    first_t: f64,
    lines: usize,
}

impl Log {
    fn push(&mut self, bytes: &[u8]) {
        self.rest.extend_from_slice(bytes);
        let Some(end) = self.rest.iter().rposition(|b| *b == b'\n') else {
            return;
        };
        let rest = self.rest.split_off(end + 1);
        let lines = std::mem::replace(&mut self.rest, rest);
        for line in String::from_utf8_lossy(&lines).lines() {
            self.line(line.trim());
        }
    }

    fn line(&mut self, line: &str) {
        self.lines += 1;
        let Some((elapsed, frametime)) = self.columns else {
            // With log_versioning: "v1", then MangoHud's version, then the system.
            if self.lines == 2 && !line.contains(',') {
                self.version = Some(line.trim_start_matches('v').to_owned());
            }
            let find = |name| line.split(',').position(|column| column == name);
            self.columns = find("elapsed").zip(find("frametime"));
            return;
        };
        let field = |i| line.split(',').nth(i).and_then(|f| f.parse::<f64>().ok());
        if let (Some(elapsed), Some(ms)) = (field(elapsed), field(frametime))
            && ms > 0.0
            && ms.is_finite()
        {
            self.rows.push((elapsed, ms));
        }
    }

    fn frames(&self, from: usize) -> impl Iterator<Item = Frame> {
        let start = self.rows.first().map_or(0.0, |(elapsed, _)| *elapsed);
        self.rows[from..].iter().map(move |(elapsed, ms)| Frame {
            t: self.first_t + (elapsed - start) / 1e9,
            ms: *ms,
        })
    }
}

struct Capture {
    folders: Vec<PathBuf>,
    /// Files from before the launch.
    old: Vec<PathBuf>,
    logs: HashMap<PathBuf, Log>,
    launched: SystemTime,
    last_t: f64,
    /// How many rows of each log the live graph has had.
    shown: HashMap<PathBuf, usize>,
}

impl Capture {
    fn new(folders: Vec<PathBuf>) -> Self {
        Self {
            old: csv_files(&folders),
            folders,
            logs: HashMap::new(),
            launched: SystemTime::now(),
            last_t: 0.0,
            shown: HashMap::new(),
        }
    }

    fn read_new(&mut self) {
        for path in csv_files(&self.folders) {
            if self.old.contains(&path) {
                continue;
            }
            let log = self.logs.entry(path.clone()).or_default();
            if let Err(error) = read_more(&path, log, self.launched) {
                tracing::debug!(?path, %error, "frame log could not be read");
            }
        }
    }

    fn longest(&self) -> Option<(&PathBuf, &Log)> {
        self.logs
            .iter()
            .filter(|(_, log)| !log.rows.is_empty())
            .max_by_key(|(_, log)| log.rows.len())
    }
}

/// MangoHud's logs, without the summaries it writes next to them.
fn csv_files(folders: &[PathBuf]) -> Vec<PathBuf> {
    folders
        .iter()
        .filter_map(|folder| fs::read_dir(folder).ok())
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            name.ends_with(".csv") && !name.ends_with("_summary.csv")
        })
        .collect()
}

fn read_more(path: &Path, log: &mut Log, launched: SystemTime) -> std::io::Result<()> {
    let mut file = fs::File::open(path)?;
    if log.read == 0 {
        let about = file.metadata()?;
        // Not every file system knows when a file was created. When it changed last is close, as
        // the file is found soon after.
        let created = about.created().or_else(|_| about.modified())?;
        log.first_t = match created.duration_since(launched) {
            Ok(after) => after.as_secs_f64(),
            Err(before) => -before.duration().as_secs_f64(),
        };
    }
    file.seek(SeekFrom::Start(log.read))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    log.read += bytes.len() as u64;
    log.push(&bytes);
    Ok(())
}

/// MangoHud names its files `<program>_<date>_<time>.csv`.
fn program_name(path: &Path) -> String {
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    let mut parts = name.rsplitn(3, '_');
    let time = [parts.next(), parts.next()];
    let is_time = time
        .iter()
        .all(|part| part.is_some_and(|p| p.starts_with(|c: char| c.is_ascii_digit())));
    match parts.next() {
        Some(program) if is_time && !program.is_empty() => program.to_owned(),
        _ => name.into_owned(),
    }
}

impl FrameCapture for Capture {
    fn launched(&mut self) {
        self.launched = SystemTime::now();
    }

    fn launched_at(&mut self, started: Instant) {
        self.launched = SystemTime::now() - started.elapsed();
    }

    /// The process ids are not needed: only the launched program was told to log here.
    fn poll(&mut self, _pids: &[u32]) -> Vec<Frame> {
        self.read_new();
        let Some((path, log)) = self.longest() else {
            return Vec::new();
        };
        let shown = self.shown.get(path).copied().unwrap_or(0);
        let last_t = self.last_t;
        let frames: Vec<Frame> = log.frames(shown).filter(|f| f.t > last_t).collect();
        let (path, rows) = (path.clone(), log.rows.len());
        self.shown.insert(path, rows);
        if let Some(last) = frames.last() {
            self.last_t = last.t;
        }
        frames
    }

    fn finish(mut self: Box<Self>) -> Result<FrameLog> {
        self.read_new();
        for (path, log) in &self.logs {
            tracing::info!(
                ?path,
                frames = log.rows.len(),
                lines = log.lines,
                "frame log"
            );
        }
        let Some((path, log)) = self.longest() else {
            bail!(nothing_logged(self.logs.len()));
        };
        let frames: Vec<Frame> = log.frames(0).filter(|f| f.t >= 0.0).collect();
        if frames.is_empty() {
            bail!("MangoHud only logged frames from before the program was started.");
        }
        let result = FrameLog {
            source: FrameSource::MangoHud,
            source_version: log.version.clone(),
            app: program_name(path),
            present_mode: None,
            frames,
        };
        // Keep a Steam game's log with the run's other files.
        if let Some(work_dir) = self.folders.first()
            && path.parent() != Some(work_dir)
            && let Some(name) = path.file_name()
            && let Err(error) = fs::copy(path, work_dir.join(name))
        {
            tracing::warn!(%error, ?path, "the frame log could not be copied");
        }
        Ok(result)
    }
}

fn nothing_logged(files: usize) -> String {
    let mut text = String::from("MangoHud logged no frames for the program. ");
    if files > 0 {
        text += "It made a log, but the program ended before a frame was in it. ";
    }
    text += "It needs a program that draws with Vulkan or OpenGL and shows frames for at least 2 seconds. If the program is a Steam game, open its Properties in Steam and set the launch options to: ";
    text + &steam_launch_options()
}

#[cfg(test)]
mod tests {
    use super::*;

    // The layouts of logging.cpp in MangoHud 0.8.4 with log_versioning, and 0.7.2 without. The
    // values are made up.
    const NEW: &str = "\
v1
v0.8.4
---------------------SYSTEM INFO---------------------
os,cpu,gpu,ram,kernel,driver,cpuscheduler
Some Linux,Some CPU,Some GPU,32000000,6.17.0,Mesa 25.2.0,performance
--------------------FRAME METRICS--------------------
fps,frametime,cpu_load,cpu_power,gpu_load,cpu_temp,gpu_temp,gpu_core_clock,gpu_mem_clock,gpu_vram_used,gpu_power,ram_used,swap_used,process_rss,elapsed
60.0024,16.666,12.5,35.2,48,55,61,2100,1000,3.1,90,9.5,0,1.2,1034567
59.8802,16.7,12.5,35.2,48,55,61,2100,1000,3.1,90,9.5,0,1.2,17734567
30.0003,33.333,12.5,35.2,48,55,61,2100,1000,3.1,90,9.5,0,1.2,51067567
";
    const OLD: &str = "\
os,cpu,gpu,ram,kernel,driver,cpuscheduler
Some Linux,Some CPU,Some GPU,32000000,6.17.0,Mesa 25.2.0,performance
fps,frametime,cpu_load,gpu_load,cpu_temp,gpu_temp,gpu_core_clock,gpu_mem_clock,gpu_vram_used,gpu_power,ram_used,swap_used,process_rss,elapsed
100,10,12.5,48,55,61,2100,1000,3.1,90,9.5,0,1.2,500000000
100,10,12.5,48,55,61,2100,1000,3.1,90,9.5,0,1.2,510000000
";

    #[test]
    fn reads_both_layouts_in_pieces() {
        for size in [1, 50, 10_000] {
            let mut log = Log::default();
            NEW.as_bytes().chunks(size).for_each(|c| log.push(c));
            assert_eq!(log.version.as_deref(), Some("0.8.4"));
            let ms: Vec<_> = log.rows.iter().map(|row| row.1).collect();
            assert_eq!(ms, [16.666, 16.7, 33.333]);
        }
        let mut log = Log {
            first_t: 2.0,
            ..Log::default()
        };
        log.push(OLD.as_bytes());
        // Still being written.
        log.push(b"100,10,12.5,48,55");
        assert_eq!(log.version, None);
        let frames: Vec<_> = log.frames(0).collect();
        assert_eq!(
            frames,
            [Frame { t: 2.0, ms: 10.0 }, Frame { t: 2.01, ms: 10.0 }]
        );
    }

    #[test]
    fn follows_the_log_with_the_most_frames() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| fs::write(dir.path().join(name), text).unwrap();
        write("before_2026-01-01_10-00-00.csv", NEW);
        let mut capture = Box::new(Capture::new(vec![dir.path().to_owned()]));
        capture.launched_at(Instant::now());
        assert!(capture.poll(&[]).is_empty());

        // Far enough from the launch for the coarsest file times.
        std::thread::sleep(std::time::Duration::from_millis(30));
        write("launcher_2026-01-01_10-00-01.csv", OLD);
        assert_eq!(capture.poll(&[]).len(), 2);
        assert_eq!(capture.poll(&[]).len(), 0);
        write("my_game_2026-01-01_10-00-02.csv", NEW);
        write("my_game_2026-01-01_10-00-02_summary.csv", "a,b\n1,2\n");
        write("empty_2026-01-01_10-00-03.csv", "");
        assert!(!capture.poll(&[]).is_empty());

        let log = capture.finish().unwrap();
        assert_eq!(log.app, "my_game");
        assert_eq!(log.source_version.as_deref(), Some("0.8.4"));
        assert_eq!(log.frames.len(), 3);
        assert!((0.0..5.0).contains(&log.frames[0].t), "{:?}", log.frames[0]);
        assert!((log.frames[2].t - log.frames[0].t - 0.050033).abs() < 1e-9);
    }

    #[test]
    fn a_steam_games_log_is_kept_with_the_run() {
        let (work, steam) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let folders = vec![work.path().to_owned(), steam.path().to_owned()];
        let capture = Box::new(Capture::new(folders));
        std::thread::sleep(std::time::Duration::from_millis(30));
        let name = "game_2026-01-01_10-00-00.csv";
        fs::write(steam.path().join(name), NEW).unwrap();
        assert_eq!(capture.finish().unwrap().frames.len(), 3);
        assert!(work.path().join(name).is_file());
    }

    #[test]
    fn no_log_explains_what_to_do() {
        let dir = tempfile::tempdir().unwrap();
        let capture = Box::new(Capture::new(vec![dir.path().to_owned()]));
        let error = capture.finish().unwrap_err().to_string();
        assert!(error.contains("MANGOHUD=1 MANGOHUD_CONFIG='output_folder="));
        assert!(error.ends_with("%command%"), "{error}");
    }

    #[test]
    fn the_users_settings_survive() {
        let ours = settings(Path::new("/tmp/a, b")).unwrap();
        assert!(ours.starts_with(r"output_folder=/tmp/a\, b,autostart_log=1,"));
        assert_eq!(merge_mangohud_config("", &ours), ours);
        assert_eq!(
            merge_mangohud_config(
                r"read_cfg,fps_limit=60+30,no_display, output_folder=/x\,y,font_size=20,",
                &ours
            ),
            format!("read_cfg,fps_limit=60+30,font_size=20,{ours}")
        );
        assert!(settings(Path::new(&"a".repeat(300))).is_err());
    }

    #[test]
    fn program_names() {
        let name = |file| program_name(Path::new(file));
        assert_eq!(name("a/my_game.exe_2026-01-01_10-00-00.csv"), "my_game.exe");
        assert_eq!(name("a/custom.csv"), "custom");
        assert_eq!(name("a/custom_name_x.csv"), "custom_name_x");
    }
}
