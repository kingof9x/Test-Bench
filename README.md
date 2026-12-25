# TestIng-bench

A performance comparison tool for Windows and Linux workstations. It runs two variants of the same software on the same hardware, measures the whole process tree, and says whether the difference is real or noise.

It is built to compare:

- two versions of one program
- two runtimes on Linux, such as Proton versions, Wine or DXVK versions
- native Windows against Proton or Wine on Linux, on one dual-boot machine

## Getting started

Download the zip file (Windows) or tar.gz file (Linux), unpack the whole folder and keep the files together.

- **App:** start `testing-bench-gui`. "Add the demo workload" in the Library gives you something to compare straight away. `testing-bench-gui --demo` shows made-up results without measuring anything.
- **Command line:** everything the app does also works with `testing-bench`. `testing-bench doctor` shows what is detected and what is missing.

The Windows files are not signed, so SmartScreen may warn the first time. Choose **More info**, then **Run anyway**.

### From the command line

The quickest comparison is two command lines:

```
testing-bench compare --cmd-a "7z b 1 -mmt1" --cmd-b "7z b 1 -mmt2" --cooldown 5 --report result.html
```

For anything you test more than once, add it to the library:

```
testing-bench workload add "My game" --frames --seconds 60
testing-bench workload add-variant "My game" "Old version" --exe "C:\Games\old\game.exe"
testing-bench workload add-variant "My game" "New version" --exe "C:\Games\new\game.exe"
testing-bench compare "My game"
```

| Command | What it does |
| --- | --- |
| `doctor` | Shows the machine, the sensors and what is missing |
| `workload` | Manages the library |
| `compare` | Runs an A/B comparison. `--single` measures one variant alone |
| `results`, `history` | Shows earlier verdicts. `results A --against B` compares two sessions |
| `report -o FILE` | Saves a comparison as `.html`, `.pdf`, `.csv` or `.json`. PDF needs Edge, Chrome or Chromium |
| `trend WORKLOAD` | Shows progress over time, or over versions with `--by-version` |
| `export`, `import` | Moves sessions between machines or systems in a `.tbrun` file |
| `mark` | Drops a marker in the running session |
| `run -- PROGRAM` | Measures one program once |
| `diagnostics` | Collects the logs in a zip file |

### Frame times and FPS

- **Windows** uses PresentMon, which is in the `tools` folder. It needs an account in the Performance Log Users group, or administrator rights. `doctor` says how to fix that.
- **Linux** uses MangoHud, which you install yourself. For Steam games, set the game's launch options to what `testing-bench` prints when frames are missing. MangoHud starts logging about a second after the window opens, so "load to first frame" is that much too long there.

### Windows against Linux on one machine

1. On each system, measure the variant for that system alone.
2. On one of them, choose Export in History (or `testing-bench export`), and import the file on the other.
3. Tick both sessions in History and compare.

It warns when the hardware is not the same. Workloads that came from a file show their commands and ask before they run the first time.

### Markers and scripted input

Ctrl+Alt+M drops a marker while a game has the focus. On Linux, bind a key to `testing-bench mark` in your desktop's settings. A workload can be set to count only the part between two markers. It can also press keys, type and click at fixed times to reach the scene you want; on Windows it only does that while the tested program is in front.

### How it decides

- The difference between B and A comes with a 95% confidence interval, from 10,000 bootstrap resamples.
- **B is faster** or **B is slower**: the interval does not include zero.
- **No real difference**: the interval includes zero and is narrow.
- **Too noisy to tell**: the interval includes zero and is wider than plus or minus 5%.
- Runs that stand out are marked, but always counted. A run that crashes, hits its time limit or ends with an error code is left out, and the result says so.

### If something goes wrong

Every command writes a log to `%LOCALAPPDATA%\testing-bench\logs` on Windows and `~/.local/share/testing-bench/logs` on Linux. Set `TESTING_BENCH_LOG=debug` for more detail.

**Help & diagnostics > Save diagnostics** in the app, or `testing-bench diagnostics`, puts the logs and machine details in one zip file. It contains file paths and program names, so look through it before sharing it.

### What the numbers mean

- **CPU time** covers every process in the tree, including those that exited between two samples. It comes from a cgroup on Linux and a Job Object on Windows. Without a systemd user session, Linux falls back to adding up `/proc`, which misses processes whose parent ignores their exit.
- **Memory** is sampled, 10 times a second unless you change `--rate`, so a very short spike can be missed. The exact peak comes from the OS and cannot miss one: committed memory on Windows, memory including file cache in the Linux cgroup. RSS (Linux) and working set (Windows) count memory shared between processes once for each process. PSS splits shared memory instead. Private bytes are what a process has reserved for itself, in RAM or paged out.
- **I/O** is every byte passed through read and write calls, on both systems, whether it came from disk or cache. Linux also shows the part that went to disk.
- **Frame times** are the time between two presented frames. Average FPS is frames divided by time. The 1% low is the average FPS over the slowest 1% of frames. A stutter is a frame longer than twice the rolling median.
- **GPU use and memory** are for the tested program where the system can tell. **Power and temperature** are for the whole chip or card. An integrated GPU has no power reading of its own, because it shares one with the CPU.
- A program started through a service, such as WMI on Windows or a daemon that is already running, is not a child of the launched program and is not measured. On Windows, a program that insists on starting a child outside its job is refused with "access denied".

## Workspace

| Crate | What it is for |
| --- | --- |
| `tb-core` | Data model and statistics, with no OS-specific code |
| `tb-collect` | Platform probing and metric collectors for Windows and Linux |
| `tb-frames` | Frame timing from PresentMon and MangoHud |
| `tb-runner` | Launchers, run order, warmup and cooldown |
| `tb-store` | SQLite storage and `.tbrun` bundles |
| `tb-report` | HTML report, JSON and CSV export |
| `tb-cli` | The `testing-bench` command |
| `tb-gui` | Desktop app over the same crates |
| `tb-testapp` | A predictable program to measure, for tests and for trying things out |

## Development

```
cargo test --workspace
cargo run -p tb-cli -- doctor
```
