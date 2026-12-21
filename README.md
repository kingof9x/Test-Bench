# TestIng-bench

A performance comparison tool for Windows and Linux workstations. It runs two variants of the same software on the same hardware, measures the whole process tree, and says whether the difference is real or noise.

It is built to compare:

- two versions of one program
- two runtimes on Linux, such as Proton versions, Wine or DXVK versions
- native Windows against Proton or Wine on Linux, on one dual-boot machine

## Status

Early. The only command so far is `doctor`, which shows the OS, CPU and GPU of the machine it runs on:

```
testing-bench doctor
```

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

## Development

```
cargo test --workspace
cargo run -p tb-cli -- doctor
```
