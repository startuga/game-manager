//! The files Game Manager keeps: the user's choices in `%APPDATA%\Game Manager` (roaming) and
//! caches in `%LOCALAPPDATA%\Game Manager` (this computer only, safe to delete). For the small JSON
//! files, a missing file reads as empty, and a file is saved whole (`whole_file`). Writers
//! serialize per file with a session-scoped Windows named mutex (`lock`), leaving no `.lock` files
//! on disk.

use crate::crypto;
use crate::error::{Error, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use windows::Win32::{
    CloseHandle, CreateMutexW, HANDLE, INFINITE, ReleaseMutex, WAIT_ABANDONED, WAIT_OBJECT_0,
    WaitForSingleObject,
};
use windows::core::HSTRING;

/// Owns a Win32 mutex handle and closes it when dropped.
struct MutexHandle(HANDLE);

impl Drop for MutexHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the handle came from `CreateMutexW`, is owned only here, and is closed once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// An OS-level session-scoped named mutex (`CreateMutexW` under `Local\`), held across
/// read-modify-write cycles so concurrent threads and separate `app.exe` processes sharing
/// `%APPDATA%\Game Manager` never clobber each other's JSON updates — with no `.lock` files on
/// disk.
pub(crate) struct FileLock(MutexHandle);

impl Drop for FileLock {
    fn drop(&mut self) {
        // SAFETY: `FileLock` is constructed only after `WaitForSingleObject` granted ownership of
        // this mutex to the current thread, and `self.0` stays open until `MutexHandle::drop`.
        let _ = unsafe { ReleaseMutex(self.0.0) };
    }
}

/// Deterministic session-local Win32 mutex name for `file`, canonically normalized across `\\?\`,
/// 8.3 short names, junctions, and Unicode case folding, and hashed so it never contains path
/// separators or exceeds `MAX_PATH`.
fn mutex_name(file: &Path) -> Result<String> {
    let key = crate::canonical_key(file);
    let digest = crypto::sha256(key.as_bytes())?;
    Ok(format!(
        "Local\\GameManager-Json-{}",
        crypto::hex(&digest[..16])
    ))
}

/// Acquires an exclusive cross-process and cross-thread lock for `file` without creating any
/// `.lock` file on disk. Released automatically on drop (or abandoned safely by Windows on crash).
pub(crate) fn lock(file: &Path) -> Result<FileLock> {
    let name = mutex_name(file)?;
    let wide = HSTRING::from(&name);
    // SAFETY: `wide` is a valid null-terminated UTF-16 string; `CreateMutexW` returns an owned
    // mutex handle (opened if it already exists) without acquiring it yet, or null on failure.
    let raw = unsafe { CreateMutexW(None, false, &wide) };
    if raw.is_null() {
        return Err(Error::windows(name)(windows::core::Error::from_thread()));
    }
    let handle = MutexHandle(raw);
    // SAFETY: `handle.0` is a valid mutex handle alive for the entire wait.
    let wait = unsafe { WaitForSingleObject(handle.0, INFINITE) };
    if wait == WAIT_OBJECT_0.0 as u32 || wait == WAIT_ABANDONED.0 as u32 {
        Ok(FileLock(handle))
    } else {
        Err(Error::windows(name)(windows::core::Error::from_thread()))
    }
}

/// `%APPDATA%\Game Manager\<name>`.
pub(crate) fn user_file(name: &str) -> Result<PathBuf> {
    let app_data = std::env::var_os("APPDATA").ok_or(Error::MissingEnvVar("APPDATA"))?;
    Ok(PathBuf::from(app_data).join("Game Manager").join(name))
}

/// `%LOCALAPPDATA%\Game Manager\<name>`: files for this computer only, such as caches.
pub(crate) fn local_file(name: &str) -> Result<PathBuf> {
    let local_app_data =
        std::env::var_os("LOCALAPPDATA").ok_or(Error::MissingEnvVar("LOCALAPPDATA"))?;
    Ok(PathBuf::from(local_app_data)
        .join("Game Manager")
        .join(name))
}

/// The file's contents, or `T::default()` when it does not exist. A file that cannot be read or
/// parsed is an error, so a caller that loads before saving never overwrites it.
pub(crate) fn load<T: DeserializeOwned + Default>(file: &Path) -> Result<T> {
    match crate::whole_file::read_with_retry(file) {
        Ok(bytes) => {
            // Some editors save UTF-8 with a byte order mark, which JSON parsers reject.
            let json = bytes.trim_prefix(b"\xEF\xBB\xBF");
            serde_json::from_slice(json).map_err(Error::json(file))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(Error::io(file)(e)),
    }
}

/// Writes `value` as indented JSON, creating the folder if needed, flushed to disk before rename
/// (for roaming user files in `%APPDATA%\Game Manager`).
pub(crate) fn save<T: Serialize>(file: &Path, value: &T) -> Result<()> {
    save_with(file, value, true)
}

/// Like `save`, without calling `sync_all()` first: for regenerable JSON caches in
/// `%LOCALAPPDATA%\Game Manager`.
pub(crate) fn save_cache<T: Serialize>(file: &Path, value: &T) -> Result<()> {
    save_with(file, value, false)
}

fn save_with<T: Serialize>(file: &Path, value: &T, synced: bool) -> Result<()> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).map_err(Error::io(dir))?;
    }
    let json = serde_json::to_vec_pretty(value).map_err(Error::json(file))?;
    if synced {
        crate::whole_file::write_synced(file, &json)
    } else {
        crate::whole_file::write(file, &json)
    }
    .map_err(Error::io(file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use std::collections::BTreeMap;

    #[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
    struct Sample {
        #[serde(default)]
        values: BTreeMap<String, u32>,
    }

    fn temp_file(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("GM-Json-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("sample.json")
    }

    #[test]
    fn missing_file_reads_as_default_and_saves_round_trip() {
        let file = temp_file("round-trip");
        assert_eq!(load::<Sample>(&file).unwrap(), Sample::default());

        let sample = Sample {
            values: BTreeMap::from([("a".to_owned(), 1)]),
        };
        save(&file, &sample).unwrap();
        assert_eq!(load::<Sample>(&file).unwrap(), sample);
        let dir = file.parent().unwrap();
        assert_eq!(
            fs::read_dir(dir).unwrap().count(),
            1,
            "no temporary file is left"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reads_files_saved_with_a_byte_order_mark() {
        let file = temp_file("bom");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, b"\xEF\xBB\xBF{ \"values\": { \"a\": 1 } }").unwrap();
        assert_eq!(
            load::<Sample>(&file).unwrap(),
            Sample {
                values: BTreeMap::from([("a".to_owned(), 1)]),
            }
        );
        fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn unparsable_file_is_an_error() {
        let file = temp_file("broken");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "{ not json").unwrap();
        let error = load::<Sample>(&file).unwrap_err();
        assert!(matches!(&error, Error::Json { path, .. } if *path == file));
        assert!(
            error.to_string().starts_with(&file.display().to_string()),
            "{error}"
        );
        fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn file_lock_serializes_concurrent_handles() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let file = temp_file("lock");
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let workers: Vec<_> = (0..6)
            .map(|_| {
                let file = file.clone();
                let active = Arc::clone(&active);
                let max_active = Arc::clone(&max_active);
                std::thread::spawn(move || {
                    for _ in 0..5 {
                        let _guard = lock(&file).unwrap();
                        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                        max_active.fetch_max(now, Ordering::SeqCst);
                        std::thread::yield_now();
                        active.fetch_sub(1, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(max_active.load(Ordering::SeqCst), 1);
        assert!(
            !file.parent().unwrap().exists(),
            "named mutex locking must not create any .lock files on disk"
        );
    }

    #[test]
    fn mutex_name_normalizes_verbatim_prefix_case_and_junctions() {
        let dir = std::env::temp_dir().join(format!("GM-Json-Canon-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let real = dir.join("Real");
        fs::create_dir_all(&real).unwrap();
        let link = dir.join("Link");
        crate::security::junction(&link, &real);

        let direct = real.join("settings.json");
        let verbatim = PathBuf::from(format!(r"\\?\{}", direct.display()));
        let upper = PathBuf::from(direct.to_string_lossy().to_uppercase());
        let through_link = link.join("settings.json");

        let expected = mutex_name(&direct).unwrap();
        assert_eq!(mutex_name(&verbatim).unwrap(), expected);
        assert_eq!(mutex_name(&upper).unwrap(), expected);
        assert_eq!(mutex_name(&through_link).unwrap(), expected);

        fs::remove_dir(&link).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}
