//! Resolution, refresh rate and variable refresh of the main screen.

#[derive(Debug, Clone, PartialEq)]
pub struct Display {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: Option<f64>,
    /// Variable refresh rate (FreeSync, G-Sync) is switched on.
    pub vrr: Option<bool>,
}

impl Display {
    /// For example "2560x1440".
    pub fn resolution(&self) -> String {
        format!("{}x{}", self.width, self.height)
    }
}

/// `None` without a screen, or when nothing could tell.
pub fn read() -> Option<Display> {
    imp::read()
}

/// To the hundredth: tools print 59.95, 59.951 or 59.95053 for the same mode.
fn round_hz(hz: f64) -> Option<f64> {
    (hz.is_finite() && hz > 0.0).then(|| (hz * 100.0).round() / 100.0)
}

#[cfg(windows)]
mod imp {
    use tracing::debug;
    use windows::Win32::{
        Devices::Display::{
            DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO,
            GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
        },
        Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS},
    };

    use super::{Display, round_hz};

    /// Windows has no documented way to ask whether variable refresh is on.
    pub fn read() -> Option<Display> {
        let (paths, modes) = active_paths()?;
        paths.iter().find_map(|path| {
            // SAFETY: a plain index, because virtual modes were not asked for.
            let index = unsafe { path.sourceInfo.Anonymous.modeInfoIdx };
            let mode = modes.get(index as usize)?;
            if mode.infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
                return None;
            }
            // SAFETY: the type says that this is the field in use.
            let source = unsafe { mode.Anonymous.sourceMode };
            // The primary screen is the one at the origin.
            if (source.position.x, source.position.y) != (0, 0) {
                return None;
            }
            let rate = path.targetInfo.refreshRate;
            Some(Display {
                width: source.width,
                height: source.height,
                refresh_hz: round_hz(f64::from(rate.Numerator) / f64::from(rate.Denominator)),
                vrr: None,
            })
        })
    }

    fn active_paths() -> Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
        // A screen may be plugged in between the two calls.
        for _ in 0..3 {
            let (mut path_count, mut mode_count) = (0, 0);
            // SAFETY: both pointers are valid for the call.
            let result = unsafe {
                GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
            };
            if result != ERROR_SUCCESS {
                debug!(?result, "could not list the screens");
                return None;
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
            // SAFETY: the counts are the lengths of the buffers.
            let result = unsafe {
                QueryDisplayConfig(
                    QDC_ONLY_ACTIVE_PATHS,
                    &mut path_count,
                    paths.as_mut_ptr(),
                    &mut mode_count,
                    modes.as_mut_ptr(),
                    None,
                )
            };
            if result == ERROR_SUCCESS {
                paths.truncate(path_count as usize);
                modes.truncate(mode_count as usize);
                return Some((paths, modes));
            }
            debug!(?result, "could not read the screens");
            if result != ERROR_INSUFFICIENT_BUFFER {
                return None;
            }
        }
        None
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::{env, fs};

    use super::{Display, parse};
    use crate::env::tool::output;

    /// Every desktop has its own tool, and only that one knows the real mode: under Wayland,
    /// `xrandr` shows a stand-in.
    pub fn read() -> Option<Display> {
        let set = |name| env::var_os(name).is_some_and(|value| !value.is_empty());
        let desktop = env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        let ask = |program, args: &[&str], parser: fn(&str) -> Option<Display>| {
            output(program, args).and_then(|text| parser(&text))
        };

        let mut found = None;
        if set("HYPRLAND_INSTANCE_SIGNATURE") {
            found = ask("hyprctl", &["monitors", "-j"], parse::hyprland);
        }
        if found.is_none() && set("NIRI_SOCKET") {
            found = ask("niri", &["msg", "--json", "outputs"], parse::niri);
        }
        if found.is_none() && set("SWAYSOCK") {
            found = ask("swaymsg", &["-r", "-t", "get_outputs"], parse::sway);
        }
        if found.is_none() && desktop.contains("KDE") {
            found = ask("kscreen-doctor", &["-j"], parse::kscreen);
        }
        if found.is_none() && set("WAYLAND_DISPLAY") {
            found = ask("wlr-randr", &["--json"], parse::wlr_randr);
        }
        if found.is_none() && set("DISPLAY") {
            found = ask("xrandr", &["--current"], parse::xrandr);
        }
        found.or_else(from_kernel)
    }

    /// The preferred mode of the first connected screen, which is only a guess at the current one.
    fn from_kernel() -> Option<Display> {
        let mut connectors: Vec<_> = fs::read_dir("/sys/class/drm")
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .collect();
        connectors.sort();
        connectors.iter().find_map(|connector| {
            let enabled = fs::read_to_string(connector.join("enabled")).ok()?;
            if enabled.trim() != "enabled" {
                return None;
            }
            parse::size(
                fs::read_to_string(connector.join("modes"))
                    .ok()?
                    .lines()
                    .next()?,
            )
        })
    }
}

/// Readers for what the Linux tools print.
#[cfg(any(target_os = "linux", test))]
mod parse {
    use serde_json::Value;

    use super::{Display, round_hz};

    fn number(value: &Value) -> Option<u32> {
        u32::try_from(value.as_u64()?).ok().filter(|&n| n > 0)
    }

    fn display(mode: &Value, hz: Option<f64>, vrr: Option<bool>) -> Option<Display> {
        Some(Display {
            width: number(&mode["width"])?,
            height: number(&mode["height"])?,
            refresh_hz: hz.and_then(round_hz),
            vrr,
        })
    }

    /// The screen for which `main` holds, or else the first.
    fn pick(outputs: Vec<&Value>, main: impl Fn(&Value) -> bool) -> Option<&Value> {
        let index = outputs.iter().position(|o| main(o)).unwrap_or(0);
        outputs.get(index).copied()
    }

    pub fn hyprland(text: &str) -> Option<Display> {
        let json: Value = serde_json::from_str(text).ok()?;
        let outputs = json.as_array()?.iter().collect();
        let output = pick(outputs, |o| o["focused"] == true)?;
        display(
            output,
            output["refreshRate"].as_f64(),
            output["vrr"].as_bool(),
        )
    }

    pub fn sway(text: &str) -> Option<Display> {
        let json: Value = serde_json::from_str(text).ok()?;
        let outputs = json.as_array()?.iter();
        let outputs = outputs.filter(|o| o["active"] == true).collect();
        let output = pick(outputs, |o| o["focused"] == true)?;
        let mode = &output["current_mode"];
        let vrr = output["adaptive_sync_status"]
            .as_str()
            .map(|s| s == "enabled");
        display(mode, mode["refresh"].as_f64().map(|mhz| mhz / 1000.0), vrr)
    }

    pub fn niri(text: &str) -> Option<Display> {
        let json: Value = serde_json::from_str(text).ok()?;
        // Screens that are switched off have no mode.
        let mut outputs = json.as_object()?.values();
        let output = outputs.find(|o| o["current_mode"].is_u64())?;
        let index = usize::try_from(output["current_mode"].as_u64()?).ok()?;
        let mode = output["modes"].get(index)?;
        let hz = mode["refresh_rate"].as_f64().map(|mhz| mhz / 1000.0);
        display(mode, hz, output["vrr_enabled"].as_bool())
    }

    pub fn kscreen(text: &str) -> Option<Display> {
        // Some versions print a message before the JSON.
        let json: Value = serde_json::from_str(text.get(text.find('{')?..)?).ok()?;
        let outputs = json["outputs"].as_array()?.iter();
        let outputs = outputs.filter(|o| o["enabled"] == true).collect();
        let output = pick(outputs, |o| o["priority"] == 1 || o["primary"] == true)?;
        let mut modes = output["modes"].as_array()?.iter();
        let mode = modes.find(|mode| mode["id"] == output["currentModeId"])?;
        let vrr = match output["vrrPolicy"].as_u64() {
            Some(0) => Some(false),
            Some(1) => Some(true),
            // "Automatic" is also the setting of screens that cannot do it.
            _ => None,
        };
        display(&mode["size"], mode["refreshRate"].as_f64(), vrr)
    }

    pub fn wlr_randr(text: &str) -> Option<Display> {
        let json: Value = serde_json::from_str(text).ok()?;
        let mut outputs = json.as_array()?.iter();
        let output = outputs.find(|o| o["enabled"] == true)?;
        let mut modes = output["modes"].as_array()?.iter();
        let mode = modes.find(|mode| mode["current"] == true)?;
        display(
            mode,
            mode["refresh"].as_f64(),
            output["adaptive_sync"].as_bool(),
        )
    }

    pub fn xrandr(text: &str) -> Option<Display> {
        let mut first = None;
        let mut is_primary = false;
        for line in text.lines() {
            if !line.starts_with(' ') {
                is_primary = line.contains(" connected primary ");
                continue;
            }
            // The current mode is marked: "   2560x1440    143.97*+ 120.00".
            let mut fields = line.split_whitespace();
            let Some(mut display) = fields.next().and_then(size) else {
                continue;
            };
            let Some(rate) = fields.find(|field| field.contains('*')) else {
                continue;
            };
            let rate = rate.trim_end_matches(['*', '+']).parse().ok();
            display.refresh_hz = rate.and_then(round_hz);
            if is_primary {
                return Some(display);
            }
            first.get_or_insert(display);
        }
        first
    }

    /// "2560x1440", or "1920x1080i" for an interlaced mode.
    pub fn size(text: &str) -> Option<Display> {
        let (width, height) = text.trim().trim_end_matches('i').split_once('x')?;
        Some(Display {
            width: width.parse().ok()?,
            height: height.parse().ok()?,
            refresh_hz: None,
            vrr: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is(found: Option<Display>, size: &str, hz: f64, vrr: Option<bool>) {
        let found = found.expect("a screen");
        assert_eq!(found.resolution(), size);
        assert_eq!(found.refresh_hz, Some(hz));
        assert_eq!(found.vrr, vrr);
    }

    #[test]
    fn reads_what_wayland_tools_print() {
        let text = r#"[{"id":0,"width":1920,"height":1080,"refreshRate":60.0,"focused":false,"vrr":false},
            {"id":1,"width":2560,"height":1600,"refreshRate":165.00400,"focused":true,"vrr":true}]"#;
        is(parse::hyprland(text), "2560x1600", 165.0, Some(true));

        let text = r#"[{"name":"HDMI-A-1","active":false},{"name":"DP-1","active":true,"focused":true,
            "adaptive_sync_status":"disabled","current_mode":{"width":2560,"height":1440,"refresh":143972}}]"#;
        is(parse::sway(text), "2560x1440", 143.97, Some(false));

        let text = r#"{"DP-2":{"modes":[{"width":800,"height":600,"refresh_rate":60000}],"current_mode":null},
            "eDP-1":{"modes":[{"width":1280,"height":720,"refresh_rate":60000},
            {"width":2560,"height":1600,"refresh_rate":165004}],"current_mode":1,"vrr_enabled":true}}"#;
        is(parse::niri(text), "2560x1600", 165.0, Some(true));

        let text = r#"[{"name":"DP-1","enabled":true,"adaptive_sync":false,"modes":[
            {"width":1920,"height":1080,"refresh":60.0,"current":false},
            {"width":3840,"height":2160,"refresh":119.879997,"current":true}]}]"#;
        is(parse::wlr_randr(text), "3840x2160", 119.88, Some(false));
    }

    #[test]
    fn kscreen_reports_the_main_screen() {
        let text = |policy: u8| {
            format!(
                r#"note
                {{"outputs":[{{"enabled":true,"priority":2,"currentModeId":"1","modes":[]}},
                {{"enabled":true,"priority":1,"currentModeId":"7","vrrPolicy":{policy},"modes":[
                {{"id":"6","refreshRate":60,"size":{{"width":1920,"height":1080}}}},
                {{"id":"7","refreshRate":164.999,"size":{{"width":2560,"height":1440}}}}]}}]}}"#
            )
        };
        is(parse::kscreen(&text(0)), "2560x1440", 165.0, Some(false));
        is(parse::kscreen(&text(1)), "2560x1440", 165.0, Some(true));
        is(parse::kscreen(&text(2)), "2560x1440", 165.0, None);
    }

    #[test]
    fn xrandr_prefers_the_primary_screen() {
        let text = "Screen 0: minimum 16 x 16, current 4480 x 1440, maximum 32767 x 32767\n\
            HDMI-1 connected 1920x1080+2560+0 (normal left) 527mm x 296mm\n   \
            1920x1080     60.00*+  50.00\nDP-1 connected primary 2560x1440+0+0 597mm x 336mm\n   \
            2560x1440     59.95 +  143.97*\n   1920x1080     60.00\nDP-2 disconnected (normal)\n";
        is(parse::xrandr(text), "2560x1440", 143.97, None);
        is(
            parse::xrandr(&text.replace(" primary", "")),
            "1920x1080",
            60.0,
            None,
        );
        assert_eq!(parse::xrandr("Can't open display\n"), None);
    }

    #[test]
    fn unexpected_output_is_ignored() {
        for text in [
            "",
            "error",
            "[]",
            "{}",
            "[{}]",
            "null",
            "{\"outputs\":[{}]}",
        ] {
            for parser in [
                parse::hyprland,
                parse::sway,
                parse::niri,
                parse::kscreen,
                parse::wlr_randr,
                parse::xrandr,
            ] {
                assert_eq!(parser(text), None, "{text}");
            }
        }
        assert!(parse::size("1920x1080i").is_some());
    }

    #[test]
    fn reading_the_screen_never_fails_badly() {
        if let Some(display) = read() {
            assert!(display.width > 0 && display.height > 0);
        }
    }
}
