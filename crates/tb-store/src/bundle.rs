//! `.tbrun` bundles: a zip of JSON metadata and CSV streams, for moving results between systems.
//!
//! ```text
//! manifest.json                      format version, tool version, when it was made
//! sessions/<name>/session.json
//! sessions/<name>/runs/<name>/run.json      everything but the streams
//! sessions/<name>/runs/<name>/samples.csv
//! sessions/<name>/runs/<name>/frames.csv    if frames were captured
//! ```

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::File,
    io::{BufReader, Read},
    path::Path,
    time::{Duration, SystemTime},
};

use chrono::{DateTime, Utc};
use rusqlite::{Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tb_core::{RunData, Session, SessionSource, SessionStatus, Workload};
use zip::{ZipArchive, result::ZipError};

use crate::{
    Result, Store, csv,
    library::{RunRow, has_session, read_workload, write_session, write_workload},
    zip_file::{self, safe_name},
};

/// Raise it when an older version could no longer read the result correctly.
const FORMAT_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Manifest {
    format_version: u32,
    #[serde(default)]
    tool_version: String,
    #[serde(default)]
    created: Option<DateTime<Utc>>,
}

/// A bundle can come from anyone, and a tiny zip can unpack to fill the memory.
struct Limits {
    file: u64,
    total: u64,
    entries: usize,
}

const LIMITS: Limits = Limits {
    // An hour at 1000 FPS is about 150 MB of frames.csv.
    file: 512 << 20,
    total: 4 << 30,
    entries: 50_000,
};

/// Writes the given sessions, with all their runs, to one file.
pub fn export(store: &Store, session_ids: &[String], file: &Path) -> Result<()> {
    let mut done = HashSet::new();
    zip_file::write(file, |zip| {
        zip.add_json(
            "manifest.json",
            &Manifest {
                format_version: FORMAT_VERSION,
                tool_version: env!("CARGO_PKG_VERSION").into(),
                created: Some(Utc::now()),
            },
        )?;
        for id in session_ids {
            let session = store
                .session(id)?
                .ok_or_else(|| format!("there is no session {id}"))?
                .session;
            if !done.insert(session.id.clone()) {
                continue;
            }
            let folder = format!("sessions/{:03}-{}", done.len(), safe_name(&session.id));
            zip.add_json(&format!("{folder}/session.json"), &session)?;
            for (index, mut data) in store.session_data(&session.id)?.into_iter().enumerate() {
                let folder = format!("{folder}/runs/{index:03}-{:?}", data.meta.slot);
                let samples = std::mem::take(&mut data.run.samples);
                zip.add(
                    &format!("{folder}/samples.csv"),
                    csv::write_samples(&samples).as_bytes(),
                )?;
                if let Some(log) = &mut data.frames {
                    let frames = std::mem::take(&mut log.frames);
                    zip.add(
                        &format!("{folder}/frames.csv"),
                        csv::write_frames(&frames).as_bytes(),
                    )?;
                }
                zip.add_json(&format!("{folder}/run.json"), &data)?;
            }
        }
        if done.is_empty() {
            return Err("no sessions were chosen, so there is nothing to export".into());
        }
        Ok(())
    })?;
    tracing::info!(?file, sessions = done.len(), "exported");
    Ok(())
}

/// Adds the sessions in the file, marked as imported. Ones that are already here are skipped.
///
/// Workloads and variants that are missing from the library are added to it; ones already there are
/// left as they are. If anything is wrong with the file, nothing is added. Returns what was added.
pub fn import(store: &Store, file: &Path) -> Result<Vec<Session>> {
    import_within(store, file, &LIMITS)
}

fn import_within(store: &Store, file: &Path, limits: &Limits) -> Result<Vec<Session>> {
    let mut bundle = Bundle::open(file, limits)?;
    let layout = bundle.layout()?;

    // Everything is read and checked before the database is touched.
    let mut contents = Vec::new();
    let mut seen = HashSet::new();
    for (folder, runs) in layout {
        let session: Session = bundle.json(&format!("sessions/{folder}/session.json"))?;
        check_session(&session)?;
        if !seen.insert(session.id.clone()) {
            return Err(damaged(format!("session {} is in it twice", session.id)));
        }
        let mut rows = Vec::new();
        // Its workload may still be missing here, even if the session is not.
        if !has_session(&store.db, &session.id)? {
            for run in runs {
                let data = bundle.run(&format!("sessions/{folder}/runs/{run}"))?;
                check_run(&data, &session)?;
                rows.push(RunRow::new(&data)?);
            }
        }
        contents.push((session, rows));
    }
    if contents.is_empty() {
        return Err(damaged("there are no sessions in it"));
    }
    // The newest session has the most recent idea of what the workload looks like.
    contents.sort_by_key(|(session, _)| std::cmp::Reverse(session.started_at));

    let write = Transaction::new_unchecked(&store.db, TransactionBehavior::Immediate)?;
    let mut added = Vec::new();
    for (mut session, rows) in contents {
        add_to_library(&write, &session.workload)?;
        if has_session(&write, &session.id)? {
            tracing::info!(id = session.id, "already here, not imported again");
            continue;
        }
        session.source = SessionSource::Imported;
        if session.status == SessionStatus::Running {
            session.status =
                SessionStatus::Failed("It was still running when it was exported.".into());
        }
        write_session(&write, &session)?;
        for row in &rows {
            row.add(&write).map_err(|error| {
                format!("Nothing was imported: a run in the file clashes with one here ({error}).")
            })?;
        }
        added.push(session);
    }
    write.commit()?;
    tracing::info!(?file, sessions = added.len(), "imported");
    Ok(added)
}

fn add_to_library(db: &Transaction, imported: &Workload) -> Result<()> {
    let mut workload = match read_workload(db, &imported.id) {
        Ok(None) => return write_workload(db, imported),
        Ok(Some(workload)) => workload,
        Err(error) => {
            tracing::warn!(id = imported.id, %error, "a damaged workload was left as it is");
            return Ok(());
        }
    };
    let before = workload.variants.len();
    for variant in &imported.variants {
        if !workload.variants.iter().any(|v| v.id == variant.id) {
            workload.variants.push(variant.clone());
        }
    }
    if workload.variants.len() > before {
        write_workload(db, &workload)?;
    }
    Ok(())
}

fn damaged(problem: impl std::fmt::Display) -> crate::Error {
    format!("This .tbrun file is damaged, so nothing was imported: {problem}.").into()
}

/// Ids end up in file names and web pages, so only let through what we could have made ourselves.
fn check_id(id: &str) -> Result<()> {
    if id.is_empty() || id != safe_name(id) {
        return Err(damaged(format!("{id:?} is not a valid id")));
    }
    Ok(())
}

fn check_session(session: &Session) -> Result<()> {
    check_id(&session.id)?;
    check_id(&session.workload_id)?;
    check_id(&session.variant_a)?;
    session.variant_b.as_deref().map_or(Ok(()), check_id)?;
    for variant in &session.workload.variants {
        check_id(&variant.id)?;
    }
    if session.workload.id != session.workload_id {
        return Err(damaged("a session and its workload do not match"));
    }
    Ok(())
}

fn check_run(data: &RunData, session: &Session) -> Result<()> {
    check_id(&data.meta.id)?;
    check_id(&data.meta.variant_id)?;
    if data.meta.session_id != session.id {
        return Err(damaged("a run belongs to another session"));
    }
    // Times far outside this overflow, and crash, when added up or shown as a date.
    const DAY: Duration = Duration::from_secs(24 * 60 * 60);
    let run = &data.run;
    let year_2200 = SystemTime::UNIX_EPOCH + 84_000 * DAY;
    if run.started_at < SystemTime::UNIX_EPOCH || run.started_at > year_2200 {
        return Err(damaged("a run has an impossible date"));
    }
    if [run.wall_time, run.program_time, run.own_cpu_time]
        .into_iter()
        .any(|time| time > 10_000 * DAY)
    {
        return Err(damaged("a run has an impossible length"));
    }
    Ok(())
}

/// Session folder to the run folders in it, both sorted.
type Layout = BTreeMap<String, BTreeSet<String>>;

struct Bundle<'a> {
    zip: ZipArchive<BufReader<File>>,
    limits: &'a Limits,
    read_so_far: u64,
}

impl<'a> Bundle<'a> {
    fn open(file: &Path, limits: &'a Limits) -> Result<Self> {
        const NOT_OURS: &str = "This is not a .tbrun file made by TestIng-bench.";
        let opened =
            File::open(file).map_err(|error| format!("Cannot open {}: {error}", file.display()))?;
        let zip = ZipArchive::new(BufReader::new(opened)).map_err(|error| {
            tracing::warn!(?file, %error, "not a readable zip");
            format!("{NOT_OURS} If it was downloaded or copied, it may be incomplete.")
        })?;
        if zip.len() > limits.entries {
            return Err(damaged("it holds too many files"));
        }
        let mut bundle = Self {
            zip,
            limits,
            read_so_far: 0,
        };
        let manifest = bundle.text("manifest.json")?.ok_or(NOT_OURS)?;
        // Later versions may change everything but this number.
        let manifest: serde_json::Value = serde_json::from_str(&manifest).map_err(|_| NOT_OURS)?;
        let version = manifest["format_version"].as_u64().ok_or(NOT_OURS)?;
        if version > u64::from(FORMAT_VERSION) {
            let made_by = manifest["tool_version"].as_str().unwrap_or("unknown");
            return Err(format!(
                "This file was made by a newer version of TestIng-bench ({made_by}). \
                 Update TestIng-bench on this computer, then import it again."
            )
            .into());
        }
        Ok(bundle)
    }

    fn layout(&self) -> Result<Layout> {
        let mut layout = Layout::new();
        for name in self.zip.file_names() {
            let name = name.map_err(damaged)?;
            // We never unpack to disk, so this could do no harm, but no honest file has it.
            let parts: Vec<&str> = name.split('/').collect();
            if name.contains(['\\', ':']) || parts.contains(&"..") || name.starts_with('/') {
                return Err(damaged(format!(
                    "it holds a file with the unsafe name {name:?}"
                )));
            }
            match parts.as_slice() {
                ["sessions", session, "session.json"] => {
                    layout.entry((*session).into()).or_default();
                }
                [
                    "sessions",
                    session,
                    "runs",
                    run,
                    "run.json" | "samples.csv" | "frames.csv",
                ] => {
                    let runs = layout.entry((*session).into()).or_default();
                    runs.insert((*run).into());
                }
                _ => {}
            }
        }
        Ok(layout)
    }

    /// `None` if there is no such file in the bundle.
    fn text(&mut self, name: &str) -> Result<Option<String>> {
        let entry = match self.zip.by_name(name) {
            Ok(entry) => entry,
            Err(ZipError::FileNotFound) => return Ok(None),
            Err(error) => return Err(damaged(format!("{name}: {error}"))),
        };
        // The size written in the zip may be a lie, so count what really comes out.
        let limit = self
            .limits
            .file
            .min(self.limits.total.saturating_sub(self.read_so_far));
        let mut content = Vec::new();
        entry
            .take(limit + 1)
            .read_to_end(&mut content)
            .map_err(|error| damaged(format!("{name}: {error}")))?;
        if content.len() as u64 > limit {
            return Err(
                "This file unpacks to far more data than a real .tbrun file would, \
                        so nothing was imported."
                    .into(),
            );
        }
        self.read_so_far += content.len() as u64;
        String::from_utf8(content)
            .map(Some)
            .map_err(|_| damaged(format!("{name} is not text")))
    }

    fn required(&mut self, name: &str) -> Result<String> {
        self.text(name)?
            .ok_or_else(|| damaged(format!("{name} is missing")))
    }

    fn json<T: DeserializeOwned>(&mut self, name: &str) -> Result<T> {
        serde_json::from_str(&self.required(name)?)
            .map_err(|error| damaged(format!("{name}: {error}")))
    }

    fn run(&mut self, folder: &str) -> Result<RunData> {
        let mut data: RunData = self.json(&format!("{folder}/run.json"))?;
        let name = format!("{folder}/samples.csv");
        data.run.samples = csv::read_samples(&self.required(&name)?)
            .map_err(|error| damaged(format!("{name}: {error}")))?;
        if let Some(log) = &mut data.frames {
            let name = format!("{folder}/frames.csv");
            log.frames = csv::read_frames(&self.required(&name)?)
                .map_err(|error| damaged(format!("{name}: {error}")))?;
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tb_core::{LaunchSpec, Variant, demo};

    use super::*;
    use crate::testing::{open, session_of};

    /// A store with the two demo sessions, and a bundle of them.
    fn exported(folder: &Path) -> (Store, PathBuf) {
        let store = open(folder, "from.db");
        for (index, demo) in [demo::game(), demo::app()].into_iter().enumerate() {
            let (session, mut runs) = session_of(demo, index);
            store.save_session(&session).unwrap();
            // Cut down, because packing is slow in a debug build.
            runs.truncate(4);
            for run in &mut runs {
                run.run.samples.truncate(100);
                if let Some(log) = &mut run.frames {
                    log.frames.truncate(500);
                }
                store.save_run_data(run).unwrap();
            }
        }
        let file = folder.join("both.tbrun");
        let ids: Vec<String> = store
            .sessions()
            .unwrap()
            .into_iter()
            .map(|entry| entry.session.id)
            .collect();
        export(&store, &ids, &file).unwrap();
        (store, file)
    }

    type Entries = Vec<(String, Vec<u8>)>;

    fn unzip(file: &Path) -> Entries {
        let mut zip = ZipArchive::new(File::open(file).unwrap()).unwrap();
        (0..zip.len())
            .map(|index| {
                let mut entry = zip.by_index(index).unwrap();
                let mut content = Vec::new();
                entry.read_to_end(&mut content).unwrap();
                (entry.name().unwrap().into_owned(), content)
            })
            .collect()
    }

    fn rezip(file: &Path, entries: &Entries) {
        zip_file::write(file, |zip| {
            entries
                .iter()
                .try_for_each(|(name, content)| zip.add(name, content))
        })
        .unwrap();
    }

    #[test]
    fn everything_survives_the_trip_to_another_computer() {
        let folder = tempfile::tempdir().unwrap();
        let (from, file) = exported(folder.path());
        let to = open(folder.path(), "to.db");
        let added = import(&to, &file).unwrap();
        assert_eq!(added.len(), 2);

        for mut entry in from.sessions().unwrap() {
            let id = entry.session.id.clone();
            assert_eq!(
                to.session_data(&id).unwrap(),
                from.session_data(&id).unwrap()
            );
            entry.session.source = SessionSource::Imported;
            assert_eq!(to.session(&id).unwrap(), Some(entry.clone()));
            let workload = to.workload(&entry.session.workload_id).unwrap();
            assert_eq!(workload, Some(entry.session.workload));
        }

        assert_eq!(
            import(&to, &file).unwrap(),
            [],
            "a second time adds nothing"
        );
        assert_eq!(to.sessions().unwrap().len(), 2);
    }

    #[test]
    fn a_workload_already_here_only_gains_variants() {
        let folder = tempfile::tempdir().unwrap();
        let (_, file) = exported(folder.path());
        let to = open(folder.path(), "to.db");
        let mut mine = demo::game().0;
        mine.name = "My name for it".into();
        mine.variants.remove(1);
        mine.variants[0].name = "My variant".into();
        let line = "extra".into();
        mine.variants.push(Variant::new(
            "Extra",
            LaunchSpec::Command { line, cwd: None },
        ));
        to.save_workload(&mine).unwrap();

        import(&to, &file).unwrap();
        let now = to.workload(&mine.id).unwrap().unwrap();
        mine.variants.push(demo::game().0.variants[1].clone());
        assert_eq!(now, mine);
    }

    #[test]
    fn a_session_exported_while_running_is_not_running_here() {
        let folder = tempfile::tempdir().unwrap();
        let from = open(folder.path(), "from.db");
        let (mut session, _) = session_of(demo::app(), 0);
        session.status = SessionStatus::Running;
        from.save_session(&session).unwrap();
        let file = folder.path().join("one.tbrun");
        export(&from, &[session.id], &file).unwrap();
        let added = import(&open(folder.path(), "to.db"), &file).unwrap();
        assert!(matches!(added[0].status, SessionStatus::Failed(_)));
    }

    #[test]
    fn a_failed_export_leaves_nothing_behind() {
        let folder = tempfile::tempdir().unwrap();
        let store = open(folder.path(), "from.db");
        let file = folder.path().join("out/none.tbrun");
        assert!(export(&store, &["nope".into()], &file).is_err());
        assert!(export(&store, &[], &file).is_err());
        assert_eq!(file.parent().unwrap().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn bad_files_are_refused_and_change_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let (_, good) = exported(folder.path());
        let entries = unzip(&good);
        let to = open(folder.path(), "to.db");
        let bad = folder.path().join("bad.tbrun");
        let refused = |problem: &str| {
            let error = import(&to, &bad).unwrap_err().to_string();
            assert!(
                error.contains(problem),
                "expected {problem:?}, got {error:?}"
            );
            assert_eq!(to.sessions().unwrap(), []);
            assert_eq!(to.workloads().unwrap(), []);
        };
        let find = |end: &str| {
            entries
                .iter()
                .rposition(|(name, _)| name.ends_with(end))
                .unwrap()
        };
        let with = |index: usize, change: &dyn Fn(String) -> String| {
            let mut entries = entries.clone();
            let text = String::from_utf8(entries[index].1.clone()).unwrap();
            let changed = change(text.clone());
            assert_ne!(changed, text);
            entries[index].1 = changed.into();
            rezip(&bad, &entries);
        };

        refused("Cannot open");
        std::fs::write(&bad, "hello").unwrap();
        refused("not a .tbrun file");
        rezip(&bad, &vec![("a.txt".into(), b"hello".to_vec())]);
        refused("not a .tbrun file");
        let whole = std::fs::read(&good).unwrap();
        std::fs::write(&bad, &whole[..whole.len() / 2]).unwrap();
        refused("may be incomplete");
        // A flipped bit in the middle of the compressed data.
        let mut flipped = whole.clone();
        flipped[whole.len() / 2] ^= 0x10;
        std::fs::write(&bad, &flipped).unwrap();
        refused("damaged");

        with(find("manifest.json"), &|t| {
            t.replace("\"format_version\": 1", "\"format_version\": 2")
        });
        refused("newer version of TestIng-bench");
        // The last run of the last session, so everything before it was fine.
        with(find("samples.csv"), &|t| t[..t.rfind(',').unwrap()].into());
        refused("cut short");
        with(find("run.json"), &|t| {
            t.replace("\"id\": \"", "\"id\": \"../")
        });
        refused("not a valid id");
        with(find("run.json"), &|t| {
            t.replace("\"secs\": ", "\"secs\": 9999999999")
        });
        refused("impossible");
        with(find("session.json"), &|t| {
            t.replacen("\"id\": \"", "\"id\": \"other", 1)
        });
        refused("another session");

        let mut missing = entries.clone();
        missing.remove(find("samples.csv"));
        rezip(&bad, &missing);
        refused("is missing");
        for name in ["../evil.txt", "/etc/evil", "C:/evil", "sessions\\..\\evil"] {
            let mut evil = entries.clone();
            evil.push((name.into(), b"x".to_vec()));
            rezip(&bad, &evil);
            refused("unsafe name");
        }

        // And the untouched entries still import.
        rezip(&bad, &entries);
        assert_eq!(import(&to, &bad).unwrap().len(), 2);
    }

    #[test]
    fn a_clash_with_another_session_undoes_the_whole_import() {
        let folder = tempfile::tempdir().unwrap();
        let (_, file) = exported(folder.path());
        let to = open(folder.path(), "to.db");
        // Has a run with the same id as one of the last session in the file.
        let (mut session, mut runs) = session_of(demo::game(), 0);
        session.id = "mine".into();
        runs[0].meta.session_id = "mine".into();
        to.save_session(&session).unwrap();
        to.save_run_data(&runs[0]).unwrap();

        assert!(import(&to, &file).is_err());
        assert_eq!(to.sessions().unwrap().len(), 1);
        assert_eq!(to.workloads().unwrap(), []);
        assert_eq!(to.session_data("mine").unwrap(), runs[..1]);
    }

    #[test]
    fn a_zip_bomb_is_stopped() {
        let folder = tempfile::tempdir().unwrap();
        let (_, file) = exported(folder.path());
        let mut entries = unzip(&file);
        let samples = entries
            .iter()
            .position(|(name, _)| name.ends_with("samples.csv"))
            .unwrap();
        entries[samples].1 = vec![b'\n'; 8 << 20];
        rezip(&file, &entries);
        assert!(file.metadata().unwrap().len() < 1 << 20);

        let to = open(folder.path(), "to.db");
        for (file_limit, total, entries) in [
            (5 << 20, u64::MAX, 1000),
            (1 << 30, 5 << 20, 1000),
            (1 << 30, u64::MAX, 5),
        ] {
            let limits = Limits {
                file: file_limit,
                total,
                entries,
            };
            let error = import_within(&to, &file, &limits).unwrap_err().to_string();
            assert!(error.contains("far more data") || error.contains("too many files"));
        }
        assert_eq!(to.sessions().unwrap(), []);
    }
}
