//! Workloads, sessions and their runs.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Serialize, de::DeserializeOwned};
use tb_core::{
    EnvSnapshot, FrameLog, Run, RunData, RunMeta, RunStatus, Session, SessionSource, SessionStatus,
    Workload,
};

use crate::{Result, Store, live};

/// A session with the facts the history list needs, without the bulky sample streams.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionEntry {
    pub session: Session,
    /// In order, including warmups and failed runs.
    pub runs: Vec<RunMeta>,
}

impl Store {
    /// Adds the workload, or replaces the one with the same id.
    pub fn save_workload(&self, workload: &Workload) -> Result<()> {
        write_workload(&self.db, workload)
    }

    /// Alphabetical.
    pub fn workloads(&self) -> Result<Vec<Workload>> {
        let mut query = self.db.prepare("SELECT id, json FROM workload")?;
        let mut workloads: Vec<Workload> = readable(query.query([])?, "workload", |row| {
            json(&row.get::<_, String>("json")?)
        })?;
        workloads.sort_by_cached_key(|w| (w.name.to_lowercase(), w.created_at));
        Ok(workloads)
    }

    /// By id, or by name ignoring case.
    pub fn workload(&self, key: &str) -> Result<Option<Workload>> {
        let mut workloads = self.workloads()?;
        let name = key.to_lowercase();
        let found = workloads
            .iter()
            .position(|w| w.id == key)
            .or_else(|| workloads.iter().position(|w| w.name.to_lowercase() == name));
        Ok(found.map(|index| workloads.swap_remove(index)))
    }

    /// Removes it from the library. Its sessions are kept.
    pub fn delete_workload(&self, id: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM workload WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Adds the session, or updates the one with the same id.
    ///
    /// The process that first saves a session as running owns it: if that process ends without
    /// saving another status, `close_stale_sessions` cleans up.
    pub fn save_session(&self, session: &Session) -> Result<()> {
        let running = session.status == SessionStatus::Running;
        let database = self.path();
        if let Some(database) = &database
            && running
            && session.source == SessionSource::Local
            && !live::held_here(database, &session.id)
            && !self.has_session(&session.id)?
            && let Err(error) = live::claim(database, &session.id)
        {
            // Only costs us a wrong "stopped unexpectedly" until the session is saved again.
            tracing::warn!(%error, session = session.id, "cannot mark the session as running");
        }
        write_session(&self.db, session)?;
        if !running && let Some(database) = &database {
            live::release(database, &session.id);
        }
        Ok(())
    }

    /// Newest first.
    pub fn sessions(&self) -> Result<Vec<SessionEntry>> {
        // One transaction, so that both queries see the same moment.
        let snapshot = Transaction::new_unchecked(&self.db, TransactionBehavior::Deferred)?;
        let mut query =
            snapshot.prepare("SELECT id, json FROM session ORDER BY started_at_ms DESC, id")?;
        let sessions: Vec<Session> = readable(query.query([])?, "session", |row| {
            json(&row.get::<_, String>("json")?)
        })?;
        sessions
            .into_iter()
            .map(|session| with_runs(&snapshot, session))
            .collect()
    }

    /// By id, or a unique beginning of one.
    pub fn session(&self, id: &str) -> Result<Option<SessionEntry>> {
        if id.is_empty() {
            return Ok(None);
        }
        let snapshot = Transaction::new_unchecked(&self.db, TransactionBehavior::Deferred)?;
        let mut query = snapshot.prepare(
            "SELECT id, json FROM session WHERE substr(id, 1, length(?1)) = ?1
             ORDER BY id <> ?1 LIMIT 2",
        )?;
        let found: Vec<(String, String)> = query
            .query_map([id], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        match found.as_slice() {
            [] => Ok(None),
            [(first, _), _] if first != id => Err(format!(
                "more than one session id starts with \"{id}\"; type more of it"
            )
            .into()),
            [(first, text), ..] => {
                let session = json(text).map_err(|error| {
                    format!("session {first} is damaged in the database: {error}")
                })?;
                with_runs(&snapshot, session).map(Some)
            }
        }
    }

    /// Deletes the session and its runs. One that another process is running is refused.
    pub fn delete_session(&self, id: &str) -> Result<()> {
        if let Some(database) = self.path() {
            if live::held_here(&database, id) {
                live::release(&database, id);
            } else if live::is_live(&database, id) {
                return Err("this session is still running; stop it before deleting it".into());
            }
        }
        self.db.execute("DELETE FROM session WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Adds the run, or updates the one with the same id. Its session must have been saved.
    pub fn save_run_data(&self, data: &RunData) -> Result<()> {
        if !self.has_session(&data.meta.session_id)? {
            return Err(format!("there is no session {}", data.meta.session_id).into());
        }
        let row = RunRow::new(data)?;
        let write = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        row.save(&write)?;
        write.commit()?;
        Ok(())
    }

    /// Every run of a session with samples and frames, in order.
    ///
    /// If the recorded detail of a run is damaged the run is still returned, with its results and a
    /// warning but without samples or frames.
    pub fn session_data(&self, session_id: &str) -> Result<Vec<RunData>> {
        let mut query = self.db.prepare(
            "SELECT id, meta, run, samples, frames
             FROM session_run LEFT JOIN run_stream ON run_id = id
             WHERE session_id = ?1 ORDER BY run_order, started_at_ms, id",
        )?;
        readable(query.query([session_id])?, "run", |row| {
            let mut meta: RunMeta = json(&row.get::<_, String>("meta")?)?;
            let mut run: Run = json(&row.get::<_, String>("run")?)?;
            let mut frames = None;
            let streams = (|| -> Result<_> {
                let frames = row.get_ref("frames")?.as_blob_or_null()?;
                let samples = unpack(row.get_ref("samples")?.as_blob()?)?;
                Ok((samples, frames.map(unpack).transpose()?))
            })();
            match streams {
                Ok(streams) => (run.samples, frames) = streams,
                Err(error) => {
                    tracing::warn!(run = meta.id, %error, "the samples of a run are damaged");
                    meta.warnings.push(
                        "The recorded samples of this run are damaged, so its graphs are empty. \
                         Its results were stored separately and are not affected."
                            .into(),
                    );
                }
            }
            Ok(RunData { meta, run, frames })
        })
    }

    pub fn frames(&self, run_id: &str) -> Result<Option<FrameLog>> {
        let frames: Option<Option<Vec<u8>>> = self
            .db
            .query_row(
                "SELECT frames FROM run_stream WHERE run_id = ?1",
                [run_id],
                |row| row.get(0),
            )
            .optional()?;
        frames.flatten().map(|packed| unpack(&packed)).transpose()
    }

    /// The snapshot of the latest finished run of a variant.
    pub fn latest_env(&self, variant_id: &str) -> Result<Option<EnvSnapshot>> {
        let mut query = self.db.prepare(
            "SELECT id, run FROM session_run WHERE variant_id = ?1 AND ok
             ORDER BY started_at_ms DESC, run_order DESC",
        )?;
        let mut rows = query.query([variant_id])?;
        while let Some(row) = rows.next()? {
            let run: Result<Run> = row
                .get::<_, String>("run")
                .map_err(Into::into)
                .and_then(|text| json(&text));
            match run {
                Ok(run) => return Ok(Some(run.env)),
                Err(error) => warn_skipped("run", row, &*error),
            }
        }
        Ok(None)
    }

    /// Marks sessions as failed if they are down as running but the process that ran them is gone,
    /// after a crash or power cut. Returns how many. Call it when the program starts; it is safe
    /// while other sessions really are running.
    pub fn close_stale_sessions(&self) -> Result<usize> {
        let Some(database) = self.path() else {
            return Ok(0);
        };
        let mut query = self.db.prepare("SELECT id FROM session WHERE running")?;
        let ids: Vec<String> = query
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut closed = 0;
        for id in ids {
            if live::is_live(&database, &id) {
                continue;
            }
            let write = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
            // Its owner may have finished it properly since the query above.
            let text: Option<String> = write
                .query_row(
                    "SELECT json FROM session WHERE id = ?1 AND running",
                    [&id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(text) = text else { continue };
            let mut session: Session = match json(&text) {
                Ok(session) => session,
                Err(error) => {
                    tracing::warn!(id, %error, "skipping a damaged session in the database");
                    continue;
                }
            };
            session.status = SessionStatus::Failed(
                "TestIng-bench stopped before this session finished (a crash, a forced close or a \
                 power cut). The runs completed before that were kept."
                    .into(),
            );
            session.finished_at = last_run_end(&write, &id)?;
            write_session(&write, &session)?;
            write.commit()?;
            tracing::warn!(id, "closed a session whose process is gone");
            closed += 1;
        }
        Ok(closed)
    }

    fn has_session(&self, id: &str) -> Result<bool> {
        has_session(&self.db, id)
    }

    fn path(&self) -> Option<PathBuf> {
        let path = self.db.path().filter(|path| !path.is_empty())?;
        Some(Path::new(path).into())
    }
}

pub(crate) fn has_session(db: &Connection, id: &str) -> Result<bool> {
    let mut query = db.prepare_cached("SELECT 1 FROM session WHERE id = ?1")?;
    Ok(query.exists([id])?)
}

pub(crate) fn write_workload(db: &Connection, workload: &Workload) -> Result<()> {
    db.execute(
        "INSERT INTO workload (id, json) VALUES (?1, ?2)
         ON CONFLICT (id) DO UPDATE SET json = excluded.json",
        params![workload.id, serde_json::to_string(workload)?],
    )?;
    Ok(())
}

/// `Err` if the row exists but cannot be read.
pub(crate) fn read_workload(db: &Connection, id: &str) -> Result<Option<Workload>> {
    let text: Option<String> = db
        .query_row("SELECT json FROM workload WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()?;
    text.map(|text| json(&text)).transpose()
}

pub(crate) fn write_session(db: &Connection, session: &Session) -> Result<()> {
    db.execute(
        "INSERT INTO session (id, started_at_ms, running, json) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (id) DO UPDATE SET started_at_ms = excluded.started_at_ms,
                                        running = excluded.running, json = excluded.json",
        params![
            session.id,
            session.started_at.timestamp_millis(),
            session.status == SessionStatus::Running,
            serde_json::to_string(session)?,
        ],
    )?;
    Ok(())
}

fn with_runs(db: &Connection, session: Session) -> Result<SessionEntry> {
    let mut query = db.prepare_cached(
        "SELECT id, meta FROM session_run WHERE session_id = ?1
         ORDER BY run_order, started_at_ms, id",
    )?;
    let runs = readable(query.query([&session.id])?, "run", |row| {
        json(&row.get::<_, String>("meta")?)
    })?;
    Ok(SessionEntry { session, runs })
}

fn last_run_end(db: &Connection, session: &str) -> Result<Option<DateTime<Utc>>> {
    let mut query = db.prepare("SELECT id, run FROM session_run WHERE session_id = ?1")?;
    let runs: Vec<Run> = readable(query.query([session])?, "run", |row| {
        json(&row.get::<_, String>("run")?)
    })?;
    let ends = runs
        .iter()
        .filter_map(|run| run.started_at.checked_add(run.wall_time));
    Ok(ends.max().map(Into::into))
}

/// A run ready to be written, so that the slow part happens before the database is locked.
pub(crate) struct RunRow {
    meta: RunMeta,
    started_at_ms: i64,
    meta_json: String,
    run_json: String,
    samples: Vec<u8>,
    frames: Option<Vec<u8>>,
}

impl RunRow {
    pub(crate) fn new(data: &RunData) -> Result<Self> {
        let frames = data.frames.as_ref().map(|log| {
            let mut log = log.clone();
            let before = log.frames.len();
            // JSON cannot hold these, and one would make the whole log unreadable.
            log.frames.retain(|f| f.t.is_finite() && f.ms.is_finite());
            if log.frames.len() < before {
                let dropped = before - log.frames.len();
                tracing::warn!(
                    run = data.meta.id,
                    dropped,
                    "left out frames without a time"
                );
            }
            pack(&log)
        });
        let mut run = data.run.clone();
        let samples = pack(&std::mem::take(&mut run.samples))?;
        Ok(Self {
            started_at_ms: DateTime::<Utc>::from(run.started_at).timestamp_millis(),
            meta_json: serde_json::to_string(&data.meta)?,
            run_json: serde_json::to_string(&run)?,
            samples,
            frames: frames.transpose()?,
            meta: data.meta.clone(),
        })
    }

    fn save(&self, db: &Connection) -> Result<()> {
        self.write(
            db,
            "ON CONFLICT (id) DO UPDATE SET session_id = excluded.session_id,
                variant_id = excluded.variant_id, run_order = excluded.run_order,
                started_at_ms = excluded.started_at_ms, ok = excluded.ok,
                meta = excluded.meta, run = excluded.run",
            "ON CONFLICT (run_id) DO UPDATE SET samples = excluded.samples,
                frames = excluded.frames",
        )
    }

    /// Fails if there is already a run with this id.
    pub(crate) fn add(&self, db: &Connection) -> Result<()> {
        self.write(db, "", "")
    }

    fn write(&self, db: &Connection, run_exists: &str, stream_exists: &str) -> Result<()> {
        let meta = &self.meta;
        db.prepare_cached(&format!(
            "INSERT INTO session_run
                 (id, session_id, variant_id, run_order, started_at_ms, ok, meta, run)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) {run_exists}"
        ))?
        .execute(params![
            meta.id,
            meta.session_id,
            meta.variant_id,
            meta.order,
            self.started_at_ms,
            meta.status == RunStatus::Ok,
            self.meta_json,
            self.run_json,
        ])?;
        db.prepare_cached(&format!(
            "INSERT INTO run_stream (run_id, samples, frames) VALUES (?1, ?2, ?3) {stream_exists}"
        ))?
        .execute(params![meta.id, self.samples, self.frames])?;
        Ok(())
    }
}

fn pack(value: &impl Serialize) -> Result<Vec<u8>> {
    Ok(zstd::encode_all(serde_json::to_vec(value)?.as_slice(), 0)?)
}

fn unpack<T: DeserializeOwned>(packed: &[u8]) -> Result<T> {
    Ok(serde_json::from_slice(&zstd::decode_all(packed)?)?)
}

fn json<T: DeserializeOwned>(text: &str) -> Result<T> {
    Ok(serde_json::from_str(text)?)
}

/// Reads every row that can be read. The first column must be the id.
fn readable<T>(
    mut rows: rusqlite::Rows,
    what: &str,
    read: impl Fn(&Row) -> Result<T>,
) -> Result<Vec<T>> {
    let mut all = Vec::new();
    while let Some(row) = rows.next()? {
        match read(row) {
            Ok(value) => all.push(value),
            Err(error) => warn_skipped(what, row, &*error),
        }
    }
    Ok(all)
}

fn warn_skipped(what: &str, row: &Row, error: &dyn std::error::Error) {
    let id: String = row.get(0).unwrap_or_default();
    tracing::warn!(id, %error, "skipping a damaged {what} in the database");
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
        thread,
    };

    use tb_core::{Frame, WorkloadKind, demo};

    use super::*;
    use crate::testing::{open, session_of};

    fn damage(store: &Store, sql: &str) {
        assert!(store.db.execute(sql, []).unwrap() > 0, "{sql}");
    }

    #[test]
    fn the_library_finds_updates_and_deletes_workloads() {
        let folder = tempfile::tempdir().unwrap();
        let store = open(folder.path(), "runs.db");
        for name in ["beta", "Émile", "Alpha"] {
            let workload = Workload::new(name, WorkloadKind::App);
            store.save_workload(&workload).unwrap();
        }
        let names = |store: &Store| -> Vec<String> {
            let workloads = store.workloads().unwrap();
            workloads.into_iter().map(|w| w.name).collect()
        };
        assert_eq!(names(&store), ["Alpha", "beta", "Émile"]);

        let mut beta = store.workload("BETA").unwrap().unwrap();
        assert_eq!(store.workload("ÉMILE").unwrap().unwrap().name, "Émile");
        beta.name = "Zeta".into();
        store.save_workload(&beta).unwrap();
        assert_eq!(names(&store), ["Alpha", "Zeta", "Émile"]);
        assert_eq!(store.workload(&beta.id).unwrap(), Some(beta.clone()));

        store.delete_workload(&beta.id).unwrap();
        assert_eq!(store.workload("zeta").unwrap(), None);
    }

    #[test]
    fn sessions_and_runs_survive_and_are_found() {
        let folder = tempfile::tempdir().unwrap();
        let (game, game_runs) = session_of(demo::game(), 1);
        let (app, app_runs) = session_of(demo::app(), 2);
        {
            let store = open(folder.path(), "runs.db");
            store.save_session(&game).unwrap();
            store.save_session(&app).unwrap();
            // Out of order on purpose.
            for run in game_runs.iter().rev().chain(&app_runs) {
                store.save_run_data(run).unwrap();
            }
        }
        let store = open(folder.path(), "runs.db");
        assert_eq!(store.session_data(&game.id).unwrap(), game_runs);
        assert_eq!(store.session_data(&app.id).unwrap(), app_runs);
        assert_eq!(
            store.frames(&game_runs[3].meta.id).unwrap(),
            game_runs[3].frames
        );
        assert_eq!(store.frames(&app_runs[3].meta.id).unwrap(), None);
        assert_eq!(store.frames("nope").unwrap(), None);

        let sessions = store.sessions().unwrap();
        assert_eq!([&sessions[0].session, &sessions[1].session], [&app, &game]);
        assert!(sessions[0].runs.iter().eq(app_runs.iter().map(|d| &d.meta)));

        let by = |id: &str| store.session(id).unwrap().map(|entry| entry.session.id);
        assert_eq!(by("session-1"), Some(game.id.clone()));
        assert_eq!(by(&game.id), Some(game.id.clone()));
        assert_eq!((by("nope"), by(""), by("%")), (None, None, None));
        assert!(store.session("session-").is_err(), "ambiguous");
        // A whole id wins over a longer one that begins with it.
        let mut longer = app.clone();
        longer.id = format!("{}-more", app.id);
        store.save_session(&longer).unwrap();
        assert_eq!(by(&app.id), Some(app.id.clone()));

        // Updating a session keeps its runs; deleting it does not.
        let mut noted = game.clone();
        noted.notes = "changed".into();
        store.save_session(&noted).unwrap();
        let entry = store.session(&game.id).unwrap().unwrap();
        assert_eq!((entry.session, entry.runs.len()), (noted, game_runs.len()));
        store.delete_session(&game.id).unwrap();
        assert_eq!(store.session(&game.id).unwrap(), None);
        let left = "SELECT count(*) FROM run_stream";
        let left: u32 = store.db.query_row(left, [], |row| row.get(0)).unwrap();
        assert_eq!(left as usize, app_runs.len());
    }

    #[test]
    fn a_run_can_be_updated_but_needs_its_session() {
        let folder = tempfile::tempdir().unwrap();
        let store = open(folder.path(), "runs.db");
        let (session, mut runs) = session_of(demo::game(), 0);
        let mut run = runs.swap_remove(0);
        assert!(store.save_run_data(&run).is_err());
        store.save_session(&session).unwrap();
        store.save_run_data(&run).unwrap();

        // A frame without a time must not cost us the others.
        let log = run.frames.as_mut().unwrap();
        log.frames.truncate(2);
        let good = log.frames.clone();
        log.frames.push(Frame {
            t: 1.0,
            ms: f64::NAN,
        });
        run.meta.warnings.push("changed".into());
        store.save_run_data(&run).unwrap();
        run.frames.as_mut().unwrap().frames = good;
        assert_eq!(store.session_data(&session.id).unwrap(), [run]);
    }

    #[test]
    fn the_latest_finished_run_gives_the_snapshot() {
        let folder = tempfile::tempdir().unwrap();
        let store = open(folder.path(), "runs.db");
        let (session, mut runs) = session_of(demo::game(), 0);
        store.save_session(&session).unwrap();
        runs.retain(|data| data.meta.variant_id == session.variant_a);
        let last = runs.len() - 1;
        for (index, data) in runs.iter_mut().enumerate() {
            data.run.env.kernel = Some(index.to_string());
        }
        runs[last].meta.status = RunStatus::Failed("crashed".into());
        for data in runs.iter().rev() {
            store.save_run_data(data).unwrap();
        }
        let kernel = || {
            store
                .latest_env(&session.variant_a)
                .unwrap()
                .unwrap()
                .kernel
        };
        assert_eq!(kernel(), Some((last - 1).to_string()));
        let id = &runs[last - 1].meta.id;
        damage(
            &store,
            &format!("UPDATE session_run SET run = '{{' WHERE id = '{id}'"),
        );
        assert_eq!(kernel(), Some((last - 2).to_string()));
        assert_eq!(store.latest_env("nope").unwrap(), None);
    }

    #[test]
    fn one_damaged_row_does_not_hide_the_others() {
        let folder = tempfile::tempdir().unwrap();
        let store = open(folder.path(), "runs.db");
        let (game, runs) = session_of(demo::game(), 1);
        let (app, _) = session_of(demo::app(), 2);
        for session in [&game, &app] {
            store.save_session(session).unwrap();
            store.save_workload(&session.workload).unwrap();
        }
        for run in &runs {
            store.save_run_data(run).unwrap();
        }
        let set = |table: &str, change: &str, key: &str, id: &str| {
            damage(
                &store,
                &format!("UPDATE {table} SET {change} WHERE {key} = '{id}'"),
            );
        };
        set("workload", "json = 'x'", "id", &app.workload_id);
        set("session", "json = '{}'", "id", &app.id);
        set("session_run", "meta = ''", "id", &runs[0].meta.id);
        set("run_stream", "samples = x'00'", "run_id", &runs[1].meta.id);

        assert_eq!(
            store.workloads().unwrap(),
            std::slice::from_ref(&game.workload)
        );
        let sessions = store.sessions().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].runs.len(), runs.len() - 1);
        assert!(store.session(&app.id).is_err());

        let data = store.session_data(&game.id).unwrap();
        assert_eq!(data.len(), runs.len() - 1);
        assert_eq!(data[0].meta.metrics, runs[1].meta.metrics);
        assert!(data[0].run.samples.is_empty() && data[0].meta.warnings.len() == 1);
        assert_eq!(data[1..], runs[2..]);
    }

    #[test]
    fn one_connection_can_read_while_others_write() {
        let folder = tempfile::tempdir().unwrap();
        let (session, runs) = session_of(demo::app(), 0);
        thread::scope(|scope| {
            // Several at once, on a database that does not exist yet.
            for writer in 0..4 {
                let (mut session, mut runs) = (session.clone(), runs.clone());
                let folder = folder.path();
                scope.spawn(move || {
                    let store = open(folder, "runs.db");
                    session.id = format!("writer-{writer}");
                    store.save_session(&session).unwrap();
                    for data in &mut runs {
                        data.meta.id = format!("{writer}-{}", data.meta.order);
                        data.meta.session_id = session.id.clone();
                        store.save_run_data(data).unwrap();
                    }
                });
            }
            let store = open(folder.path(), "runs.db");
            while store
                .sessions()
                .unwrap()
                .iter()
                .map(|s| s.runs.len())
                .sum::<usize>()
                < 4 * runs.len()
            {
                thread::sleep(std::time::Duration::from_millis(1));
            }
        });

        // Readers are not held up even in the middle of a write.
        let (writer, reader) = (
            open(folder.path(), "runs.db"),
            open(folder.path(), "runs.db"),
        );
        let write = Transaction::new_unchecked(&writer.db, TransactionBehavior::Immediate).unwrap();
        write.execute("DELETE FROM session", []).unwrap();
        reader.db.busy_timeout(std::time::Duration::ZERO).unwrap();
        assert_eq!(reader.sessions().unwrap().len(), 4);
        // Opening one more does not need the write lock either.
        assert_eq!(open(folder.path(), "runs.db").sessions().unwrap().len(), 4);
    }

    /// Not a test by itself: the other process of the test below.
    #[test]
    #[ignore = "helper"]
    fn helper_that_runs_a_session() {
        let folder = std::env::var_os("TB_STORE_TEST").unwrap();
        let store = open(Path::new(&folder), "runs.db");
        let (mut session, runs) = session_of(demo::app(), 0);
        session.status = SessionStatus::Running;
        session.finished_at = None;
        store.save_session(&session).unwrap();
        store.save_run_data(&runs[0]).unwrap();
        store.save_run_data(&runs[1]).unwrap();
        drop(store);
        println!("\nready");
        thread::sleep(std::time::Duration::from_secs(60));
    }

    #[test]
    fn only_sessions_of_dead_processes_are_closed() {
        let folder = tempfile::tempdir().unwrap();
        let store = open(folder.path(), "runs.db");
        // One of our own that really is running.
        let (mut ours, _) = session_of(demo::app(), 5);
        ours.status = SessionStatus::Running;
        store.save_session(&ours).unwrap();

        let mut other = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "library::tests::helper_that_runs_a_session"])
            .args(["--ignored", "--nocapture"])
            .env("TB_STORE_TEST", folder.path())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let ready = BufReader::new(other.stdout.as_mut().unwrap())
            .lines()
            .any(|line| line.unwrap() == "ready");
        let (theirs, runs) = session_of(demo::app(), 0);
        let while_running = (
            ready,
            store.close_stale_sessions(),
            store.delete_session(&theirs.id),
        );
        other.kill().unwrap();
        other.wait().unwrap();
        assert!(while_running.0);
        assert_eq!(while_running.1.unwrap(), 0);
        assert!(while_running.2.is_err());

        assert_eq!(store.close_stale_sessions().unwrap(), 1);
        assert_eq!(store.close_stale_sessions().unwrap(), 0);
        let closed = store.session(&theirs.id).unwrap().unwrap();
        assert!(matches!(closed.session.status, SessionStatus::Failed(_)));
        assert_eq!(closed.runs.len(), 2);
        let end = runs[1].run.started_at + runs[1].run.wall_time;
        assert_eq!(closed.session.finished_at, Some(end.into()));

        let status = |store: &Store| store.session(&ours.id).unwrap().unwrap().session.status;
        assert_eq!(status(&store), SessionStatus::Running);
        ours.status = SessionStatus::Complete;
        store.save_session(&ours).unwrap();
        assert_eq!(store.close_stale_sessions().unwrap(), 0);
        assert_eq!(status(&store), SessionStatus::Complete);
        let locks = folder.path().join("runs.db-running");
        assert_eq!(locks.read_dir().unwrap().count(), 0);
    }
}
