//! Power plan and battery.

/// How the machine is powered and how fast it is allowed to run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Power {
    /// For example "Balanced, best performance mode" or "governor powersave, EPP performance".
    pub profile: Option<String>,
    /// Whether that profile favours speed. `None` if it could not be judged.
    pub fast: Option<bool>,
    pub on_battery: Option<bool>,
}

pub fn read() -> Power {
    imp::read()
}

#[cfg(windows)]
mod imp {
    use tracing::debug;
    use windows::{
        Win32::{
            Foundation::{HLOCAL, LocalFree, WIN32_ERROR},
            System::Power::{
                GetSystemPowerStatus, PowerGetActiveScheme, PowerReadACValueIndex,
                PowerReadFriendlyName, SYSTEM_POWER_STATUS,
            },
        },
        core::GUID,
    };
    use windows_registry::LOCAL_MACHINE;

    use super::{Power, describe_plan};

    const SCHEMES: &str = r"SYSTEM\CurrentControlSet\Control\Power\User\PowerSchemes";
    /// Settings that belong to no group.
    const NO_SUBGROUP: GUID = GUID::from_u128(0xfea3413e_7e05_4911_9a71_700331f1c294);
    /// What kind of plan it is, which also works for plans with a name of their own.
    const PERSONALITY: GUID = GUID::from_u128(0x245d8541_3943_4422_b025_13a784f679b7);

    pub fn read() -> Power {
        let on_battery = on_battery();
        let Some(plan) = active_plan() else {
            return Power {
                on_battery,
                ..Power::default()
            };
        };
        let mode = match on_battery {
            Some(true) => "ActiveOverlayDcPowerScheme",
            _ => "ActiveOverlayAcPowerScheme",
        };
        let mode = LOCAL_MACHINE
            .open(SCHEMES)
            .and_then(|key| key.get_string(mode))
            .ok();
        let (profile, fast) = describe_plan(plan_name(&plan), personality(&plan), mode.as_deref());
        Power {
            profile: Some(profile),
            fast,
            on_battery,
        }
    }

    fn on_battery() -> Option<bool> {
        let mut status = SYSTEM_POWER_STATUS::default();
        // SAFETY: the pointer is valid for the call.
        unsafe { GetSystemPowerStatus(&mut status) }.ok()?;
        match status.ACLineStatus {
            0 => Some(true),
            1 => Some(false),
            _ => None,
        }
    }

    fn active_plan() -> Option<GUID> {
        let mut plan = std::ptr::null_mut();
        // SAFETY: the pointer is valid for the call.
        let result = unsafe { PowerGetActiveScheme(None, &mut plan) };
        if result != WIN32_ERROR(0) || plan.is_null() {
            debug!(?result, "could not read the active power plan");
            return None;
        }
        // SAFETY: on success this points at a GUID that is ours to free.
        unsafe {
            let guid = *plan;
            LocalFree(Some(HLOCAL(plan.cast())));
            Some(guid)
        }
    }

    fn personality(plan: &GUID) -> Option<u32> {
        let mut value = 0;
        // SAFETY: all pointers are valid for the call.
        let result = unsafe {
            PowerReadACValueIndex(
                None,
                Some(plan),
                Some(&NO_SUBGROUP),
                Some(&PERSONALITY),
                &mut value,
            )
        };
        (result == WIN32_ERROR(0)).then_some(value)
    }

    fn plan_name(plan: &GUID) -> Option<String> {
        let mut buffer = [0_u16; 512];
        let mut bytes = size_of_val(&buffer) as u32;
        // SAFETY: `bytes` holds the size of the buffer, and both are valid for the call.
        let result = unsafe {
            PowerReadFriendlyName(
                None,
                Some(plan),
                None,
                None,
                Some(buffer.as_mut_ptr().cast()),
                &mut bytes,
            )
        };
        if result != WIN32_ERROR(0) {
            debug!(?result, "could not read the name of the power plan");
            return None;
        }
        let end = buffer.iter().position(|&c| c == 0)?;
        let name = String::from_utf16_lossy(&buffer[..end]).trim().to_owned();
        (!name.is_empty()).then_some(name)
    }
}

/// `personality` is 0 for a power saver plan, 1 for high performance and 2 for balanced. `mode` is
/// the "Power mode" from the Settings app, which fine-tunes a balanced plan.
#[cfg(any(windows, test))]
fn describe_plan(
    name: Option<String>,
    personality: Option<u32>,
    mode: Option<&str>,
) -> (String, Option<bool>) {
    let mode = mode.map(|mode| mode.trim_matches(['{', '}']).to_ascii_lowercase());
    let mode = match mode.as_deref() {
        Some("ded574b5-45a0-4f42-8737-46345c09c238") => Some(("best performance", true)),
        Some("3af9b8d9-7c97-431d-ad78-34a8bfea439f") => Some(("better performance", false)),
        Some("961cc777-2547-4f9d-8174-7d86181b8a7a") => Some(("best power efficiency", false)),
        _ => None,
    };
    let name = name.unwrap_or_else(|| "unnamed power plan".into());
    if personality == Some(1) {
        return (name, Some(true));
    }
    match mode {
        Some((mode, fast)) => (format!("{name}, {mode} mode"), Some(fast)),
        None => (name, personality.map(|_| false)),
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::{fs, path::Path};

    use super::{Power, describe_governor, on_battery};

    pub fn read() -> Power {
        let text = |path: &str| {
            let text = fs::read_to_string(path).ok()?.trim().to_owned();
            (!text.is_empty()).then_some(text)
        };
        let cpu = "/sys/devices/system/cpu/cpu0/cpufreq";
        let (profile, fast) = describe_governor(
            text(&format!("{cpu}/scaling_governor")).as_deref(),
            text(&format!("{cpu}/energy_performance_preference")).as_deref(),
            text("/sys/firmware/acpi/platform_profile").as_deref(),
        );
        Power {
            profile,
            fast,
            on_battery: on_battery(&supplies(Path::new("/sys/class/power_supply"))),
        }
    }

    /// Type, scope and state of every power supply.
    fn supplies(folder: &Path) -> Vec<[String; 4]> {
        let Ok(entries) = fs::read_dir(folder) else {
            return Vec::new();
        };
        entries
            .flatten()
            .map(|entry| {
                ["type", "scope", "online", "status"].map(|file| {
                    let text = fs::read_to_string(entry.path().join(file));
                    text.unwrap_or_default().trim().to_owned()
                })
            })
            .collect()
    }
}

#[cfg(any(target_os = "linux", test))]
fn describe_governor(
    governor: Option<&str>,
    preference: Option<&str>,
    platform: Option<&str>,
) -> (Option<String>, Option<bool>) {
    let parts: Vec<_> = [
        ("governor", governor),
        ("EPP", preference),
        ("platform profile", platform),
    ]
    .iter()
    .filter_map(|(name, value)| Some(format!("{name} {}", (*value)?)))
    .collect();

    // With the newer AMD and Intel drivers "powersave" is the normal governor, and the preference
    // is what decides.
    let cpu = match (governor, preference) {
        (Some("performance"), _) | (Some("powersave"), Some("performance")) => Some(true),
        (Some(_), _) => Some(false),
        (None, _) => None,
    };
    let platform = platform.map(|profile| profile.contains("performance"));
    let fast = match (cpu, platform) {
        (Some(cpu), Some(platform)) => Some(cpu && platform),
        (cpu, platform) => cpu.or(platform),
    };
    ((!parts.is_empty()).then(|| parts.join(", ")), fast)
}

/// Takes `[type, scope, online, status]` of every supply.
#[cfg(any(target_os = "linux", test))]
fn on_battery(supplies: &[[String; 4]]) -> Option<bool> {
    // A wireless mouse has a battery as well, with the scope "Device".
    let own = supplies.iter().filter(|[_, scope, ..]| scope != "Device");
    let (batteries, mains): (Vec<_>, Vec<_>) = own.partition(|[kind, ..]| kind == "Battery");
    if batteries.is_empty() {
        return Some(false);
    }
    if mains.iter().any(|[_, _, online, _]| online == "1") {
        return Some(false);
    }
    if batteries.iter().any(|[.., status]| status == "Discharging") {
        return Some(true);
    }
    (!mains.is_empty()).then_some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEST: Option<&str> = Some("ded574b5-45a0-4f42-8737-46345c09c238");

    #[test]
    fn windows_plans() {
        let plan = |name: &str, kind, mode| describe_plan(Some(name.into()), Some(kind), mode);
        let zero = Some("00000000-0000-0000-0000-000000000000");
        assert_eq!(plan("Balanced", 2, zero), ("Balanced".into(), Some(false)));
        assert_eq!(
            plan("Balanced", 2, BEST),
            ("Balanced, best performance mode".into(), Some(true))
        );
        assert_eq!(plan("Gaming", 1, zero), ("Gaming".into(), Some(true)));
        assert_eq!(describe_plan(None, None, None).1, None);
    }

    #[test]
    fn linux_governors() {
        let fast = |governor, preference, platform| {
            describe_governor(Some(governor), preference, platform).1
        };
        assert_eq!(fast("performance", None, None), Some(true));
        assert_eq!(fast("powersave", Some("performance"), None), Some(true));
        assert_eq!(
            fast("powersave", Some("balance_performance"), None),
            Some(false)
        );
        assert_eq!(fast("schedutil", None, None), Some(false));
        assert_eq!(fast("performance", None, Some("low-power")), Some(false));
        assert_eq!(describe_governor(None, None, None), (None, None));
        assert_eq!(
            describe_governor(Some("powersave"), Some("power"), Some("balanced"))
                .0
                .as_deref(),
            Some("governor powersave, EPP power, platform profile balanced")
        );
    }

    #[test]
    fn linux_batteries() {
        let supply = |fields: [&str; 4]| fields.map(String::from);
        let mouse = supply(["Battery", "Device", "", "Discharging"]);
        let full = supply(["Battery", "", "", "Full"]);
        let draining = supply(["Battery", "System", "", "Discharging"]);
        let plugged = supply(["Mains", "", "1", ""]);
        let unplugged = supply(["Mains", "", "0", ""]);

        assert_eq!(on_battery(&[mouse]), Some(false));
        assert_eq!(on_battery(&[full.clone(), plugged]), Some(false));
        assert_eq!(on_battery(&[draining, unplugged.clone()]), Some(true));
        assert_eq!(on_battery(&[full.clone(), unplugged]), Some(true));
        assert_eq!(on_battery(&[full]), None);
    }
}
