# TestIng-bench

Rust A/B performance tool for Windows and Linux. The binary is `testing-bench`, the crates are `tb-*`, and the display name is TestIng-bench.

## GitHub workflow

- Callum tests and merges. Work on a `claude/<topic>` branch and open a PR. Never commit to main, force-push a pushed branch, merge a PR, or create releases or tags.
- One PR per milestone, M0 to M7 in order. Follow the ship-for-testing skill for each: PR link, Actions link, download links, numbered test steps.
- Keep the PR mergeable: merge main into the branch before handing off.
- Fill in the PR template in plain language. Leave the `test-builds` markers in the description; the build puts the download links between them.
- Ask Callum before choosing anything the plan leaves open.

## Rust

- In agent sessions use `cargo check` and `cargo test` only. Never build with `--release`; CI does that for releases.
- Before pushing, run:
  - `cargo fmt --all --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
- Check the Windows code from Linux with `cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings`. If a crate with C code (such as bundled SQLite) blocks that, rely on the Windows CI job.
- OS-specific code stays behind `cfg(target_os)`. CI must build and test on both `windows-latest` and `ubuntu-latest`.
- The GUI is a thin layer: anything it does must also be possible from the CLI.

## Method rules

- Always measure the whole process tree, never one PID.
- Default protocol: 1 discarded warmup per variant, 5 measured runs each, ABBA order, cooldown of 60 s or until the CPU is within 3 °C of its starting idle temperature.
- Capture an `EnvSnapshot` for every run.
- Cross-OS comparisons need a matching hardware fingerprint (CPU, GPU, RAM size, board). Otherwise warn clearly.
- Record and report TestIng-bench's own CPU overhead.
- No kernel drivers. Anything that needs elevation is optional, and the app says what is missing.

## Statistics

- Average FPS is frames divided by total time, never an average of per-second FPS.
- 1% and 0.1% lows are the average FPS over the slowest 1% and 0.1% of frametimes. Show this definition in the UI.
- Stutter: a frame longer than 2x the rolling median.
- Across runs: mean, SD, CV (flag above 3%), delta with a 95% bootstrap CI (10,000 resamples), Mann-Whitney U.
- Verdict: B faster or slower if the CI excludes 0, "no real difference" if it includes 0, "too noisy" if the CI is wider than +/-5%.
- Flag outlier runs, never drop them silently. Test the stats module against fixed fixtures.

## UI

Dark theme. Variant A is green `#00a862` and variant B is blue `#3d6bff` everywhere.
