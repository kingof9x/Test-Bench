//! Finding PresentMon and making sense of what it writes. The capture itself is in `windows`.
#![cfg_attr(not(windows), allow(dead_code))]

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap},
    env, fs,
    path::{Path, PathBuf},
};

use tb_core::Frame;

/// Two presents this close together are the same one, seen through rounding.
const SAME_MS: f64 = 0.5;

/// Looks at `TESTING_BENCH_PRESENTMON`, next to TestIng-bench, in `tools` next to it, then on
/// the PATH.
pub fn find_presentmon() -> Option<PathBuf> {
    if let Some(path) = env::var_os("TESTING_BENCH_PRESENTMON").filter(|p| !p.is_empty()) {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
        tracing::warn!(?path, "TESTING_BENCH_PRESENTMON is not a file, ignoring it");
    }
    let next_to_us = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let tools = next_to_us.as_ref().map(|dir| dir.join("tools"));
    let path = env::var_os("PATH").unwrap_or_default();
    next_to_us
        .into_iter()
        .chain(tools)
        .chain(env::split_paths(&path))
        .find_map(|dir| find_in(&dir))
}

fn find_in(dir: &Path) -> Option<PathBuf> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| is_presentmon(name))
        .collect();
    // A plain PresentMon.exe was put there on purpose; otherwise prefer the newest version.
    names.sort_by_cached_key(|name| (name.contains('-'), Reverse(numbers(name))));
    names
        .into_iter()
        .map(|name| dir.join(name))
        .find(|p| p.is_file())
}

fn is_presentmon(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == "presentmon.exe" || (name.starts_with("presentmon-") && name.ends_with("-x64.exe"))
}

fn numbers(name: &str) -> Vec<u32> {
    name.split(|c: char| !c.is_ascii_digit())
        .filter_map(|part| part.parse().ok())
        .collect()
}

/// Splits output into lines. PresentMon writes UTF-16 when its output is not a console.
#[derive(Default)]
pub struct Lines {
    pending: Vec<u8>,
    wide: Option<bool>,
}

impl Lines {
    pub fn push(&mut self, bytes: &[u8], mut line: impl FnMut(&str)) {
        self.pending.extend_from_slice(bytes);
        if self.wide.is_none() {
            if self.pending.len() < 2 {
                return;
            }
            let bom = self.pending.starts_with(&[0xff, 0xfe]);
            self.wide = Some(bom || self.pending[1] == 0);
            if bom {
                self.pending.drain(..2);
            }
        }
        let wide = self.wide == Some(true);
        let mut start = 0;
        while let Some(end) = newline(&self.pending[start..], wide) {
            line(&text(&self.pending[start..start + end], wide));
            start += end + if wide { 2 } else { 1 };
        }
        self.pending.drain(..start);
    }

    /// The last line, if it did not end in a newline.
    pub fn finish(self) -> Option<String> {
        let last = text(&self.pending, self.wide == Some(true));
        (!last.is_empty()).then_some(last)
    }
}

fn newline(bytes: &[u8], wide: bool) -> Option<usize> {
    if wide {
        let mut pairs = bytes.as_chunks::<2>().0.iter();
        pairs.position(|pair| *pair == [b'\n', 0]).map(|i| i * 2)
    } else {
        bytes.iter().position(|b| *b == b'\n')
    }
}

fn text(bytes: &[u8], wide: bool) -> String {
    let text = if wide {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    text.trim_end_matches('\r').to_owned()
}

struct Columns {
    count: usize,
    app: usize,
    pid: usize,
    chain: usize,
    dropped: Option<usize>,
    between: usize,
    mode: Option<usize>,
    qpc: usize,
}

impl Columns {
    fn read(header: &str) -> Option<Self> {
        let names: Vec<_> = header.split(',').map(str::trim).collect();
        let find = |name: &str| names.iter().position(|n| n.eq_ignore_ascii_case(name));
        Some(Self {
            count: names.len(),
            app: find("Application")?,
            pid: find("ProcessID")?,
            chain: find("SwapChainAddress")?,
            dropped: find("Dropped"),
            between: find("msBetweenPresents")?,
            mode: find("PresentMode"),
            qpc: find("QPCTime")?,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct Row {
    chain: u64,
    /// When Present was called.
    qpc: i64,
    /// Since the previous present on the same swap chain.
    ms: f64,
    dropped: bool,
    mode: u8,
}

#[derive(Default)]
struct Process {
    app: String,
    rows: Vec<Row>,
}

/// Every frame of every process, as PresentMon reported them.
#[derive(Default)]
pub struct Recording {
    columns: Option<Columns>,
    processes: BTreeMap<u32, Process>,
    modes: Vec<String>,
    pub bad_lines: usize,
}

/// The frames of one process.
pub struct Picked {
    pub pid: u32,
    pub app: String,
    pub present_mode: Option<String>,
    pub frames: Vec<Frame>,
    pub dropped: usize,
}

/// Turns performance counter readings into seconds since launch.
#[derive(Clone, Copy)]
pub struct Clock {
    pub launch: i64,
    pub per_second: f64,
}

impl Clock {
    fn seconds(self, qpc: i64) -> f64 {
        (qpc - self.launch) as f64 / self.per_second
    }
}

impl Recording {
    pub fn line(&mut self, line: &str) {
        if line.is_empty() {
            return;
        }
        let Some(columns) = &self.columns else {
            match Columns::read(line) {
                Some(columns) => self.columns = Some(columns),
                None => self.bad_lines += 1,
            }
            return;
        };
        if self.read_row(line, columns.count).is_none() {
            self.bad_lines += 1;
        }
    }

    fn read_row(&mut self, line: &str, count: usize) -> Option<()> {
        let columns = self.columns.as_ref()?;
        let mut fields: Vec<&str> = line.split(',').collect();
        // The program's name comes first and is not quoted, so it can hold extra commas.
        let extra = fields.len().checked_sub(count)?;
        let name_end = fields[..=extra].iter().map(|f| f.len() + 1).sum::<usize>() - 1;
        if extra > 0 && columns.app != 0 {
            return None;
        }
        fields.drain(..extra);
        let app = if columns.app == 0 {
            &line[..name_end]
        } else {
            fields[columns.app]
        };

        let pid = fields[columns.pid].parse().ok()?;
        let chain = fields[columns.chain].trim_start_matches("0x");
        let ms: f64 = fields[columns.between].parse().ok()?;
        let mode = columns.mode.map_or("", |i| fields[i]);
        let row = Row {
            chain: u64::from_str_radix(chain, 16).ok()?,
            qpc: fields[columns.qpc].parse().ok()?,
            ms: ms.is_finite().then_some(ms)?,
            dropped: columns.dropped.is_some_and(|i| fields[i] != "0"),
            mode: match self.modes.iter().position(|m| m == mode) {
                Some(i) => i as u8,
                None => {
                    self.modes.push(mode.to_owned());
                    (self.modes.len() - 1).min(255) as u8
                }
            },
        };
        let process = self.processes.entry(pid).or_default();
        if process.app.is_empty() || process.app == "<unknown>" {
            process.app = app.to_owned();
        }
        process.rows.push(row);
        Some(())
    }

    pub fn rows(&self) -> usize {
        self.processes.values().map(|p| p.rows.len()).sum()
    }

    /// The process with the most frames since launch.
    fn leader(&self, pids: &BTreeSet<u32>, clock: Clock) -> Option<(u32, &Process)> {
        pids.iter()
            .filter_map(|pid| Some((*pid, self.processes.get(pid)?)))
            .map(|(pid, p)| {
                (
                    p.rows.iter().filter(|r| r.qpc >= clock.launch).count(),
                    pid,
                    p,
                )
            })
            .filter(|(frames, ..)| *frames > 0)
            .max_by_key(|(frames, pid, _)| (*frames, Reverse(*pid)))
            .map(|(_, pid, p)| (pid, p))
    }

    pub fn pick(&self, pids: &BTreeSet<u32>, clock: Clock) -> Option<Picked> {
        let (pid, process) = self.leader(pids, clock)?;
        let rows = main_window(&process.rows, clock.launch);
        let mut frames = Vec::with_capacity(rows.len());
        let mut previous: Option<(u64, f64)> = None;
        for row in &rows {
            let t = clock.seconds(row.qpc);
            // PresentMon leaves out the first present of a swap chain, and treats one that was
            // idle for over 4 seconds as new. That pause would otherwise be missing from the log.
            if let Some((chain, last)) = previous
                && chain == row.chain
            {
                let missing = t - row.ms / 1000.0;
                let gap = (missing - last) * 1000.0;
                if gap > SAME_MS {
                    frames.push(Frame {
                        t: missing,
                        ms: gap,
                    });
                }
            }
            if row.ms > 0.0 {
                frames.push(Frame { t, ms: row.ms });
            }
            previous = Some((row.chain, t));
        }

        let mut modes: HashMap<u8, usize> = HashMap::new();
        for row in &rows {
            *modes.entry(row.mode).or_default() += 1;
        }
        let mode = modes.into_iter().max_by_key(|(_, frames)| *frames);
        Some(Picked {
            pid,
            app: if process.app == "<unknown>" {
                format!("process {pid}")
            } else {
                process.app.clone()
            },
            present_mode: mode
                .and_then(|(mode, _)| self.modes.get(usize::from(mode)))
                .filter(|mode| !mode.is_empty())
                .cloned(),
            dropped: rows.iter().filter(|r| r.dropped).count(),
            frames,
        })
    }

    /// Which programs showed frames, busiest first: "game.exe (120 frames), ...".
    pub fn who_presented(&self, launch: i64) -> Vec<String> {
        let mut apps: BTreeMap<String, usize> = BTreeMap::new();
        for (pid, process) in &self.processes {
            let known = process.app != "<unknown>";
            // The desktop itself has neither a name nor a swap chain.
            let shown = |r: &&Row| r.qpc >= launch && (known || r.chain != 0);
            let frames = process.rows.iter().filter(shown).count();
            if frames > 0 {
                let app = if known {
                    process.app.clone()
                } else {
                    format!("process {pid}, whose name Windows did not tell")
                };
                *apps.entry(app).or_default() += frames;
            }
        }
        let mut apps: Vec<_> = apps.into_iter().collect();
        apps.sort_by_key(|(_, frames)| Reverse(*frames));
        apps.into_iter()
            .map(|(app, frames)| format!("{app} ({frames} frames)"))
            .collect()
    }
}

/// The rows of the swap chain with the most frames, plus those of others used before or after it.
/// Games replace their swap chain when they change resolution or go full screen. Swap chains that
/// were in use at the same time are other windows, and would count frames double.
fn main_window(rows: &[Row], launch: i64) -> Vec<Row> {
    let mut chains: BTreeMap<u64, Vec<Row>> = BTreeMap::new();
    for row in rows.iter().filter(|r| r.qpc >= launch) {
        chains.entry(row.chain).or_default().push(*row);
    }
    let mut chains: Vec<_> = chains.into_values().collect();
    for chain in &mut chains {
        chain.sort_by_key(|r| r.qpc);
    }
    chains.sort_by_key(|chain| Reverse(chain.len()));

    let mut used: Vec<(i64, i64)> = Vec::new();
    let mut kept = Vec::new();
    for chain in chains {
        let (first, last) = (chain[0].qpc, chain[chain.len() - 1].qpc);
        if used.iter().all(|(from, to)| last < *from || first > *to) {
            used.push((first, last));
            kept.extend(chain);
        }
    }
    kept.sort_by_key(|r| r.qpc);
    kept
}

/// Hands out frames as they arrive.
#[derive(Default)]
pub struct Live {
    seen: HashMap<u32, usize>,
    last_t: f64,
}

impl Live {
    pub fn next(&mut self, all: &Recording, pids: &BTreeSet<u32>, clock: Clock) -> Vec<Frame> {
        let Some((pid, process)) = all.leader(pids, clock) else {
            return Vec::new();
        };
        let mut chains: HashMap<u64, usize> = HashMap::new();
        // Recent frames decide, so a new window takes over soon after it opens.
        for row in process.rows.iter().rev().take(200) {
            *chains.entry(row.chain).or_default() += 1;
        }
        let chain = chains.into_iter().max_by_key(|(_, rows)| *rows);
        let seen = self.seen.entry(pid).or_default();
        let new = &process.rows[*seen..];
        *seen = process.rows.len();

        let mut frames = Vec::new();
        for row in new {
            let t = clock.seconds(row.qpc);
            if Some(row.chain) == chain.map(|(chain, _)| chain) && t > self.last_t && row.ms > 0.0 {
                self.last_t = t;
                frames.push(Frame { t, ms: row.ms });
            }
        }
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Lines from PresentMon 2.6.1 with --v1_metrics --qpc_time.
    const HEADER: &str = "Application,ProcessID,SwapChainAddress,Runtime,SyncInterval,PresentFlags,Dropped,TimeInSeconds,msInPresentAPI,msBetweenPresents,AllowsTearing,PresentMode,msUntilRenderComplete,msUntilDisplayed,msBetweenDisplayChange,msFlipDelay,QPCTime";
    const ROWS: &str = "\
<unknown>,2192,0x0000000000000000,Other,-1,0,0,0.09590780000000,0.00000000000000,22.91390000000000,0,Hardware: Legacy Flip,1.76610000000000,12.29430000000000,16.70410000000000,0.00000000000000,19342953163581
tb-testapp.exe,64380,0x000001EF11E91190,DXGI,0,512,0,1.81382490000000,0.32260000000000,16.59280000000000,0,Composed: Flip,0.68810000000000,30.90930000000000,16.06090000000000,0.00000000000000,19342970342752
tb-testapp.exe,64380,0x000001EF11E91190,DXGI,0,512,0,1.83124960000000,0.62030000000000,17.42470000000000,0,Composed: Flip,0.75460000000000,30.16260000000000,16.67800000000000,0.00000000000000,19342970516999
tb-testapp.exe,64380,0x000001EF11E91190,DXGI,0,512,1,1.84727240000000,5.21840000000000,16.02280000000000,0,Composed: Flip,4.65680000000000,30.86160000000000,16.72180000000000,0.00000000000000,19342970677227
";

    fn record(rows: &str) -> Recording {
        let mut all = Recording::default();
        all.line(HEADER);
        rows.lines().for_each(|line| all.line(line));
        all
    }

    fn row(pid: u32, chain: u64, qpc: i64, ms: f64) -> String {
        format!("a.exe,{pid},0x{chain:016X},DXGI,0,512,0,0,0.3,{ms},0,Composed: Flip,0,0,0,0,{qpc}")
    }

    fn rows(lines: &[String]) -> Recording {
        record(&lines.join("\n"))
    }

    /// 1000 ticks per second, so ticks are milliseconds.
    const CLOCK: Clock = Clock {
        launch: 1000,
        per_second: 1000.0,
    };

    fn frames(all: &Recording, pids: &[u32]) -> Vec<(f64, f64)> {
        let picked = all.pick(&pids.iter().copied().collect(), CLOCK);
        let frames = picked.map(|p| p.frames).unwrap_or_default();
        let round = |v: f64| (v * 1e6).round() / 1e6;
        frames.iter().map(|f| (round(f.t), round(f.ms))).collect()
    }

    #[test]
    fn reads_real_output() {
        let all = record(ROWS);
        assert_eq!((all.rows(), all.bad_lines), (4, 0));
        let clock = Clock {
            launch: 19342970342752 - 10_000_000,
            per_second: 1e7,
        };
        let picked = all.pick(&BTreeSet::from([64380]), clock).unwrap();
        assert_eq!(picked.app, "tb-testapp.exe");
        assert_eq!(picked.present_mode.as_deref(), Some("Composed: Flip"));
        assert_eq!(picked.frames.len(), 3);
        assert_eq!(picked.dropped, 1);
        assert_eq!(
            picked.frames[0],
            Frame {
                t: 1.0,
                ms: 16.5928
            }
        );
        assert!((picked.frames[1].t - 1.0174247).abs() < 1e-9);
        assert_eq!(
            all.who_presented(clock.launch),
            ["tb-testapp.exe (3 frames)"]
        );
        assert!(all.pick(&BTreeSet::from([1]), clock).is_none());
    }

    #[test]
    fn reads_utf16_split_anywhere() {
        let text = format!("\u{feff}{HEADER}\r\n{}", ROWS.replace('\n', "\r\n"));
        let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        for size in [1, 7, 4096] {
            let (mut lines, mut all) = (Lines::default(), Recording::default());
            for chunk in bytes.chunks(size) {
                lines.push(chunk, |line| all.line(line));
            }
            assert_eq!((all.rows(), all.bad_lines), (4, 0));
            assert_eq!(lines.finish(), None);
        }
        let mut lines = Lines::default();
        let mut got = Vec::new();
        lines.push(b"one\r\ntwo\nthr", |line| got.push(line.to_owned()));
        assert_eq!(got, ["one", "two"]);
        assert_eq!(lines.finish().as_deref(), Some("thr"));
    }

    #[test]
    fn a_program_name_can_hold_commas() {
        let all = record(&ROWS.replace("tb-testapp.exe", "one, two.exe"));
        assert_eq!(all.bad_lines, 0);
        assert_eq!(all.processes[&64380].app, "one, two.exe");
    }

    #[test]
    fn damaged_lines_are_counted_and_skipped() {
        let all = record(
            "a.exe,1,0x1\nwarning: something\n\na.exe,x,0x1,DXGI,0,512,0,0,0,16,0,Composed: Flip,0,0,0,0,5",
        );
        assert_eq!((all.rows(), all.bad_lines), (0, 3));
        let mut wrong = Recording::default();
        wrong.line("Application,ProcessID");
        assert_eq!(wrong.bad_lines, 1);
    }

    #[test]
    fn frames_before_the_launch_and_of_other_programs_are_left_out() {
        let all = rows(&[
            row(1, 7, 990, 10.0),
            row(1, 7, 1010, 20.0),
            row(1, 7, 1030, 20.0),
            row(2, 7, 1010, 1.0),
            row(2, 7, 1011, 1.0),
            row(2, 7, 1012, 1.0),
        ]);
        assert_eq!(frames(&all, &[1]), [(0.01, 20.0), (0.03, 20.0)]);
        // The process with the most frames wins.
        assert_eq!(frames(&all, &[1, 2]).len(), 3);
    }

    #[test]
    fn only_one_of_two_windows_counts_but_a_replaced_one_continues() {
        let all = rows(&[
            row(1, 7, 1010, 10.0),
            row(1, 7, 1020, 10.0),
            row(1, 7, 1030, 10.0),
            row(1, 8, 1015, 10.0),
            row(1, 8, 1025, 10.0),
            row(1, 9, 1500, 20.0),
        ]);
        assert_eq!(
            frames(&all, &[1]),
            [(0.01, 10.0), (0.02, 10.0), (0.03, 10.0), (0.5, 20.0)]
        );
    }

    #[test]
    fn a_long_pause_is_not_lost() {
        // Idle for 5 seconds, after which PresentMon skips a present.
        let all = rows(&[row(1, 7, 1010, 10.0), row(1, 7, 6030, 20.0)]);
        assert_eq!(
            frames(&all, &[1]),
            [(0.01, 10.0), (5.01, 5000.0), (5.03, 20.0)]
        );
    }

    #[test]
    fn live_frames_come_once() {
        let mut all = rows(&[row(1, 7, 990, 10.0), row(1, 7, 1010, 20.0)]);
        let mut live = Live::default();
        let pids = BTreeSet::from([1]);
        assert_eq!(live.next(&all, &pids, CLOCK).len(), 1);
        assert_eq!(live.next(&all, &pids, CLOCK).len(), 0);
        all.line(&row(1, 7, 1030, 20.0));
        assert_eq!(live.next(&all, &pids, CLOCK), [Frame { t: 0.03, ms: 20.0 }]);
        assert_eq!(live.next(&all, &BTreeSet::new(), CLOCK).len(), 0);
    }

    #[test]
    fn finds_the_newest_presentmon() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(find_in(dir.path()), None);
        for name in [
            "PresentMon-2.6.1-x64.exe",
            "PresentMon-2.10.0-x64.exe",
            "PresentMon-2.11.0-x86.exe",
        ] {
            fs::write(dir.path().join(name), "").unwrap();
        }
        let name = |p: PathBuf| p.file_name().unwrap().to_owned();
        assert_eq!(
            find_in(dir.path()).map(name).unwrap(),
            "PresentMon-2.10.0-x64.exe"
        );
        fs::write(dir.path().join("PresentMon.exe"), "").unwrap();
        assert_eq!(find_in(dir.path()).map(name).unwrap(), "PresentMon.exe");
    }
}
