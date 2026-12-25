//! Snapshot of everything about the machine that could explain a difference.

use std::{thread, time::Duration};

use tb_core::{EnvSnapshot, Variant};
use tracing::debug;

use crate::platform::PlatformInfo;

pub mod background;
pub mod display;
pub mod power;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod runtime;
pub mod steam;
pub(crate) mod tool;
mod vdf;

/// How long to watch other programs. Windows counts CPU time in steps of 16 ms.
pub(crate) const BACKGROUND_SAMPLE: Duration = Duration::from_millis(250);
const BACKGROUND_SHOWN: usize = 5;

/// Taken just before every run, so it must finish within about a second.
pub fn snapshot(info: &PlatformInfo, variant: &Variant) -> EnvSnapshot {
    let (background, power, display, runtime) = thread::scope(|scope| {
        // Most of the time goes into this, so do the rest meanwhile.
        let background = scope.spawn(|| background::busiest(BACKGROUND_SAMPLE));
        let power = power::read();
        let display = display::read();
        let runtime = runtime(variant);
        (
            background.join().unwrap_or_default(),
            power,
            display,
            runtime,
        )
    });

    let snapshot = EnvSnapshot {
        os: info.os.clone(),
        kernel: info.kernel.clone(),
        cpu: info.cpu.clone(),
        logical_cpus: info.logical_cpus,
        gpus: info.gpus.clone(),
        gpu_driver: info.gpu_driver.clone(),
        ram_bytes: info.ram_bytes,
        runtime: runtime.name,
        dxvk: runtime.dxvk,
        vkd3d: runtime.vkd3d,
        frame_source: None,
        power_profile: power.profile,
        on_battery: power.on_battery,
        resolution: display.as_ref().map(display::Display::resolution),
        refresh_hz: display.as_ref().and_then(|display| display.refresh_hz),
        vrr: display.as_ref().and_then(|display| display.vrr),
        compositor: compositor(),
        background: background
            .iter()
            .filter(|busy| busy.share >= 0.01)
            .take(BACKGROUND_SHOWN)
            .map(ToString::to_string)
            .collect(),
        launch: Some(variant.launch.describe()),
        launch_env: variant.env.clone(),
        tool_version: None,
    };
    debug!(?snapshot, "took a snapshot of the machine");
    snapshot
}

/// What the program runs on: nothing extra, or a compatibility layer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Runtime {
    name: Option<String>,
    dxvk: Option<String>,
    vkd3d: Option<String>,
}

impl Runtime {
    fn native() -> Self {
        Self {
            name: Some("Native".into()),
            ..Self::default()
        }
    }
}

#[cfg(windows)]
fn runtime(_variant: &Variant) -> Runtime {
    Runtime::native()
}

#[cfg(target_os = "linux")]
fn runtime(variant: &Variant) -> Runtime {
    runtime::detect(variant)
}

#[cfg(windows)]
fn compositor() -> Option<String> {
    Some("DWM".into())
}

#[cfg(target_os = "linux")]
fn compositor() -> Option<String> {
    let var = |name| std::env::var(name).ok().filter(|value| !value.is_empty());
    let desktop = var("XDG_CURRENT_DESKTOP").or_else(|| var("XDG_SESSION_DESKTOP"));
    match (desktop, var("XDG_SESSION_TYPE")) {
        (Some(desktop), Some(session)) => Some(format!("{desktop} ({session})")),
        (desktop, session) => desktop.or(session),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use tb_core::LaunchSpec;

    use super::*;

    #[test]
    fn snapshot_is_quick_and_keeps_the_launch_settings() {
        let info = PlatformInfo::detect();
        let mut variant = Variant::new(
            "v1",
            LaunchSpec::Exe {
                path: "example".into(),
                args: vec!["--fast".into()],
                cwd: None,
            },
        );
        variant.env.insert("KEY".into(), "value".into());

        let start = Instant::now();
        let snapshot = snapshot(&info, &variant);
        let elapsed = start.elapsed();

        // Generous, for a busy test machine.
        assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");
        assert_eq!(snapshot.runtime.as_deref(), Some("Native"));
        assert_eq!(snapshot.launch.as_deref(), Some("example --fast"));
        assert_eq!(snapshot.launch_env, variant.env);
        assert!(snapshot.background.len() <= BACKGROUND_SHOWN);
        if cfg!(windows) {
            assert!(snapshot.power_profile.is_some());
        }
    }
}
