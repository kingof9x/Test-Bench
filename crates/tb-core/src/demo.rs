//! Made-up but realistic data, for tests and for the app's demo mode.

use crate::stats::{Rng, summarize};
use crate::*;
use chrono::{DateTime, Duration, TimeZone, Utc};

fn start() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 19, 18, 0, 0).unwrap()
}

pub fn fingerprint() -> HwFingerprint {
    HwFingerprint::new("AMD Ryzen 9 7950X", "1002:744c", 64 << 30, "Example board")
}

struct Shape {
    base_ms: f64,
    jitter: f64,
    hitch: f64,
    load_s: f64,
    mem_gb: f64,
    cpu: f64,
    source: FrameSource,
}

fn game_run(w: &Workload, v: &Variant, slot: Slot, order: u32, env: &EnvSnapshot, shape: &Shape) -> RunData {
    let mut rng = Rng(u64::from(order) * 7919 + shape.base_ms.to_bits());
    let drift = 1.0 + (rng.unit() - 0.5) * 0.012;
    let play_s = 60.0;
    let mut t = shape.load_s + (rng.unit() - 0.5) * 0.8;
    let end = t + play_s;
    let mut frames = Vec::new();
    while t < end {
        let mut ms = (shape.base_ms + (rng.unit() - 0.5) * shape.jitter) * drift;
        if rng.unit() < shape.hitch {
            ms += 8.0 + rng.unit() * 18.0;
        }
        t += ms / 1000.0;
        frames.push(Frame { t, ms });
    }
    let frames = FrameLog { source: shape.source, source_version: None, app: "demo.exe".into(), present_mode: None, frames };
    let samples: Vec<Sample> = (1..=(end * 10.0) as u32)
        .map(|i| {
            let t = f64::from(i) / 10.0;
            let ramp = (t / shape.load_s).min(1.0);
            let cpu_pct = shape.cpu * (0.4 + 0.6 * ramp) + rng.unit() * 6.0;
            Sample {
                t,
                cpu_pct,
                cpu_user_s: t * shape.cpu * 0.27,
                cpu_sys_s: t * shape.cpu * 0.05,
                mem_bytes: (shape.mem_gb * ramp * (1.0 + rng.unit() * 0.02) * 1_073_741_824.0) as u64,
                mem_private_bytes: (shape.mem_gb * ramp * 0.9 * 1_073_741_824.0) as u64,
                read_bytes: (ramp * 6.0e9) as u64,
                write_bytes: (t * 2.0e5) as u64,
                processes: 4,
                gpu_pct: Some(70.0 * ramp + rng.unit() * 25.0),
                gpu_mem_bytes: Some((8.9 * ramp * 1_073_741_824.0) as u64),
                gpu_power_w: Some(285.0 + rng.unit() * 8.0),
                gpu_temp_c: Some(50.0 + 18.0 * ramp),
                cpu_power_w: None,
                cpu_temp_c: Some(48.0 + 23.0 * ramp),
                self_cpu_pct: 0.5 + rng.unit() * 0.2,
                ..Default::default()
            }
        })
        .collect();
    let markers = vec![Marker { t: shape.load_s + 5.0, label: "bench start".into() }];
    finish(w, v, slot, order, env, end, samples, Some(frames), markers, "")
}

#[allow(clippy::too_many_arguments)]
fn finish(
    w: &Workload,
    v: &Variant,
    slot: Slot,
    order: u32,
    env: &EnvSnapshot,
    duration_s: f64,
    samples: Vec<Sample>,
    frames: Option<FrameLog>,
    markers: Vec<Marker>,
    output: &str,
) -> RunData {
    let (summary, warnings) = summarize(w, duration_s, &samples, frames.as_ref(), &markers, output);
    let run = Run {
        id: format!("demo-{}-{order}", v.id),
        session_id: "demo".into(),
        variant_id: v.id.clone(),
        variant_name: v.name.clone(),
        slot,
        order,
        warmup: order < 2,
        started_at: start() + Duration::minutes(i64::from(order) * 3),
        duration_s,
        exit_code: Some(0),
        status: RunStatus::Ok,
        markers,
        env: env.clone(),
        summary,
        warnings,
        output_tail: output.into(),
    };
    RunData { run, samples, frames }
}

fn variant(id: &str, name: &str, launch: LaunchSpec) -> Variant {
    Variant { id: id.into(), ..Variant::new(name, launch) }
}

/// Native Windows (A) against Proton (B): B is slower.
pub fn game() -> (Workload, CompareInput, CompareInput) {
    let mut w = Workload { id: "demo-game".into(), note: "Built-in benchmark".into(), created_at: start(), ..Workload::new("Example Game", WorkloadKind::Game) };
    let a = variant("demo-native", "Native (Windows)", LaunchSpec::Steam { app_id: 480, process_name: "demo.exe".into(), args: vec![] });
    let mut b = variant(
        "demo-proton",
        "Proton 9.0-4",
        LaunchSpec::Umu { exe: "/games/demo.exe".into(), args: vec![], proton_path: Some("Proton 9.0-4".into()), prefix: None, game_id: Some("umu-480".into()) },
    );
    b.env.insert("DXVK_ASYNC".into(), "0".into());
    w.variants = vec![a.clone(), b.clone()];
    let env_a = EnvSnapshot {
        os: "Windows 11 Pro 24H2".into(),
        kernel: "26100".into(),
        cpu: "AMD Ryzen 9 7950X".into(),
        gpu: "AMD Radeon RX 7900 XTX".into(),
        gpu_driver: "32.0.12033".into(),
        ram_bytes: 64 << 30,
        runtime: "Native (Windows)".into(),
        frame_source: Some("PresentMon".into()),
        power_profile: "High performance".into(),
        on_battery: Some(false),
        resolution: "2560x1440".into(),
        refresh_hz: Some(165.0),
        vrr: Some(true),
        compositor: "DWM".into(),
        launch: a.launch.describe(),
        tool_version: env!("CARGO_PKG_VERSION").into(),
        ..Default::default()
    };
    let env_b = EnvSnapshot {
        os: "CachyOS Linux".into(),
        kernel: "6.12.4".into(),
        gpu_driver: "Mesa 24.3.1".into(),
        runtime: "Proton 9.0-4".into(),
        dxvk: Some("2.5".into()),
        vkd3d: Some("2.14".into()),
        frame_source: Some("MangoHud".into()),
        power_profile: "performance".into(),
        compositor: "KWin (Wayland)".into(),
        launch: b.launch.describe(),
        launch_env: b.env.clone(),
        ..env_a.clone()
    };
    let sa = Shape { base_ms: 8.4, jitter: 1.6, hitch: 0.004, load_s: 21.4, mem_gb: 10.6, cpu: 49.0, source: FrameSource::PresentMon };
    let sb = Shape { base_ms: 9.0, jitter: 2.4, hitch: 0.014, load_s: 24.0, mem_gb: 10.1, cpu: 58.0, source: FrameSource::MangoHud };
    let mut runs = [Vec::new(), Vec::new()];
    // Two warmups, then A B B A A B B A A B.
    for (order, slot) in [0, 1, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1].into_iter().enumerate() {
        let order = order as u32;
        runs[slot].push(if slot == 0 { game_run(&w, &a, Slot::A, order, &env_a, &sa) } else { game_run(&w, &b, Slot::B, order, &env_b, &sb) });
    }
    let [ra, rb] = runs;
    (w, CompareInput { label: a.name, fingerprint: fingerprint(), runs: ra }, CompareInput { label: b.name, fingerprint: fingerprint(), runs: rb })
}

/// Two versions of a command-line renderer: B is faster and has a throughput figure.
pub fn app() -> (Workload, CompareInput, CompareInput) {
    let mut w = Workload { id: "demo-app".into(), note: "Classroom render".into(), created_at: start(), ..Workload::new("Example Renderer", WorkloadKind::App) };
    w.throughput = Some(ThroughputRule { pattern: r"([\d.]+) samples/s".into(), unit: "samples/s".into(), higher_is_better: true });
    let mk = |id: &str, ver: &str| {
        let mut v = variant(id, ver, LaunchSpec::Exe { path: format!("render-{ver}.exe"), args: vec!["--bench".into()], cwd: None });
        v.software_version = Some(ver.into());
        v
    };
    let (a, b) = (mk("demo-r1", "4.3.1"), mk("demo-r2", "4.3.2"));
    w.variants = vec![a.clone(), b.clone()];
    let mut runs = [Vec::new(), Vec::new()];
    for (order, slot) in [0, 1, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1].into_iter().enumerate() {
        let (v, secs, s) = if slot == 0 { (&a, 42.0, Slot::A) } else { (&b, 38.6, Slot::B) };
        let mut rng = Rng(order as u64 * 104_729 + 17);
        let dur: f64 = secs * (1.0 + (rng.unit() - 0.5) * 0.02);
        let samples: Vec<Sample> = (1..=(dur * 10.0) as u32)
            .map(|i| {
                let t = f64::from(i) / 10.0;
                Sample {
                    t,
                    cpu_pct: 92.0 + rng.unit() * 6.0,
                    cpu_user_s: t * 30.0,
                    cpu_sys_s: t * 0.6,
                    mem_bytes: (3.2e9 + rng.unit() * 2.0e7) as u64,
                    mem_private_bytes: 3_000_000_000,
                    read_bytes: 900_000_000,
                    write_bytes: 40_000_000,
                    processes: 2,
                    cpu_temp_c: Some(60.0 + (t / 2.0).min(22.0)),
                    self_cpu_pct: 0.3,
                    ..Default::default()
                }
            })
            .collect();
        let out = format!("Render finished: {:.1} samples/s", 42_000.0 / dur);
        let env = EnvSnapshot { os: "Windows 11 Pro 24H2".into(), launch: v.launch.describe(), tool_version: env!("CARGO_PKG_VERSION").into(), ..Default::default() };
        runs[slot].push(finish(&w, v, s, order as u32, &env, dur, samples, None, vec![], &out));
    }
    let [ra, rb] = runs;
    (w, CompareInput { label: a.name, fingerprint: fingerprint(), runs: ra }, CompareInput { label: b.name, fingerprint: fingerprint(), runs: rb })
}
