//! Warnings worth seeing before spending an hour on a bad setup.

use std::{
    env,
    path::{Path, PathBuf},
    thread,
};

use tb_core::{EnvSnapshot, LaunchSpec, Os, Variant, Workload};
use tracing::info;

use crate::{
    checks::{self, Check},
    env::{
        BACKGROUND_SAMPLE,
        background::{self, Busy},
        display::{self, Display},
        power, steam, tool,
    },
};

/// Above this share of the whole machine, other programs get in the way.
const BUSY_SHARE: f64 = 0.10;

/// `previous` holds the latest stored snapshot of the variants, to spot a resolution mismatch.
pub fn preflight(
    workload: &Workload,
    variants: &[&Variant],
    previous: &[EnvSnapshot],
) -> Vec<Check> {
    let (busy, mut checks) = thread::scope(|scope| {
        let busy = scope.spawn(|| background::busiest(BACKGROUND_SAMPLE));
        let mut checks: Vec<_> = variants.iter().map(|variant| can_start(variant)).collect();
        checks.push(checks::power(&power::read()));
        checks.extend(steam_downloads());
        let display = display::read();
        checks.extend(screen(display.as_ref(), previous, workload.capture_frames));
        if workload.capture_frames {
            checks.extend(checks::frame_capture());
            checks.extend(frame_limits(variants));
        }
        (busy.join().unwrap_or_default(), checks)
    });
    checks.push(background_use(&busy));
    for check in &checks {
        info!(name = check.name, level = ?check.level, detail = check.detail, "preflight");
    }
    checks
}

fn background_use(busy: &[Busy]) -> Check {
    const NAME: &str = "Other programs";
    let total: f64 = busy.iter().map(|program| program.share).sum();
    let pct = total * 100.0;
    match busy.first() {
        Some(top) if total > BUSY_SHARE => Check::warn(
            NAME,
            format!("using {pct:.0}% of the CPU, the busiest is {top}"),
            if top.name.eq_ignore_ascii_case("MsMpEng") {
                "That is the Windows virus scanner. Wait until it is done.".into()
            } else {
                format!(
                    "Wait until {} is done, or close it if you started it yourself.",
                    top.name
                )
            },
        ),
        Some(top) if top.share >= 0.01 => Check::ok(
            NAME,
            format!("using {pct:.0}% of the CPU, the busiest is {top}"),
        ),
        _ => Check::ok(NAME, "the machine is quiet"),
    }
}

fn steam_downloads() -> Option<Check> {
    const NAME: &str = "Steam downloads";
    steam::root()?;
    let apps = steam::downloading();
    if apps.is_empty() {
        return Some(Check::ok(NAME, "nothing is downloading"));
    }
    let names: Vec<_> = apps.iter().map(|app| app.name.as_str()).collect();
    Some(Check::warn(
        NAME,
        format!("Steam is downloading {}", names.join(", ")),
        "Pause it in Steam's download page, or wait until it is done.",
    ))
}

fn screen(display: Option<&Display>, previous: &[EnvSnapshot], frames: bool) -> Vec<Check> {
    const NAME: &str = "Screen";
    let Some(display) = display else {
        return Vec::new();
    };
    let now = display.resolution();
    let mut others: Vec<_> = previous
        .iter()
        .filter_map(|snapshot| snapshot.resolution.as_deref())
        .filter(|resolution| *resolution != now)
        .collect();
    others.sort_unstable();
    others.dedup();

    let mut checks = vec![if others.is_empty() {
        let refresh = display.refresh_hz.map(|hz| format!(" at {hz} Hz"));
        Check::ok(NAME, now + &refresh.unwrap_or_default())
    } else {
        Check::warn(
            NAME,
            format!(
                "now {now}, but earlier runs of these variants used {}. Results at different \
                 resolutions cannot be compared.",
                others.join(" and ")
            ),
            "Set the same resolution as before, or run both variants again.",
        )
    }];
    if frames && display.vrr == Some(true) {
        checks.push(Check::warn(
            "Variable refresh",
            "on (FreeSync or G-Sync), so frametimes follow the game, not the display",
            "Fine if it stays the same for both variants. Otherwise switch it off while testing.",
        ));
    }
    checks
}

/// Settings that hold the frame rate down, as far as they can be seen from outside. A limit inside
/// the game itself cannot.
fn frame_limits(variants: &[&Variant]) -> Vec<Check> {
    let limits: Vec<_> = variants
        .iter()
        .map(|variant| {
            frame_limit(&|name| {
                let own = variant.env.get(name).cloned();
                own.or_else(|| env::var(name).ok())
            })
        })
        .collect();
    let same = limits.windows(2).all(|pair| pair[0] == pair[1]);
    variants
        .iter()
        .zip(&limits)
        .filter(|(_, limits)| !limits.is_empty())
        .map(|(variant, limits)| {
            Check::warn(
                "Frame limit",
                format!(
                    "{} is held back by {}. {}",
                    variant.name,
                    limits.join(" and "),
                    if same {
                        "Differences above that limit will not show."
                    } else {
                        "The other variant is not limited the same way, so this is not a fair \
                         comparison."
                    }
                ),
                "Remove the setting from the variant, unless the limit is what you want to test.",
            )
        })
        .collect()
}

fn frame_limit(setting: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let number = |text: &str| text.trim().parse::<f64>().ok().filter(|n| *n > 0.0);
    let mut found = Vec::new();

    for name in ["DXVK_FRAME_RATE", "VKD3D_FRAME_RATE"] {
        if let Some(fps) = setting(name).as_deref().and_then(number) {
            found.push(format!("{name} ({fps} FPS)"));
        }
    }
    // Comma or semicolon separated "name = value" pairs. MangoHud takes several limits to switch
    // between, such as "60+144", and starts with the first.
    for (name, keys) in [
        ("MANGOHUD_CONFIG", ["fps_limit", "fps_limit"]),
        ("DXVK_CONFIG", ["dxgi.maxFrameRate", "d3d9.maxFrameRate"]),
    ] {
        let Some(text) = setting(name) else { continue };
        let fps = text
            .split([',', ';', '\n'])
            .filter_map(|pair| pair.split_once('='))
            .filter(|(key, _)| keys.contains(&key.trim()))
            .find_map(|(_, value)| number(value.split('+').next()?));
        if let Some(fps) = fps {
            found.push(format!("{name} ({fps} FPS)"));
        }
    }
    let vsync = [
        // 0 is never, 1 leaves it to the program.
        ("vblank_mode", &["2", "3"][..]),
        ("__GL_SYNC_TO_VBLANK", &["1"]),
        ("MESA_VK_WSI_PRESENT_MODE", &["fifo", "relaxed"]),
    ];
    for (name, on) in vsync {
        if let Some(value) = setting(name)
            && on.contains(&value.trim())
        {
            found.push(format!("vsync ({name}={value})"));
        }
    }
    found
}

/// Whether the variant could be launched at all.
fn can_start(variant: &Variant) -> Check {
    let name = format!("Variant {}", variant.name);
    let problem = if variant.launch.runs_on(Os::current()) {
        launch_problem(variant)
    } else {
        Some((
            format!("cannot run on {}", Os::current().label()),
            "Run it on Linux, or pick another variant.".into(),
        ))
    };
    match problem {
        Some((detail, fix)) => Check::bad(&name, detail, fix),
        None => Check::ok(&name, "ready to start"),
    }
}

/// What is wrong, and what to do about it.
fn launch_problem(variant: &Variant) -> Option<(String, String)> {
    let program = |path: &str, cwd: Option<&str>| program_problem(path, cwd);
    let folder = |cwd: &Option<String>| {
        let cwd = cwd.as_deref().filter(|cwd| !cwd.is_empty())?;
        (!Path::new(cwd).is_dir()).then(|| {
            (
                format!("the working folder {cwd} does not exist"),
                "Correct the working folder of this variant.".into(),
            )
        })
    };
    match &variant.launch {
        LaunchSpec::Exe { path, cwd, .. } => folder(cwd).or_else(|| program(path, cwd.as_deref())),
        LaunchSpec::Command { line, cwd } => folder(cwd).or_else(|| {
            line.trim().is_empty().then(|| {
                (
                    "the command line is empty".into(),
                    "Fill in the command line of this variant.".into(),
                )
            })
        }),
        LaunchSpec::Steam { app_id, .. } => steam_problem(*app_id),
        LaunchSpec::Attach { process_name } => process_name.trim().is_empty().then(|| {
            (
                "no process name is set".into(),
                "Fill in the name of the program to attach to.".into(),
            )
        }),
        LaunchSpec::Umu { .. } | LaunchSpec::Wine { .. } => compat_problem(variant),
    }
}

fn steam_problem(app_id: u32) -> Option<(String, String)> {
    if steam::root().is_none() {
        return Some((
            "Steam was not found".into(),
            "Install Steam and start it once.".into(),
        ));
    }
    (!steam::installed(app_id)).then(|| {
        (
            format!("Steam app {app_id} is not installed"),
            "Install it in Steam, or correct the app id.".into(),
        )
    })
}

#[cfg(windows)]
fn compat_problem(_variant: &Variant) -> Option<(String, String)> {
    // `runs_on` has already said no.
    None
}

#[cfg(target_os = "linux")]
fn compat_problem(variant: &Variant) -> Option<(String, String)> {
    use crate::env::runtime;

    let missing = |name: &str, package: &str| {
        (
            format!("{name} was not found"),
            format!("Install the package {package}."),
        )
    };
    match &variant.launch {
        LaunchSpec::Umu {
            exe, proton_path, ..
        } => {
            if tool::find("umu-run").is_none() {
                return Some(missing("umu-run", "umu-launcher"));
            }
            // A name instead of a path is downloaded by umu-run when needed.
            if let Some(path) = proton_path.as_deref().filter(|path| path.contains('/'))
                && runtime::proton_folder(variant).is_none()
            {
                return Some((
                    format!("the Proton folder {path} does not exist"),
                    "Correct the Proton folder of this variant.".into(),
                ));
            }
            windows_program_problem(exe)
        }
        LaunchSpec::Wine { exe, .. } => {
            let wine = runtime::wine_program(variant);
            let found = if wine.contains('/') {
                tool::runnable(Path::new(&wine)).is_some()
            } else {
                tool::find(&wine).is_some()
            };
            if !found {
                return Some(missing(&wine, "wine"));
            }
            windows_program_problem(exe)
        }
        _ => None,
    }
}

/// Only full Linux paths can be checked: "notepad" or "C:\game.exe" are looked up by Wine.
#[cfg(target_os = "linux")]
fn windows_program_problem(exe: &str) -> Option<(String, String)> {
    (exe.starts_with('/') && !Path::new(exe).is_file()).then(|| not_there(exe))
}

fn not_there(path: &str) -> (String, String) {
    (
        format!("the program {path} does not exist"),
        "Correct the path of this variant, or install the program again.".into(),
    )
}

fn program_problem(path: &str, cwd: Option<&str>) -> Option<(String, String)> {
    if path.trim().is_empty() {
        return Some((
            "no program is set".into(),
            "Choose the program of this variant.".into(),
        ));
    }
    let file = Path::new(path);
    // Systems disagree on whether a relative path starts at our folder or the program's.
    let mut candidates = vec![PathBuf::from(file)];
    if let Some(cwd) = cwd.filter(|_| file.is_relative()) {
        candidates.push(Path::new(cwd).join(file));
    }
    if candidates.iter().any(|path| tool::runnable(path).is_some()) {
        return None;
    }
    if file.components().count() == 1 && tool::find(path).is_some() {
        return None;
    }
    if candidates.iter().any(|path| path.is_dir()) {
        return Some((
            format!("{path} is a folder, not a program"),
            "Choose the program inside it.".into(),
        ));
    }
    if candidates.iter().any(|path| path.is_file()) {
        return Some((
            format!("{path} is not marked as a program"),
            format!("Run: chmod +x '{path}'"),
        ));
    }
    Some(not_there(path))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use tb_core::WorkloadKind;

    use super::*;
    use crate::checks::Level;

    fn exe(path: &str) -> Variant {
        Variant::new(
            "v",
            LaunchSpec::Exe {
                path: path.into(),
                args: vec![],
                cwd: None,
            },
        )
    }

    #[test]
    fn finds_missing_programs() {
        let own = env::current_exe().unwrap();
        assert_eq!(can_start(&exe(&own.to_string_lossy())).level, Level::Ok);
        let shell = if cfg!(windows) { "cmd" } else { "sh" };
        assert_eq!(can_start(&exe(shell)).level, Level::Ok);

        let missing = can_start(&exe("no-such-folder/no-such-program"));
        assert_eq!(missing.level, Level::Bad);
        assert!(missing.detail.contains("does not exist"));
        let folder = can_start(&exe(&own.parent().unwrap().to_string_lossy()));
        assert!(folder.detail.contains("is a folder"));
    }

    #[test]
    fn relative_programs_may_start_in_the_working_folder() {
        let own = env::current_exe().unwrap();
        let mut variant = exe(&own.file_name().unwrap().to_string_lossy());
        assert_eq!(can_start(&variant).level, Level::Bad);
        if let LaunchSpec::Exe { cwd, .. } = &mut variant.launch {
            *cwd = Some(own.parent().unwrap().to_string_lossy().into_owned());
        }
        assert_eq!(can_start(&variant).level, Level::Ok);
    }

    #[test]
    fn frame_limits_from_settings() {
        let limits = |pairs: &[(&str, &str)]| {
            let map: BTreeMap<_, _> = pairs.iter().copied().collect();
            frame_limit(&|name| map.get(name).map(ToString::to_string))
        };
        assert_eq!(
            limits(&[("DXVK_FRAME_RATE", "60")]),
            ["DXVK_FRAME_RATE (60 FPS)"]
        );
        assert_eq!(
            limits(&[("MANGOHUD_CONFIG", "cpu_temp,fps_limit=144+60")]),
            ["MANGOHUD_CONFIG (144 FPS)"]
        );
        assert_eq!(
            limits(&[(
                "DXVK_CONFIG",
                "dxgi.maxFrameRate = 90; dxgi.hideAmdGpu = True"
            )]),
            ["DXVK_CONFIG (90 FPS)"]
        );
        assert_eq!(limits(&[("vblank_mode", "3")]), ["vsync (vblank_mode=3)"]);
        assert!(
            limits(&[
                ("DXVK_FRAME_RATE", "0"),
                ("MANGOHUD_CONFIG", "fps_limit=0,no_display"),
                ("vblank_mode", "0"),
            ])
            .is_empty()
        );
    }

    #[test]
    fn a_limit_on_one_side_only_is_called_out() {
        let (mut a, b) = (exe("a"), exe("b"));
        a.env.insert("DXVK_FRAME_RATE".into(), "60".into());
        let checks = frame_limits(&[&a, &b]);
        assert_eq!(checks.len(), 1);
        assert!(checks[0].detail.contains("not a fair comparison"));
        assert!(!frame_limits(&[&a, &a])[0].detail.contains("not a fair"));
    }

    #[test]
    fn screen_differences() {
        let display = Display {
            width: 2560,
            height: 1440,
            refresh_hz: Some(165.0),
            vrr: Some(true),
        };
        let ran_at = |resolution: &str| EnvSnapshot {
            resolution: Some(resolution.into()),
            ..EnvSnapshot::default()
        };
        let levels = |previous: &[EnvSnapshot], frames| {
            let checks = screen(Some(&display), previous, frames);
            checks.iter().map(|c| c.level).collect::<Vec<_>>()
        };
        assert_eq!(levels(&[ran_at("2560x1440")], false), [Level::Ok]);
        assert_eq!(levels(&[], true), [Level::Ok, Level::Warn]);
        assert_eq!(levels(&[ran_at("1920x1080")], false), [Level::Warn]);
        assert!(screen(None, &[], true).is_empty());
    }

    #[test]
    fn busy_machine() {
        let busy = |share| Busy {
            name: "indexer".into(),
            share,
        };
        let check = background_use(&[busy(0.25), busy(0.02)]);
        assert_eq!(check.level, Level::Warn);
        assert_eq!(
            check.detail,
            "using 27% of the CPU, the busiest is indexer 25%"
        );
        assert_eq!(background_use(&[busy(0.02)]).level, Level::Ok);
        assert_eq!(background_use(&[]).level, Level::Ok);
    }

    #[test]
    fn whole_checklist() {
        let workload = Workload::new("Demo", WorkloadKind::Game);
        let own = exe(&env::current_exe().unwrap().to_string_lossy());
        let wine = Variant::new(
            "wine",
            LaunchSpec::Wine {
                exe: "/no/such/game.exe".into(),
                args: vec![],
                prefix: None,
                wine_bin: None,
            },
        );
        let checks = preflight(&workload, &[&own, &wine], &[]);
        assert_eq!(checks[0].level, Level::Ok);
        assert_eq!(checks[1].level, Level::Bad);
        for name in ["Power", "Other programs"] {
            assert!(checks.iter().any(|check| check.name == name), "{name}");
        }
    }
}
