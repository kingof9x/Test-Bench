//! Telling a session that is still running from one whose process crashed.
//!
//! The process that runs a session holds an operating system lock on a small file next to the
//! database. The system drops the lock when the process ends, however it ends, so this cannot be
//! fooled by a reused process id, a paused program or a computer that went to sleep.

use std::{
    collections::HashMap,
    fs::{self, File, TryLockError},
    io,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};

/// Held for the whole process rather than one `Store`, which may be opened and closed many times.
static HELD: Mutex<Option<HashMap<PathBuf, File>>> = Mutex::new(None);

fn held() -> MutexGuard<'static, Option<HashMap<PathBuf, File>>> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

fn lock_file(database: &Path, session: &str) -> PathBuf {
    let mut folder = database.as_os_str().to_owned();
    folder.push("-running");
    Path::new(&folder).join(format!("{}.lock", crate::zip_file::safe_name(session)))
}

/// Marks the session as run by this process.
pub fn claim(database: &Path, session: &str) -> io::Result<()> {
    let path = lock_file(database, session);
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let file = File::create(&path)?;
    file.try_lock()?;
    held().get_or_insert_default().insert(path, file);
    Ok(())
}

/// Call once the session is no longer marked as running.
pub fn release(database: &Path, session: &str) {
    let path = lock_file(database, session);
    let file = held().as_mut().and_then(|held| held.remove(&path));
    if file.is_some() {
        drop(file);
        let _ = fs::remove_file(path);
    }
}

pub fn held_here(database: &Path, session: &str) -> bool {
    let path = lock_file(database, session);
    held().as_ref().is_some_and(|held| held.contains_key(&path))
}

/// Is any process, this one included, running the session?
pub fn is_live(database: &Path, session: &str) -> bool {
    let path = lock_file(database, session);
    let file = match File::options().write(true).open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return false,
        Err(error) => {
            // Wrongly calling a session dead is worse than leaving it for later.
            tracing::warn!(%error, ?path, "cannot check whether a session is still running");
            return true;
        }
    };
    match file.try_lock() {
        Ok(()) => {
            drop(file);
            let _ = fs::remove_file(path);
            false
        }
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(error)) => {
            tracing::warn!(%error, ?path, "cannot check whether a session is still running");
            true
        }
    }
}
