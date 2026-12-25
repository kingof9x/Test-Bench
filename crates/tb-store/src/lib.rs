//! SQLite storage and `.tbrun` bundle import/export.

pub mod bundle;
mod csv;
pub mod files;
mod library;
mod live;
mod redact;
mod zip_file;

pub use library::SessionEntry;

use std::{
    fs,
    path::Path,
    thread,
    time::{Duration, Instant, SystemTime},
};

use rusqlite::{Connection, ErrorCode, OptionalExtension, params};
use tb_core::Run;

type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;

/// Lets one process write while others read. The setting is stored in the file. Switching needs the
/// file to itself for a moment and does not honour the busy timeout, hence the retries.
fn use_wal(db: &Connection) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match db.pragma_update_and_check(None, "journal_mode", "wal", |row| row.get(0)) {
            Ok(mode) => {
                let mode: String = mode;
                if mode != "wal" {
                    tracing::warn!(mode, "the database cannot use write-ahead logging here");
                }
                return Ok(());
            }
            Err(error)
                if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                    && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => return Err(error.into()),
        }
    }
}

/// Each entry upgrades the database by one version. Never edit one that has shipped; add another.
const MIGRATIONS: [&str; 3] = [
    "CREATE TABLE run (
        id INTEGER PRIMARY KEY,
        started_at_ms INTEGER NOT NULL,     -- Unix time
        command TEXT NOT NULL,              -- JSON array
        wall_us INTEGER NOT NULL,
        program_us INTEGER NOT NULL,
        exit_code INTEGER NOT NULL,
        source TEXT NOT NULL,               -- JSON string: cgroup, proc or job_object
        sample_hz INTEGER NOT NULL,
        cgroup_peak_bytes INTEGER,
        left_running INTEGER NOT NULL,
        own_cpu_us INTEGER NOT NULL,
        env TEXT NOT NULL,                  -- JSON object
        samples BLOB NOT NULL               -- JSON array, zstd
    ) STRICT;",
    "ALTER TABLE run RENAME COLUMN cgroup_peak_bytes TO os_peak_bytes;",
    "CREATE TABLE workload (
        id TEXT PRIMARY KEY,
        json TEXT NOT NULL
    ) STRICT;
    CREATE TABLE session (
        id TEXT PRIMARY KEY,
        started_at_ms INTEGER NOT NULL,
        running INTEGER NOT NULL,
        json TEXT NOT NULL
    ) STRICT;
    CREATE INDEX session_started ON session (started_at_ms);
    CREATE TABLE session_run (
        id TEXT PRIMARY KEY,
        session_id TEXT NOT NULL REFERENCES session (id) ON DELETE CASCADE,
        variant_id TEXT NOT NULL,
        run_order INTEGER NOT NULL,
        started_at_ms INTEGER NOT NULL,
        ok INTEGER NOT NULL,
        meta TEXT NOT NULL,                 -- JSON object
        run TEXT NOT NULL                   -- JSON object, with no samples in it
    ) STRICT;
    CREATE INDEX session_run_order ON session_run (session_id, run_order);
    CREATE INDEX session_run_variant ON session_run (variant_id, started_at_ms);
    -- Kept apart so that listing sessions never touches the bulky part.
    CREATE TABLE run_stream (
        run_id TEXT PRIMARY KEY REFERENCES session_run (id) ON DELETE CASCADE,
        samples BLOB NOT NULL,              -- JSON array, zstd
        frames BLOB                         -- JSON object, zstd
    ) STRICT;",
];

pub struct Store {
    db: Connection,
}

impl Store {
    /// Opens the database, creating the file and its folder if needed.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        let mut db = Connection::open(path)?;
        // Long enough to sit out another process that is importing a big bundle.
        db.busy_timeout(Duration::from_secs(15))?;
        use_wal(&db)?;
        db.pragma_update(None, "foreign_keys", true)?;

        // Usually there is nothing to upgrade, and then opening need not wait for a writer.
        if version(&db)? != MIGRATIONS.len() as u32 {
            let upgrade = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let Some(missing) = MIGRATIONS.get(version(&upgrade)? as usize..) else {
                return Err("the database was made by a newer version of TestIng-bench".into());
            };
            for migration in missing {
                upgrade.execute_batch(migration)?;
            }
            upgrade.pragma_update(None, "user_version", MIGRATIONS.len() as u32)?;
            upgrade.commit()?;
        }
        Ok(Self { db })
    }

    /// Returns the ID of the new run.
    pub fn add_run(&self, run: &Run) -> Result<i64> {
        let started_at = run.started_at.duration_since(SystemTime::UNIX_EPOCH)?;
        let samples = zstd::encode_all(serde_json::to_vec(&run.samples)?.as_slice(), 0)?;
        self.db.execute(
            "INSERT INTO run (started_at_ms, command, wall_us, program_us, exit_code, source,
                              sample_hz, os_peak_bytes, left_running, own_cpu_us, env, samples)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                started_at.as_millis() as i64,
                serde_json::to_string(&run.command)?,
                run.wall_time.as_micros() as i64,
                run.program_time.as_micros() as i64,
                run.exit_code,
                serde_json::to_string(&run.source)?,
                run.sample_hz,
                run.os_peak_bytes.map(|bytes| bytes as i64),
                run.left_running,
                run.own_cpu_time.as_micros() as i64,
                serde_json::to_string(&run.env)?,
                samples,
            ],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn run(&self, id: i64) -> Result<Option<Run>> {
        let mut query = self.db.prepare("SELECT * FROM run WHERE id = ?1")?;
        let run = query.query_row([id], |row| Ok(read_run(row))).optional()?;
        run.transpose()
    }
}

fn version(db: &Connection) -> rusqlite::Result<u32> {
    db.pragma_query_value(None, "user_version", |row| row.get(0))
}

fn read_run(row: &rusqlite::Row) -> Result<Run> {
    let text = |column| row.get::<_, String>(column);
    let micros = |column| {
        row.get(column)
            .map(|us: i64| Duration::from_micros(us as u64))
    };
    let samples = zstd::decode_all(row.get_ref("samples")?.as_blob()?)?;
    let started_at = Duration::from_millis(row.get::<_, i64>("started_at_ms")? as u64);
    Ok(Run {
        started_at: SystemTime::UNIX_EPOCH + started_at,
        command: serde_json::from_str(&text("command")?)?,
        wall_time: micros("wall_us")?,
        program_time: micros("program_us")?,
        exit_code: row.get("exit_code")?,
        source: serde_json::from_str(&text("source")?)?,
        sample_hz: row.get("sample_hz")?,
        samples: serde_json::from_slice(&samples)?,
        os_peak_bytes: row
            .get::<_, Option<i64>>("os_peak_bytes")?
            .map(|bytes| bytes as u64),
        left_running: row.get("left_running")?,
        own_cpu_time: micros("own_cpu_us")?,
        env: serde_json::from_str(&text("env")?)?,
    })
}

#[cfg(test)]
mod testing {
    use tb_core::{CompareInput, demo, *};

    use super::*;

    pub fn open(folder: &Path, name: &str) -> Store {
        Store::open(&folder.join(name)).unwrap()
    }

    /// A finished session around demo data, with its runs in order. Higher numbers are later.
    pub fn session_of(
        (workload, a, b): (Workload, CompareInput, CompareInput),
        number: usize,
    ) -> (Session, Vec<RunData>) {
        let started_at = workload.created_at + chrono::Duration::hours(number as i64);
        let session = Session {
            id: format!("session-{number}-{}", workload.id),
            workload_id: workload.id.clone(),
            workload_name: workload.name.clone(),
            variant_a: workload.variants[0].id.clone(),
            variant_b: Some(workload.variants[1].id.clone()),
            workload,
            protocol: Protocol::default(),
            started_at,
            finished_at: Some(started_at + chrono::Duration::minutes(40)),
            status: SessionStatus::Complete,
            machine: "example-pc".into(),
            os: Os::Windows,
            fingerprint: demo::fingerprint(),
            source: SessionSource::Local,
            notes: "A note, with \"quotes\"".into(),
        };
        let mut runs: Vec<RunData> = a.runs.into_iter().chain(b.runs).collect();
        runs.sort_by_key(|data| data.meta.order);
        assert_eq!(runs[0].meta.slot, Slot::A);
        for data in &mut runs {
            data.meta.session_id = session.id.clone();
        }
        (session, runs)
    }
}

#[cfg(test)]
mod tests {
    use tb_core::{EnvSnapshot, Sample, TreeSource};

    use super::*;

    fn example() -> Run {
        Run {
            started_at: SystemTime::UNIX_EPOCH + Duration::from_millis(1_766_000_000_123),
            command: vec!["7z".into(), "b".into(), "a \"quoted\" word".into()],
            wall_time: Duration::from_micros(1_234_567),
            program_time: Duration::from_micros(1_000_000),
            // A Windows access violation, which does not fit a positive i32.
            exit_code: 0xC000_0005_u32 as i32,
            source: TreeSource::JobObject,
            sample_hz: 10,
            samples: vec![
                Sample::default(),
                Sample {
                    at_us: 100_000,
                    cpu_user_us: 90_000,
                    private_bytes: Some(5),
                    ..Sample::default()
                },
            ],
            os_peak_bytes: Some(3 << 30),
            left_running: 2,
            own_cpu_time: Duration::from_micros(1500),
            env: EnvSnapshot {
                os: Some("Windows 11".into()),
                gpus: vec!["GPU".into()],
                ..EnvSnapshot::default()
            },
        }
    }

    #[test]
    fn a_run_survives_closing_the_database() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("new folder/runs.db");
        let id = Store::open(&path).unwrap().add_run(&example()).unwrap();

        let store = Store::open(&path).unwrap();
        assert_eq!(store.run(id).unwrap(), Some(example()));
        assert_eq!(store.run(id + 1).unwrap(), None);
    }

    #[test]
    fn a_database_from_the_first_release_is_upgraded() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("runs.db");
        let old = Connection::open(&path).unwrap();
        old.execute_batch(MIGRATIONS[0]).unwrap();
        old.pragma_update(None, "user_version", 1).unwrap();
        old.execute_batch(
            "INSERT INTO run VALUES (7, 0, '[]', 1, 1, 0, '\"proc\"', 10, 5, 0, 0, '{}', x'00');",
        )
        .unwrap();
        drop(old);
        let store = Store::open(&path).unwrap();
        assert!(store.sessions().unwrap().is_empty());
        let peak = "SELECT os_peak_bytes FROM run WHERE id = 7";
        let peak: i64 = store.db.query_row(peak, [], |row| row.get(0)).unwrap();
        assert_eq!(peak, 5);
    }

    #[test]
    fn refuses_a_database_from_the_future() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("runs.db");
        let store = Store::open(&path).unwrap();
        store.db.pragma_update(None, "user_version", 99).unwrap();
        assert!(Store::open(&path).is_err());
    }
}
