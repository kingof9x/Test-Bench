//! What the screens need from the rest of the system. Apart from `start` every call may be slow,
//! so the app only makes them on worker threads.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use tb_collect::{checks::Check, platform::PlatformInfo};
use tb_core::{EnvSnapshot, HwFingerprint, Id, LaunchSpec, RunData, Session, Variant, Workload};
use tb_runner::session::SessionRequest;
use tb_store::{SessionEntry, Store, files};

use crate::runner::{self, LiveHandle, Wake};
use crate::text;

/// The computer the app is running on.
#[derive(Debug, Clone, Default)]
pub struct Machine {
    pub name: String,
    pub platform: String,
    pub logical_cpus: Option<usize>,
    /// None until the first session has been recorded here.
    pub fingerprint: Option<HwFingerprint>,
}

pub enum FileDialog {
    Open {
        title: &'static str,
        filter: Option<(&'static str, &'static [&'static str])>,
    },
    Folder {
        title: &'static str,
    },
    Save {
        title: &'static str,
        name: String,
        extension: &'static str,
    },
}

pub trait Backend: Send + Sync + 'static {
    fn machine(&self) -> Result<Machine>;
    /// Whether this kind of variant can be started on this system.
    fn can_run(&self, launch: &LaunchSpec) -> bool {
        text::runs_here(launch)
    }
    fn workloads(&self) -> Result<Vec<Workload>>;
    fn save_workload(&self, workload: &Workload) -> Result<()>;
    fn delete_workload(&self, id: &str) -> Result<()>;
    fn sessions(&self) -> Result<Vec<SessionEntry>>;
    fn session_data(&self, id: &str) -> Result<Vec<RunData>>;
    fn delete_session(&self, id: &str) -> Result<()>;
    fn preflight(&self, workload: &Workload, variants: &[Variant]) -> Result<Vec<Check>>;
    /// `wake` is called whenever the handle has something new.
    fn start(&self, request: &SessionRequest, wake: Wake) -> Result<LiveHandle>;
    fn export_bundle(&self, sessions: &[Id], file: &Path) -> Result<()>;
    fn import_bundle(&self, file: &Path) -> Result<Vec<Session>>;
    /// Returns None when the user cancels.
    fn choose_file(&self, dialog: FileDialog) -> Option<PathBuf>;
    /// Opens a file or folder with the program the system uses for it.
    fn open_path(&self, path: &Path) -> Result<()>;
    fn log_dir(&self) -> Result<PathBuf>;
    /// Where "Open report" puts its pages.
    fn report_dir(&self) -> Result<PathBuf>;
    fn write_diagnostics(&self, file: &Path) -> Result<()>;
}

/// The real thing: the shared database, and the `testing-bench` program next to this one.
pub struct StoreBackend {
    db: PathBuf,
}

impl StoreBackend {
    pub fn new() -> Result<Self> {
        let db = files::default_db().map_err(|e| anyhow!(e))?;
        tracing::info!(db = %db.display(), "using the library");
        let backend = Self::at(db);
        let store = backend.store()?;
        match store.close_stale_sessions() {
            Ok(0) => {}
            Ok(count) => tracing::warn!(count, "sessions were cut off by a crash or shutdown"),
            Err(error) => tracing::warn!(%error, "could not look for cut-off sessions"),
        }
        Ok(backend)
    }

    /// Uses another library than the shared one.
    pub fn at(db: PathBuf) -> Self {
        Self { db }
    }

    /// A connection per call: the calls come from several threads, and the CLI writes to the same
    /// file during a session.
    fn store(&self) -> Result<Store> {
        Store::open(&self.db)
            .map_err(|e| anyhow!(e))
            .with_context(|| format!("The library file {} could not be opened", self.db.display()))
    }
}

impl Backend for StoreBackend {
    fn machine(&self) -> Result<Machine> {
        let info = PlatformInfo::detect();
        Ok(Machine {
            name: info.hostname.unwrap_or_else(|| "this machine".into()),
            platform: info
                .os
                .unwrap_or_else(|| tb_core::Os::current().label().into()),
            logical_cpus: info.logical_cpus,
            fingerprint: Some(info.fingerprint).filter(|f| !f.hash.is_empty()),
        })
    }

    fn workloads(&self) -> Result<Vec<Workload>> {
        self.store()?.workloads().map_err(|e| anyhow!(e))
    }

    fn save_workload(&self, workload: &Workload) -> Result<()> {
        tracing::info!(
            id = workload.id,
            variants = workload.variants.len(),
            "saving workload"
        );
        self.store()?
            .save_workload(workload)
            .map_err(|e| anyhow!(e))
    }

    fn delete_workload(&self, id: &str) -> Result<()> {
        tracing::info!(id, "deleting workload");
        self.store()?.delete_workload(id).map_err(|e| anyhow!(e))
    }

    fn sessions(&self) -> Result<Vec<SessionEntry>> {
        self.store()?.sessions().map_err(|e| anyhow!(e))
    }

    fn session_data(&self, id: &str) -> Result<Vec<RunData>> {
        self.store()?.session_data(id).map_err(|e| anyhow!(e))
    }

    fn delete_session(&self, id: &str) -> Result<()> {
        tracing::info!(id, "deleting session");
        self.store()?.delete_session(id).map_err(|e| anyhow!(e))
    }

    fn preflight(&self, workload: &Workload, variants: &[Variant]) -> Result<Vec<Check>> {
        let store = self.store()?;
        let previous: Vec<EnvSnapshot> = variants
            .iter()
            .filter_map(|v| store.latest_env(&v.id).ok().flatten())
            .collect();
        let variants: Vec<&Variant> = variants.iter().collect();
        Ok(tb_collect::preflight::preflight(
            workload, &variants, &previous,
        ))
    }

    fn start(&self, request: &SessionRequest, wake: Wake) -> Result<LiveHandle> {
        runner::spawn(request, &runner::find_cli()?, self.log_dir().ok(), wake)
    }

    fn export_bundle(&self, sessions: &[Id], file: &Path) -> Result<()> {
        tb_store::bundle::export(&self.store()?, sessions, file).map_err(|e| anyhow!(e))
    }

    fn import_bundle(&self, file: &Path) -> Result<Vec<Session>> {
        tb_store::bundle::import(&self.store()?, file).map_err(|e| anyhow!(e))
    }

    fn choose_file(&self, dialog: FileDialog) -> Option<PathBuf> {
        let base = rfd::FileDialog::new();
        match dialog {
            FileDialog::Open { title, filter } => {
                let mut d = base.set_title(title);
                if let Some((name, extensions)) = filter {
                    d = d.add_filter(name, extensions);
                }
                d.pick_file()
            }
            FileDialog::Folder { title } => base.set_title(title).pick_folder(),
            FileDialog::Save {
                title,
                name,
                extension,
            } => base
                .set_title(title)
                .set_file_name(name)
                .add_filter(extension.to_uppercase(), &[extension])
                .save_file()
                .map(|path| match path.extension() {
                    Some(_) => path,
                    None => path.with_extension(extension),
                }),
        }
    }

    fn open_path(&self, path: &Path) -> Result<()> {
        open_with_system(path)
    }

    fn log_dir(&self) -> Result<PathBuf> {
        files::log_dir().map_err(|e| anyhow!(e))
    }

    fn report_dir(&self) -> Result<PathBuf> {
        Ok(files::data_dir().map_err(|e| anyhow!(e))?.join("reports"))
    }

    fn write_diagnostics(&self, file: &Path) -> Result<()> {
        files::write_diagnostics(file, &doctor()).map_err(|e| anyhow!(e))
    }
}

/// What `testing-bench doctor` prints. A failure is part of the diagnosis, so it becomes text.
fn doctor() -> String {
    let run = || -> Result<String> {
        let mut child = runner::quiet(Command::new(runner::find_cli()?).arg("doctor"))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        // A driver query can hang; the bundle matters more than this part of it.
        for _ in 0..300 {
            if child.try_wait()?.is_some() {
                let output = child.wait_with_output()?;
                return Ok(format!(
                    "{}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        child.kill()?;
        bail!("no answer within 30 seconds")
    };
    run().unwrap_or_else(|e| format!("testing-bench doctor could not run: {e:#}\n"))
}

pub fn open_with_system(path: &Path) -> Result<()> {
    if !path.exists() {
        bail!("{} does not exist", path.display());
    }
    let program = if cfg!(windows) {
        "explorer.exe"
    } else {
        "xdg-open"
    };
    let mut child = Command::new(program)
        .arg(path)
        .spawn()
        .with_context(|| format!("{program} could not open {}", path.display()))?;
    // Reaps the process; explorer's exit code means nothing.
    std::thread::spawn(move || child.wait());
    Ok(())
}

pub type SharedBackend = Arc<dyn Backend>;
