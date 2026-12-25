//! Where Steam is, what it has installed, and whether it is downloading.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use tracing::debug;

use super::{
    background,
    vdf::{Value, Vdf},
};

/// Steam writes to a download several times a second.
const RECENT: Duration = Duration::from_secs(30);
const MAX_FILES_CHECKED: usize = 5_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub id: u32,
    pub name: String,
    /// Some part of it still has to be downloaded or installed.
    pub unfinished: bool,
    /// Steam noted that it is working on it right now.
    busy: bool,
}

/// Steam's own folder. `None` if it is not installed.
pub fn root() -> Option<PathBuf> {
    roots().into_iter().next()
}

/// All installations: on Linux there can be a Flatpak or Snap next to the normal one.
pub fn roots() -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    candidates()
        .into_iter()
        .filter(|path| path.join("steamapps").is_dir() || path.join("config").is_dir())
        // Several of them are usually links to the same folder.
        .filter(|path| seen.insert(path.canonicalize().unwrap_or_else(|_| path.clone())))
        .collect()
}

#[cfg(windows)]
fn candidates() -> Vec<PathBuf> {
    use windows_registry::{CURRENT_USER, LOCAL_MACHINE};
    [
        (CURRENT_USER, r"Software\Valve\Steam", "SteamPath"),
        (
            LOCAL_MACHINE,
            r"SOFTWARE\WOW6432Node\Valve\Steam",
            "InstallPath",
        ),
    ]
    .into_iter()
    .filter_map(|(root, key, value)| root.open(key).ok()?.get_string(value).ok())
    .filter(|path| !path.is_empty())
    // The registry has "c:/program files (x86)/steam".
    .map(|path| PathBuf::from(path.replace('/', "\\")))
    .collect()
}

#[cfg(target_os = "linux")]
fn candidates() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    [
        ".local/share/Steam",
        ".steam/steam",
        ".steam/root",
        ".var/app/com.valvesoftware.Steam/.local/share/Steam",
        ".var/app/com.valvesoftware.Steam/data/Steam",
        "snap/steam/common/.local/share/Steam",
    ]
    .iter()
    .map(|path| home.join(path))
    .collect()
}

/// The `steamapps` folders on all drives.
pub fn libraries() -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    roots()
        .iter()
        .flat_map(|root| libraries_of(root))
        .filter(|path| seen.insert(path.canonicalize().unwrap_or_else(|_| path.clone())))
        .collect()
}

fn libraries_of(root: &Path) -> Vec<PathBuf> {
    let own = root.join("steamapps");
    let text = fs::read_to_string(own.join("libraryfolders.vdf")).unwrap_or_default();
    let mut folders = vec![own];
    for path in parse_libraries(&text) {
        folders.push(Path::new(&path).join("steamapps"));
    }
    folders.retain(|folder| folder.is_dir());
    folders
}

fn parse_libraries(text: &str) -> Vec<String> {
    let file = Vdf::parse(text);
    let Some(folders) = file.map("libraryfolders") else {
        return Vec::new();
    };
    folders
        .iter()
        // Next to the numbered folders there are other settings, such as "contentstatsid".
        .filter(|(key, _)| key.parse::<u32>().is_ok())
        .filter_map(|(_, value)| match value {
            Value::Map(folder) => folder.text("path").map(str::to_owned),
            // Before 2021.
            Value::Text(path) => Some(path.clone()),
        })
        .collect()
}

/// Whether the app is in any library.
pub fn installed(app_id: u32) -> bool {
    let manifest = format!("appmanifest_{app_id}.acf");
    libraries().iter().any(|lib| lib.join(&manifest).is_file())
}

fn parse_manifest(text: &str) -> Option<App> {
    // Bits of `StateFlags`, as named by SteamKit's EAppState.
    const FULLY_INSTALLED: u64 = 4;
    const PAUSED: u64 = 0x200;
    // Running, adding files, preallocating, downloading, staging, committing.
    const BUSY: u64 = 0x100 | 0x4_0000 | 0x8_0000 | 0x10_0000 | 0x20_0000 | 0x40_0000;

    let file = Vdf::parse(text);
    let app = file.map("AppState")?;
    let flags = app.number("StateFlags").unwrap_or(FULLY_INSTALLED);
    let bytes = |key| app.number(key).unwrap_or(0);
    let id = u32::try_from(app.number("appid")?).ok()?;
    Some(App {
        id,
        name: app
            .text("name")
            .map_or_else(|| format!("app {id}"), str::to_owned),
        unfinished: flags != FULLY_INSTALLED
            || bytes("BytesDownloaded") < bytes("BytesToDownload")
            || bytes("BytesStaged") < bytes("BytesToStage"),
        busy: flags & BUSY != 0 && flags & PAUSED == 0,
    })
}

/// The apps that Steam is downloading or installing at this moment. Paused and queued ones do not
/// count.
pub fn downloading() -> Vec<App> {
    let libraries = libraries();
    if libraries.is_empty() || !is_running() {
        return Vec::new();
    }
    libraries
        .iter()
        .flat_map(|library| downloading_in(library, SystemTime::now()))
        .collect()
}

fn downloading_in(library: &Path, now: SystemTime) -> Vec<App> {
    let Ok(entries) = fs::read_dir(library) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("appmanifest_") && name.ends_with(".acf")
        })
        .filter_map(|entry| parse_manifest(&fs::read_to_string(entry.path()).ok()?))
        .filter(|app| {
            if !app.unfinished {
                return false;
            }
            // Steam does not save every change of state, so also look at the files themselves.
            let folder = library.join("downloading").join(app.id.to_string());
            let written = written_since(&folder, now - RECENT);
            debug!(?app, written, "unfinished Steam app");
            app.busy || written
        })
        .collect()
}

fn written_since(folder: &Path, since: SystemTime) -> bool {
    let mut folders = vec![folder.to_owned()];
    let mut checked = 0;
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
            checked += 1;
            if checked > MAX_FILES_CHECKED {
                return false;
            }
            // Ask the file itself: on Windows the folder listing lags behind for open files.
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.is_dir() {
                folders.push(entry.path());
            } else if meta.modified().is_ok_and(|time| time >= since) {
                return true;
            }
        }
    }
    false
}

fn is_running() -> bool {
    background::processes()
        .iter()
        .any(|process| process.name.eq_ignore_ascii_case("steam"))
}

/// The compatibility tool chosen for an app in Steam's settings, or the one for all apps. An empty
/// name means that none was chosen.
#[cfg(any(target_os = "linux", test))]
pub(super) fn compat_tool(config: &str, app_id: u32) -> Option<String> {
    let file = Vdf::parse(config);
    let mapping = ["Software", "Valve", "Steam", "CompatToolMapping"]
        .iter()
        .try_fold(file.map("InstallConfigStore")?, |map, key| map.map(key))?;
    [app_id.to_string().as_str(), "0"]
        .iter()
        .filter_map(|key| mapping.map(key)?.text("name"))
        .find(|name| !name.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIBRARIES: &str = r#"
"libraryfolders"
{
	"contentstatsid"		"-123"
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"apps" { "228980" "1" }
	}
	"1"
	{
		"path"		"D:\\Games"
	}
}"#;

    fn manifest(flags: u32, done: u32, total: u32) -> String {
        format!(
            "\"AppState\"\n{{\n\t\"appid\"\t\t\"4242\"\n\t\"name\"\t\t\"Example Game\"\n\
             \t\"StateFlags\"\t\t\"{flags}\"\n\t\"BytesToDownload\"\t\t\"{total}\"\n\
             \t\"BytesDownloaded\"\t\t\"{done}\"\n}}\n"
        )
    }

    #[test]
    fn libraries_in_the_new_and_the_old_format() {
        assert_eq!(
            parse_libraries(LIBRARIES),
            [r"C:\Program Files (x86)\Steam", r"D:\Games"]
        );
        let old = "\"LibraryFolders\" { \"TimeNextStatsReport\" \"1\" \"1\" \"/mnt/games\" }";
        assert_eq!(parse_libraries(old), ["/mnt/games"]);
        assert!(parse_libraries("").is_empty());
    }

    #[test]
    fn manifest_states() {
        let state = |flags, done, total| {
            let app = parse_manifest(&manifest(flags, done, total)).unwrap();
            (app.unfinished, app.busy)
        };
        assert_eq!(state(4, 10, 10), (false, false));
        assert_eq!(state(1026, 5, 10), (true, false));
        assert_eq!(state(1026 | 0x10_0000, 5, 10), (true, true));
        assert_eq!(state(1026 | 0x10_0000 | 0x200, 5, 10), (true, false));
        assert_eq!(parse_manifest("junk"), None);
    }

    #[test]
    fn a_download_counts_only_while_files_are_written() {
        let folder = tempfile::tempdir().unwrap();
        let library = folder.path();
        let manifest_file = library.join("appmanifest_4242.acf");
        fs::write(&manifest_file, manifest(1026, 5, 10)).unwrap();
        let now = SystemTime::now();
        assert!(downloading_in(library, now).is_empty());

        let data = library.join("downloading/4242/data");
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("pak0"), "x").unwrap();
        assert_eq!(downloading_in(library, now)[0].name, "Example Game");
        assert!(downloading_in(library, now + 2 * RECENT).is_empty());

        fs::write(&manifest_file, manifest(4, 10, 10)).unwrap();
        assert!(downloading_in(library, now).is_empty());
    }

    #[test]
    fn compatibility_tool_of_an_app() {
        let config = r#""InstallConfigStore" { "Software" { "Valve" { "Steam" { "CompatToolMapping" {
            "0" { "name" "proton_experimental" "config" "" "priority" "75" }
            "4242" { "name" "GE-Proton10-25" "config" "" "priority" "250" }
            "7" { "name" "" } } } } } }"#;
        assert_eq!(compat_tool(config, 4242).as_deref(), Some("GE-Proton10-25"));
        assert_eq!(
            compat_tool(config, 7).as_deref(),
            Some("proton_experimental")
        );
        assert_eq!(compat_tool("", 7), None);
    }

    #[test]
    fn looking_for_steam_works_without_it() {
        let _ = (root(), libraries(), downloading());
        assert!(!installed(u32::MAX));
    }
}
