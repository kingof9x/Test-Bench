//! Which Proton or Wine a program runs on, and which DXVK and VKD3D-Proton come with it.

use std::{cmp::Ordering, fs, path::Path};

#[cfg(target_os = "linux")]
pub(super) use linux::detect;
#[cfg(target_os = "linux")]
pub(crate) use linux::{proton_folder, wine_program};

/// From the `version` file in a Proton folder: "1729698873 GE-Proton9-20".
fn proton_version(text: &str) -> Option<String> {
    let name = text.split_whitespace().last()?;
    Some(if name.to_lowercase().contains("proton") {
        name.to_owned()
    } else {
        format!("Proton {name}")
    })
}

/// Something like "v2.4.1" or "2.14-12-g1a2b3c4".
fn is_version(text: &str) -> bool {
    let digits = text.strip_prefix('v').unwrap_or(text);
    digits.starts_with(|c: char| c.is_ascii_digit())
        && digits.contains('.')
        && !digits.ends_with('.')
        && digits
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_'))
}

/// From the `version` files Proton keeps next to its libraries: "<commit> dxvk (v2.4.1-3-g1a2b3c4)".
fn library_version(text: &str) -> Option<String> {
    text.split_whitespace()
        .map(|word| word.trim_matches(['(', ')']))
        .find(|word| is_version(word))
        .map(str::to_owned)
}

/// Looks for the version among the texts inside a DLL. `marker` must be in it as well, because
/// Wine has DLLs of its own by the same names.
fn embedded_version(dll: &[u8], marker: &str) -> Option<String> {
    let mut version = None;
    let mut is_ours = false;
    for text in dll.split(|&byte| byte == 0) {
        is_ours |= contains(text, marker.as_bytes());
        // Requiring the "v" and a dot keeps other numbers out.
        if version.is_none()
            && (4..64).contains(&text.len())
            && text[0] == b'v'
            && let Ok(text) = std::str::from_utf8(text)
            && is_version(text)
        {
            version = Some(text.to_owned());
        }
    }
    is_ours.then(|| version.unwrap_or_else(|| "installed, version unknown".into()))
}

fn contains(text: &[u8], marker: &[u8]) -> bool {
    text.len() >= marker.len() && text.windows(marker.len()).any(|part| part == marker)
}

/// `(DXVK, VKD3D-Proton)` of a Proton folder.
fn bundled_libraries(proton: &Path) -> (Option<String>, Option<String>) {
    let find = |library: &str, marker: &str, dlls: &[&str]| {
        let folders: Vec<_> = ["files", "dist"]
            .iter()
            .flat_map(|base| ["lib/wine", "lib64/wine"].map(|lib| proton.join(base).join(lib)))
            .map(|folder| folder.join(library))
            .collect();
        let from_file = folders
            .iter()
            .find_map(|folder| library_version(&fs::read_to_string(folder.join("version")).ok()?));
        from_file.or_else(|| {
            folders
                .iter()
                .flat_map(|folder| [folder.join("x86_64-windows"), folder.clone()])
                .flat_map(|folder| dlls.iter().map(move |dll| folder.join(dll)))
                .find_map(|dll| dll_version(&dll, marker))
        })
    };
    (
        find("dxvk", "DXVK", &["d3d11.dll", "dxgi.dll"]),
        find(
            "vkd3d-proton",
            "vkd3d-proton",
            &["d3d12core.dll", "d3d12.dll"],
        ),
    )
}

/// `(DXVK, VKD3D-Proton)` that were installed into a Wine prefix.
fn prefix_libraries(prefix: &Path) -> (Option<String>, Option<String>) {
    let system = prefix.join("drive_c/windows/system32");
    let find = |marker: &str, dlls: &[&str]| {
        dlls.iter()
            .find_map(|dll| dll_version(&system.join(dll), marker))
    };
    (
        find("DXVK", &["d3d11.dll", "dxgi.dll", "d3d9.dll"]),
        find("vkd3d-proton", &["d3d12core.dll", "d3d12.dll"]),
    )
}

/// Remembers the answer for as long as the file does not change, because the DLLs are large.
fn dll_version(path: &Path, marker: &str) -> Option<String> {
    use std::{
        collections::HashMap, path::PathBuf, sync::Mutex, sync::PoisonError, time::SystemTime,
    };
    type Known = HashMap<PathBuf, (SystemTime, u64, Option<String>)>;
    static KNOWN: Mutex<Option<Known>> = Mutex::new(None);

    let meta = path.metadata().ok()?;
    let modified = meta.modified().ok()?;
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    let known = known.get_or_insert_default();
    if let Some((time, len, version)) = known.get(path)
        && (*time, *len) == (modified, meta.len())
    {
        return version.clone();
    }
    let version = embedded_version(&fs::read(path).ok()?, marker);
    known.insert(path.to_owned(), (modified, meta.len(), version.clone()));
    version
}

/// Whether a folder such as "Proton 9.0 (Beta)" holds the tool that Steam's settings call
/// "proton_9". Older ones run the numbers together: "proton_63" is Proton 6.3.
fn is_steam_proton(folder: &str, tool: &str) -> bool {
    let folder = folder.to_lowercase();
    let Some(wanted) = tool.strip_prefix("proton_") else {
        return false;
    };
    let words: Vec<_> = folder
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        .filter(|word| !word.is_empty())
        .collect();
    let [first, version, ..] = words[..] else {
        return false;
    };
    first == "proton"
        && (version == wanted
            || version.replace('.', "") == wanted
            || version.strip_suffix(".0") == Some(wanted))
}

/// Compares names by the numbers in them, so that GE-Proton10-2 comes after GE-Proton9-20.
fn by_version(a: &str, b: &str) -> Ordering {
    fn numbers(text: &str) -> Vec<u64> {
        text.split(|c: char| !c.is_ascii_digit())
            .filter_map(|part| part.parse().ok())
            .collect()
    }
    numbers(a).cmp(&numbers(b)).then_with(|| a.cmp(b))
}

/// The name a `compatibilitytool.vdf` gives its tool, which may differ from the folder's.
fn tool_name(text: &str) -> Option<String> {
    let file = super::vdf::Vdf::parse(text);
    let tools = file.map("compatibilitytools")?.map("compat_tools")?;
    tools.iter().next().map(|(name, _)| name.to_owned())
}

/// Whether a command line starts Wine or Proton itself, in which case we cannot tell which one.
fn mentions_wine(line: &str) -> bool {
    line.split_whitespace().any(|word| {
        let word = word.trim_matches(['"', '\'']).to_lowercase();
        let name = word.rsplit('/').next().unwrap_or_default();
        name.ends_with(".exe")
            || [
                "wine",
                "wine64",
                "proton",
                "umu-run",
                "steam",
                "protontricks-launch",
            ]
            .contains(&name)
    })
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        env, fs,
        path::{Path, PathBuf},
    };

    use tb_core::{LaunchSpec, Variant};
    use tracing::debug;

    use super::{
        bundled_libraries, by_version, is_steam_proton, mentions_wine, prefix_libraries,
        proton_version, tool_name,
    };
    use crate::env::{Runtime, steam, tool};

    pub fn detect(variant: &Variant) -> Runtime {
        let runtime = match &variant.launch {
            LaunchSpec::Umu { .. } => match proton_folder(variant) {
                Some(folder) => proton(&folder),
                // umu-run downloads it on the first launch.
                None => Runtime {
                    name: Some(match wanted_proton(variant) {
                        Some(name) => format!("{name} (not installed yet)"),
                        None => "UMU-Proton (not installed yet)".into(),
                    }),
                    ..Runtime::default()
                },
            },
            LaunchSpec::Wine { prefix, .. } => {
                let program = wine_program(variant);
                let version = tool::output(&program, &["--version"]);
                let prefix = prefix
                    .clone()
                    .or_else(|| setting(variant, "WINEPREFIX"))
                    .map(|path| expand_home(&path))
                    .or_else(|| Some(home()?.join(".wine")));
                let (dxvk, vkd3d) = prefix.map(|p| prefix_libraries(&p)).unwrap_or_default();
                Runtime {
                    name: version.map(|text| text.trim().to_owned()),
                    dxvk,
                    vkd3d,
                }
            }
            LaunchSpec::Steam { app_id, .. } => steam_app(*app_id),
            LaunchSpec::Exe { path, .. } if mentions_wine(path) => Runtime::default(),
            LaunchSpec::Command { line, .. } if mentions_wine(line) => Runtime::default(),
            LaunchSpec::Attach { process_name } if mentions_wine(process_name) => {
                Runtime::default()
            }
            _ => Runtime::native(),
        };
        let wined3d = setting(variant, "PROTON_USE_WINED3D").is_some_and(|v| v != "0");
        debug!(?runtime, wined3d, "detected the runtime");
        Runtime {
            dxvk: runtime.dxvk.filter(|_| !wined3d),
            ..runtime
        }
    }

    /// Path or name of the `wine` that a Wine variant uses.
    pub fn wine_program(variant: &Variant) -> String {
        let chosen = match &variant.launch {
            LaunchSpec::Wine { wine_bin, .. } => wine_bin.clone(),
            _ => None,
        };
        chosen.map_or_else(
            || "wine".into(),
            |path| expand_home(&path).to_string_lossy().into_owned(),
        )
    }

    fn setting(variant: &Variant, name: &str) -> Option<String> {
        let own = variant.env.get(name).cloned();
        own.or_else(|| env::var(name).ok())
            .filter(|v| !v.is_empty())
    }

    fn home() -> Option<PathBuf> {
        env::var_os("HOME").map(PathBuf::from)
    }

    fn expand_home(path: &str) -> PathBuf {
        match (path.strip_prefix("~/"), home()) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => PathBuf::from(path),
        }
    }

    fn wanted_proton(variant: &Variant) -> Option<String> {
        let chosen = match &variant.launch {
            LaunchSpec::Umu { proton_path, .. } => proton_path.clone(),
            _ => None,
        };
        chosen
            .filter(|path| !path.is_empty())
            .or_else(|| setting(variant, "PROTONPATH"))
    }

    /// The Proton folder a umu-run variant uses, if it is installed.
    pub fn proton_folder(variant: &Variant) -> Option<PathBuf> {
        let wanted = wanted_proton(variant);
        let wanted = wanted.as_deref().unwrap_or("UMU-Latest");
        if wanted.contains('/') {
            return Some(expand_home(wanted)).filter(|path| path.is_dir());
        }
        let tools = custom_tools();
        let named = |path: &PathBuf| path.file_name().is_some_and(|name| name == wanted);
        if let Some(folder) = tools.iter().find(|path| named(path)) {
            return Some(folder.clone());
        }
        // These stand for the newest version.
        let prefix = match wanted {
            "GE-Proton" | "GE-Latest" => "GE-Proton",
            "UMU-Latest" | "UMU-Proton" => "UMU-Proton",
            _ => return None,
        };
        let name = |path: &Path| {
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        };
        tools
            .into_iter()
            .filter(|path| name(path).starts_with(prefix))
            .max_by(|a, b| by_version(&name(a), &name(b)))
    }

    /// Proton versions that did not come from Steam itself.
    fn custom_tools() -> Vec<PathBuf> {
        let mut folders: Vec<_> = steam::roots()
            .iter()
            .map(|root| root.join("compatibilitytools.d"))
            .collect();
        if let Some(home) = home() {
            folders.push(home.join(".local/share/Steam/compatibilitytools.d"));
            folders.push(home.join(".local/share/umu/compatibilitytools"));
        }
        folders.push("/usr/share/steam/compatibilitytools.d".into());
        subfolders(&folders)
    }

    fn subfolders(folders: &[PathBuf]) -> Vec<PathBuf> {
        folders
            .iter()
            .filter_map(|folder| fs::read_dir(folder).ok())
            .flat_map(|entries| entries.flatten())
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect()
    }

    fn proton(folder: &Path) -> Runtime {
        let version = fs::read_to_string(folder.join("version")).ok();
        let (dxvk, vkd3d) = bundled_libraries(folder);
        Runtime {
            name: version
                .and_then(|text| proton_version(&text))
                .or_else(|| Some(folder.file_name()?.to_string_lossy().into_owned())),
            dxvk,
            vkd3d,
        }
    }

    fn steam_app(app_id: u32) -> Runtime {
        let chosen = steam::roots().iter().find_map(|root| {
            let config = fs::read_to_string(root.join("config/config.vdf")).ok()?;
            steam::compat_tool(&config, app_id)
        });
        let folder = match &chosen {
            Some(name) => tool_folder(name),
            // Steam picks Proton by itself for games without a Linux version. The game's prefix
            // then says which one was used last.
            None => last_used(app_id),
        };
        match (folder, chosen) {
            (Some(folder), _) => proton(&folder),
            (None, Some(name)) => Runtime {
                name: Some(name),
                ..Runtime::default()
            },
            (None, None) if steam::installed(app_id) => Runtime::native(),
            (None, None) => Runtime::default(),
        }
    }

    fn tool_folder(name: &str) -> Option<PathBuf> {
        let is = |path: &Path| {
            path.file_name().is_some_and(|folder| folder == name)
                || fs::read_to_string(path.join("compatibilitytool.vdf"))
                    .is_ok_and(|text| tool_name(&text).as_deref() == Some(name))
        };
        custom_tools()
            .into_iter()
            .find(|path| is(path))
            .or_else(|| {
                let common: Vec<_> = steam::libraries()
                    .iter()
                    .map(|l| l.join("common"))
                    .collect();
                subfolders(&common).into_iter().find(|path| {
                    let folder = path.file_name().unwrap_or_default().to_string_lossy();
                    is_steam_proton(&folder, name)
                })
            })
    }

    /// The prefix's `config_info` lists paths inside the Proton folder.
    fn last_used(app_id: u32) -> Option<PathBuf> {
        steam::libraries().iter().find_map(|library| {
            let prefix = library.join("compatdata").join(app_id.to_string());
            let info = fs::read_to_string(prefix.join("config_info")).ok()?;
            info.lines()
                .filter(|line| line.starts_with('/'))
                .flat_map(|line| Path::new(line).ancestors())
                .find(|path| path.join("proton").is_file())
                .map(Path::to_owned)
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn umu_with_a_folder() {
            let folder = tempfile::tempdir().unwrap();
            fs::write(folder.path().join("version"), "1 GE-Proton10-25\n").unwrap();
            let dxvk = folder.path().join("files/lib/wine/dxvk");
            fs::create_dir_all(&dxvk).unwrap();
            fs::write(dxvk.join("version"), " 1a2b dxvk (v2.7.1)\n").unwrap();
            let variant = |path: String| {
                Variant::new(
                    "v",
                    LaunchSpec::Umu {
                        exe: "game.exe".into(),
                        args: vec![],
                        proton_path: Some(path),
                        prefix: None,
                        game_id: None,
                    },
                )
            };
            let mut good = variant(folder.path().to_string_lossy().into_owned());
            let runtime = detect(&good);
            assert_eq!(runtime.name.as_deref(), Some("GE-Proton10-25"));
            assert_eq!(runtime.dxvk.as_deref(), Some("v2.7.1"));

            good.env.insert("PROTON_USE_WINED3D".into(), "1".into());
            assert_eq!(detect(&good).dxvk, None);

            let missing = detect(&variant("/no/such/proton".into()));
            assert!(missing.name.unwrap().contains("not installed"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_from_protons_own_files() {
        assert_eq!(
            proton_version("1729698873 GE-Proton9-20\n").as_deref(),
            Some("GE-Proton9-20")
        );
        assert_eq!(
            proton_version("1761600000 experimental-10.0-20251028").as_deref(),
            Some("Proton experimental-10.0-20251028")
        );
        assert_eq!(proton_version(""), None);
        assert_eq!(
            library_version(" 4f1c2d3e5a6b dxvk (v2.4.1-12-g1a2b3c4)\n").as_deref(),
            Some("v2.4.1-12-g1a2b3c4")
        );
        assert_eq!(library_version("no version here"), None);
    }

    #[test]
    fn version_inside_a_dll() {
        let dll = b"MZ\x90\0\0junk\0v2.7.1\0info: Game: \0DXVK: \0v9\0";
        assert_eq!(embedded_version(dll, "DXVK").as_deref(), Some("v2.7.1"));
        assert_eq!(
            embedded_version(b"\0v1.0\0Wine builtin DLL\0", "DXVK"),
            None
        );
        assert_eq!(
            embedded_version(b"\0using vkd3d-proton\0", "vkd3d-proton").as_deref(),
            Some("installed, version unknown")
        );
    }

    #[test]
    fn libraries_of_a_proton_folder_and_a_prefix() {
        let folder = tempfile::tempdir().unwrap();
        let wine = folder.path().join("files/lib/wine");
        fs::create_dir_all(wine.join("dxvk/x86_64-windows")).unwrap();
        fs::create_dir_all(wine.join("vkd3d-proton")).unwrap();
        fs::write(
            wine.join("dxvk/x86_64-windows/d3d11.dll"),
            b"\0DXVK: \0v2.6\0",
        )
        .unwrap();
        fs::write(
            wine.join("vkd3d-proton/version"),
            "1a2b vkd3d-proton (v2.14.1)",
        )
        .unwrap();
        assert_eq!(
            bundled_libraries(folder.path()),
            (Some("v2.6".into()), Some("v2.14.1".into()))
        );
        assert_eq!(prefix_libraries(folder.path()), (None, None));
    }

    #[test]
    fn steams_names_for_proton_folders() {
        for (folder, tool) in [
            ("Proton 9.0 (Beta)", "proton_9"),
            ("Proton 10.0", "proton_10"),
            ("Proton 6.3", "proton_63"),
            ("Proton 5.13", "proton_513"),
            ("Proton - Experimental", "proton_experimental"),
            ("Proton Hotfix", "proton_hotfix"),
        ] {
            assert!(is_steam_proton(folder, tool), "{folder}");
        }
        assert!(!is_steam_proton("Proton 9.0", "proton_10"));
        assert!(!is_steam_proton("Proton EasyAntiCheat Runtime", "proton_9"));
        assert!(!is_steam_proton("SteamLinuxRuntime_sniper", "proton_9"));
    }

    #[test]
    fn newest_version_is_by_number() {
        let mut names = ["GE-Proton9-20", "GE-Proton10-2", "GE-Proton10-10"];
        names.sort_by(|a, b| by_version(a, b));
        assert_eq!(names, ["GE-Proton9-20", "GE-Proton10-2", "GE-Proton10-10"]);
    }

    #[test]
    fn small_helpers() {
        let text =
            r#""compatibilitytools" { "compat_tools" { "My-Proton" { "install_path" "." } } }"#;
        assert_eq!(tool_name(text).as_deref(), Some("My-Proton"));
        assert!(mentions_wine("env A=1 /usr/bin/wine game"));
        assert!(mentions_wine("'Game.exe'"));
        assert!(!mentions_wine("make -j8 winery"));
    }
}
