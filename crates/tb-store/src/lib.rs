//! SQLite storage and `.tbrun` bundle import/export.

use std::{
    error::Error,
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

use rusqlite::{Connection, OptionalExtension, params};
use tb_core::Run;

pub type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

/// Each entry upgrades the database by one version. Never edit one that has shipped; add another.
const MIGRATIONS: [&str; 2] = [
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
        db.busy_timeout(Duration::from_secs(5))?;

        let upgrade = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let version: u32 = upgrade.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let Some(missing) = MIGRATIONS.get(version as usize..) else {
            return Err("the database was made by a newer version of TestIng-bench".into());
        };
        for migration in missing {
            upgrade.execute_batch(migration)?;
        }
        upgrade.pragma_update(None, "user_version", MIGRATIONS.len() as u32)?;
        upgrade.commit()?;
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
    fn refuses_a_database_from_the_future() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("runs.db");
        let store = Store::open(&path).unwrap();
        store.db.pragma_update(None, "user_version", 99).unwrap();
        assert!(Store::open(&path).is_err());
    }
}
