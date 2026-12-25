//! HTML to PDF through whatever Chromium-based browser is installed.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tracing::{debug, info, warn};

const TIMEOUT: Duration = Duration::from_secs(60);
const BY_HAND: &str = "Open the report and use your browser's Print → Save as PDF";

/// The browser that `html_to_pdf` tries first.
pub fn find_browser() -> Option<PathBuf> {
    browsers().into_iter().next()
}

#[cfg(windows)]
fn browsers() -> Vec<PathBuf> {
    let mut found = Vec::new();
    for exe in ["msedge.exe", "chrome.exe", "brave.exe", "vivaldi.exe"] {
        let key = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
        for root in [
            windows_registry::CURRENT_USER,
            windows_registry::LOCAL_MACHINE,
        ] {
            if let Ok(path) = root.open(&key).and_then(|k| k.get_string("")) {
                found.push(PathBuf::from(path.trim_matches('"')));
            }
        }
    }
    for exe in [
        r"Microsoft\Edge\Application\msedge.exe",
        r"Google\Chrome\Application\chrome.exe",
        r"BraveSoftware\Brave-Browser\Application\brave.exe",
        r"Vivaldi\Application\vivaldi.exe",
        r"Chromium\Application\chrome.exe",
    ] {
        for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(dir) = std::env::var_os(var) {
                found.push(Path::new(&dir).join(exe));
            }
        }
    }
    existing(found)
}

#[cfg(not(windows))]
fn browsers() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    dirs.extend(["/usr/bin", "/usr/local/bin", "/snap/bin"].map(PathBuf::from));
    let mut found = Vec::new();
    for name in [
        "google-chrome-stable",
        "google-chrome",
        "chromium",
        "chromium-browser",
        "brave",
        "brave-browser",
        "microsoft-edge-stable",
        "microsoft-edge",
        "vivaldi-stable",
        "vivaldi",
    ] {
        found.extend(dirs.iter().map(|d| d.join(name)));
    }
    let mut flatpaks = vec![PathBuf::from(FLATPAK_BIN)];
    if let Some(home) = std::env::var_os("HOME") {
        flatpaks.push(Path::new(&home).join(".local/share/flatpak/exports/bin"));
    }
    for id in [
        "org.chromium.Chromium",
        "com.google.Chrome",
        "com.brave.Browser",
        "com.microsoft.Edge",
        "com.vivaldi.Vivaldi",
    ] {
        found.extend(flatpaks.iter().map(|d| d.join(id)));
    }
    existing(found)
}

#[cfg(not(windows))]
const FLATPAK_BIN: &str = "/var/lib/flatpak/exports/bin";

/// Only files that exist, each once, in order.
fn existing(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in paths {
        if p.is_file() && !out.contains(&p) {
            out.push(p);
        }
    }
    debug!(browsers = ?out, "browsers that can make a PDF");
    out
}

/// Prints an HTML file to PDF with an installed browser (Edge, Chrome, Chromium...), without a window.
pub fn html_to_pdf(html: &Path, pdf: &Path) -> Result<()> {
    let page = std::fs::read(html).with_context(|| format!("Could not read {}", html.display()))?;
    let browsers = browsers();
    if browsers.is_empty() {
        warn!("no Chromium-based browser found for the PDF");
        bail!(
            "No browser was found that can make the PDF (Edge, Chrome, Chromium, Brave or Vivaldi). {BY_HAND}."
        );
    }
    let deadline = Instant::now() + TIMEOUT;
    let mut failure = None;
    for browser in &browsers {
        match print(browser, &page, deadline) {
            Ok(bytes) => {
                std::fs::write(pdf, &bytes).with_context(|| {
                    format!(
                        "Could not save {}. If the file is open in another program, close it and try again",
                        pdf.display()
                    )
                })?;
                info!(browser = %browser.display(), pdf = %pdf.display(), bytes = bytes.len(), "PDF saved");
                return Ok(());
            }
            Err(e) => {
                warn!(browser = %browser.display(), error = format!("{e:#}"), "PDF failed");
                failure = Some(e);
            }
        }
        if Instant::now() >= deadline {
            break;
        }
    }
    let e = failure.unwrap_or_else(|| anyhow::anyhow!("no browser was tried"));
    Err(e.context(format!("The PDF could not be made. {BY_HAND}")))
}

/// Everything happens in a private folder: the page, the PDF and a throwaway browser profile, so
/// the browser neither touches nor waits for the one the user has open.
fn print(browser: &Path, page: &[u8], deadline: Instant) -> Result<Vec<u8>> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("testing-bench-pdf-");
    let dir = match sandbox_home(browser) {
        Some(home) => builder.tempdir_in(home),
        None => builder.tempdir(),
    }
    .context("Could not create a temporary folder")?;
    let result = print_in(browser, page, dir.path(), deadline);
    remove(dir);
    result
}

fn print_in(browser: &Path, page: &[u8], dir: &Path, deadline: Instant) -> Result<Vec<u8>> {
    let (html, pdf, log) = (
        dir.join("report.html"),
        dir.join("report.pdf"),
        dir.join("browser.log"),
    );
    std::fs::write(&html, page)?;
    let mut command = command(browser, dir);
    let mut print_to = OsString::from("--print-to-pdf=");
    print_to.push(&pdf);
    let mut profile = OsString::from("--user-data-dir=");
    profile.push(dir.join("profile"));
    command
        .args(["--headless=new", "--no-pdf-header-footer"])
        .arg(print_to)
        .arg(profile)
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--disable-sync",
            "--disable-background-networking",
            "--disable-component-update",
            // Edge may otherwise restart itself, and then its exit says nothing.
            "--edge-skip-compat-layer-relaunch",
        ])
        .arg(file_url(&html))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log)?);
    debug!(?command, "starting the browser for a PDF");
    let started = Instant::now();
    let mut child = command
        .spawn()
        .with_context(|| format!("Could not start {}", browser.display()))?;

    let mut exited: Option<Instant> = None;
    let finished = loop {
        if exited.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    debug!(%status, seconds = started.elapsed().as_secs_f64(), "browser exited");
                    exited = Some(Instant::now());
                }
                Ok(None) => {}
                Err(e) => {
                    let _ = child.kill();
                    return Err(e).context("Lost track of the browser");
                }
            }
        }
        // The process that was started may hand over to another one, so give the file a moment.
        if let Some(at) = exited {
            if let Some(bytes) = complete_pdf(&pdf) {
                break Some(bytes);
            }
            if at.elapsed() > Duration::from_secs(5) {
                break None;
            }
        }
        if Instant::now() >= deadline {
            break complete_pdf(&pdf);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if exited.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    if let Some(bytes) = finished {
        return Ok(bytes);
    }
    let said = std::fs::read(&log).unwrap_or_default();
    let said = String::from_utf8_lossy(&said);
    warn!(browser = %browser.display(), output = %tail(&said, 2000), "browser made no PDF");
    if exited.is_none() {
        bail!(
            "{} did not finish within {} seconds",
            browser.display(),
            TIMEOUT.as_secs()
        );
    }
    bail!("{} closed without making a PDF", browser.display())
}

/// The file's contents once it is a whole PDF: right start, and an end marker near the end.
fn complete_pdf(path: &Path) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path).ok()?;
    let end = &bytes[bytes.len().saturating_sub(1024)..];
    (bytes.starts_with(b"%PDF") && end.windows(5).any(|w| w == b"%%EOF")).then_some(bytes)
}

fn tail(s: &str, max: usize) -> &str {
    let from = s.len().saturating_sub(max);
    let from = (from..=s.len())
        .find(|i| s.is_char_boundary(*i))
        .unwrap_or(s.len());
    s[from..].trim()
}

/// The browser's helper processes can hold files for a moment after it has exited.
fn remove(dir: tempfile::TempDir) {
    let path = dir.keep();
    let mut last = None;
    for _ in 0..30 {
        match std::fs::remove_dir_all(&path) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    warn!(folder = %path.display(), error = ?last, "could not remove the temporary folder");
}

#[cfg(windows)]
fn command(browser: &Path, _dir: &Path) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut c = Command::new(browser);
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

/// Flatpak apps see no files of ours unless told, which their start scripts cannot do.
#[cfg(not(windows))]
fn command(browser: &Path, dir: &Path) -> Command {
    let id = browser.file_name().filter(|_| {
        browser
            .parent()
            .is_some_and(|p| p.ends_with("flatpak/exports/bin"))
    });
    let Some(id) = id else {
        return Command::new(browser);
    };
    let mut access = OsString::from("--filesystem=");
    access.push(dir);
    let mut c = Command::new("flatpak");
    c.arg("run").arg(access).arg(id);
    c
}

#[cfg(windows)]
fn sandbox_home(_browser: &Path) -> Option<PathBuf> {
    None
}

/// The Chromium snap has its own /tmp, so it can only share files through its own folder.
/// On Ubuntu, /usr/bin/chromium-browser starts the snap too.
#[cfg(not(windows))]
fn sandbox_home(browser: &Path) -> Option<PathBuf> {
    let name = browser.file_name()?.to_str()?;
    if !name.starts_with("chromium") || !Path::new("/snap/bin/chromium").exists() {
        return None;
    }
    let dir = Path::new(&std::env::var_os("HOME")?).join("snap/chromium/common");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// file:///C:/a%20b.html
fn file_url(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    };
    let mut url = String::from("file://");
    if !text.starts_with('/') {
        url.push('/');
    }
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"/:-_.~".contains(&b) {
            url.push(char::from(b));
        } else {
            url.push_str(&format!("%{b:02X}"));
        }
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_urls_survive_odd_folder_names() {
        assert_eq!(
            file_url(Path::new("/a b/é#1.html")),
            "file:///a%20b/%C3%A9%231.html"
        );
        #[cfg(windows)]
        assert_eq!(
            file_url(Path::new(r"C:\a b\r.html")),
            "file:///C:/a%20b/r.html"
        );
    }

    #[test]
    fn half_written_files_do_not_count() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.pdf");
        assert!(complete_pdf(&p).is_none());
        std::fs::write(&p, "").unwrap();
        assert!(complete_pdf(&p).is_none());
        std::fs::write(&p, "%PDF-1.4 half").unwrap();
        assert!(complete_pdf(&p).is_none());
        std::fs::write(&p, "%PDF-1.4 whole\n%%EOF\n").unwrap();
        assert!(complete_pdf(&p).is_some());
    }

    #[test]
    fn log_tail_cuts_between_characters() {
        assert_eq!(tail("éé", 3), "é");
        assert_eq!(tail("abc", 10), "abc");
    }

    #[test]
    fn a_missing_report_is_explained() {
        let e = html_to_pdf(Path::new("no-such.html"), Path::new("out.pdf")).unwrap_err();
        assert!(e.to_string().contains("no-such.html"));
    }

    /// Runs the real browser where there is one. CI's Linux machines may forbid its sandbox, so
    /// only Windows insists on success.
    #[test]
    fn an_installed_browser_makes_a_pdf() {
        if find_browser().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (html, pdf) = (dir.path().join("in #1.html"), dir.path().join("out é.pdf"));
        std::fs::write(&html, crate::page::page("Test", "<p>Hello</p>")).unwrap();
        match html_to_pdf(&html, &pdf) {
            Ok(()) => assert!(complete_pdf(&pdf).is_some()),
            Err(e) if cfg!(windows) => panic!("{e:#}"),
            Err(e) => eprintln!("skipped: {e:#}"),
        }
    }
}
