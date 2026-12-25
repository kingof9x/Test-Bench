# TestIng-bench

A performance comparison tool for Windows and Linux workstations. It runs two variants of the same software on the same hardware, measures the whole process tree, and says whether the difference is real or noise.

It is built to compare:

- two versions of one program
- two runtimes on Linux, such as Proton versions, Wine or DXVK versions
- native Windows against Proton or Wine on Linux, on one dual-boot machine

## Status

Early. These commands work so far.

`doctor` shows the OS, CPU and GPU of the machine it runs on:

```
testing-bench doctor
```

`run` launches a program and measures CPU, memory and I/O for the whole process tree:

```
testing-bench run -- 7z b
```

Everything after `--` is the program and its arguments. Measuring stops when the program and every process it started have exited; `--stop-at-exit` stops when the program itself exits. Each run is saved to an SQLite database: `~/.local/share/testing-bench/runs.db` on Linux, `%LOCALAPPDATA%\testing-bench\runs.db` on Windows.

### Comparing two things

The quickest way is two command lines:

```
testing-bench compare --cmd-a "7z b 1 -mmt1" --cmd-b "7z b 1 -mmt2" --cooldown 5 --report result.html
```

For anything you test more than once, add it to the library:

```
testing-bench workload add --help
testing-bench workload add-variant --help
testing-bench workload list
testing-bench compare "My workload"
```

By default each variant gets one warmup run that is thrown away and five measured runs, in the order A B B A, with up to 60 seconds of cooldown between runs. `history` lists all sessions, `results` shows one again, and `report -o file` saves it as `.html`, `.pdf`, `.csv` or `.json`. PDF needs Edge, Chrome or Chromium.

### How it decides

- The difference between B and A comes with a 95% confidence interval, from 10,000 bootstrap resamples.
- **B is faster** or **B is slower**: the interval does not include zero.
- **No real difference**: the interval includes zero and is narrow.
- **Too noisy to tell**: the interval includes zero and is wider than plus or minus 5%.
- Runs that stand out are marked, but always counted. A run that crashes, hits its time limit or ends with an error code is left out, and the result says so.

### If something goes wrong

Every command writes a log to `%LOCALAPPDATA%\testing-bench\logs` on Windows and `~/.local/share/testing-bench/logs` on Linux. Set `TESTING_BENCH_LOG=debug` for more detail.

### What the numbers mean

- **CPU time** covers every process in the tree, including those that exited between two samples. It comes from a cgroup on Linux and a Job Object on Windows. Without a systemd user session, Linux falls back to adding up `/proc`, which misses processes whose parent ignores their exit.
- **Memory** is sampled, 10 times a second unless you change `--rate`, so a very short spike can be missed. The exact peak comes from the OS and cannot miss one: committed memory on Windows, memory including file cache in the Linux cgroup. RSS (Linux) and working set (Windows) count memory shared between processes once for each process. PSS splits shared memory instead. Private bytes are what a process has reserved for itself, in RAM or paged out.
- **I/O** is every byte passed through read and write calls, on both systems, whether it came from disk or cache. Linux also shows the part that went to disk.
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
