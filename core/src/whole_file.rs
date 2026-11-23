//! Files written whole: the JSON files (`json_file::save`, `json_file::save_cache`), the cached
//! covers and icons, and a cover the user chose. Each is written to a fresh temporary file beside
//! it, `<name>.<process>-<n>.tmp` (retrying on `AlreadyExists` across PID reuse), then renamed
//! over the file with retries on transient sharing violations (`read_with_retry` does the same for
//! readers), so a crash or a reader never sees one half written. Each write has its own temporary
//! name, so two writers (threads, or two copies of the app) never write into the same one, and
//! only the temp file created by this call is removed when the write or rename fails.
//!
//! The user's own files (`write_synced`) are flushed to the disk before the rename, so a power cut
//! just after it can't leave one empty. Caches (`write`) aren't: each flush waits for the disk, a
//! first start writes one icon and cover per game, and a lost cache file is only read again.
//!
//! A cache's prune leaves temporary files younger than ten minutes (`is_stale_temp`), as they may
//! be a write still in progress, and removes older ones.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

/// How long a temporary file may be a write in progress; older ones are leftovers.
const TEMP_AGE: Duration = Duration::from_secs(10 * 60);

/// Writes `bytes` as `file` through a temporary file of its own beside it (see the module's doc),
/// removed when the write or the rename fails. The folder must exist. For caches: nothing is
/// flushed to the disk first.
pub(crate) fn write(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_with(file, bytes, false)
}

/// Like `write`, with the temporary file flushed to the disk before the rename: for the user's
/// own files (`json_file::save`, a picture they chose).
pub(crate) fn write_synced(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_with(file, bytes, true)
}

const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_SHARING_VIOLATION: i32 = 32;

fn is_transient_sharing_error(error: &std::io::Error) -> bool {
    error.kind() == ErrorKind::PermissionDenied
        || matches!(
            error.raw_os_error(),
            Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
        )
}

/// Reads `file`, retrying briefly on Windows `ERROR_ACCESS_DENIED` / `ERROR_SHARING_VIOLATION`
/// when an AV scanner, sync client, or concurrent atomic rename briefly holds the handle.
pub(crate) fn read_with_retry(file: &Path) -> std::io::Result<Vec<u8>> {
    let mut delay = Duration::from_millis(10);
    for attempt in 0..5 {
        match fs::read(file) {
            Ok(bytes) => return Ok(bytes),
            Err(error) if attempt < 4 && is_transient_sharing_error(&error) => {
                std::thread::sleep(delay);
                delay = delay.saturating_mul(2);
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("loop returns on final attempt")
}

fn write_with(file: &Path, bytes: &[u8], synced: bool) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let base_name = file.file_name().unwrap_or_default();
    let (temp, mut out) = {
        let mut attempts = 0usize;
        loop {
            let mut name = base_name.to_os_string();
            name.push(format!(
                ".{}-{}.tmp",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let candidate = file.with_file_name(name);
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(handle) => break (candidate, handle),
                Err(error) if error.kind() == ErrorKind::AlreadyExists && attempts < 16 => {
                    attempts += 1;
                }
                Err(error) => return Err(error),
            }
        }
    };
    let written = (|| -> std::io::Result<()> {
        out.write_all(bytes)?;
        if synced {
            out.sync_all()?;
        }
        drop(out);
        rename_with_retry(&temp, file)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

/// Renames `from` over `to`, retrying briefly when Windows AV/sync tools or a concurrent reader
/// momentarily hold the destination handle (`ERROR_ACCESS_DENIED` / `ERROR_SHARING_VIOLATION`).
fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut delay = Duration::from_millis(10);
    for attempt in 0..5 {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) if attempt < 4 && !to.is_dir() && is_transient_sharing_error(&error) => {
                std::thread::sleep(delay);
                delay = delay.saturating_mul(2);
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("loop returns on final attempt")
}

/// Whether `path` is a temporary file left by an earlier write: a `.tmp` file last written more
/// than ten minutes ago. A younger one may be a write in progress.
pub(crate) fn is_stale_temp(path: &Path) -> bool {
    let is_temp = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("tmp"));
    is_temp
        && fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|at| SystemTime::now().duration_since(at).ok())
            .is_some_and(|age| age > TEMP_AGE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("GM-Whole-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn writes_use_their_own_temporary_files_and_leave_none() {
        let dir = temp_dir("write");
        let file = dir.join("sample.json");
        // Threads writing the same file at once each finish, and one of them wins.
        let writers: Vec<_> = (0..8u8)
            .map(|n| {
                let file = file.clone();
                std::thread::spawn(move || {
                    for _ in 0..20 {
                        // A rename can meet another's open file; that write only fails.
                        let _ = write(&file, &[n; 4096]);
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let bytes = fs::read(&file).unwrap();
        assert!(bytes.len() == 4096 && bytes.iter().all(|byte| *byte == bytes[0]));
        let names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names, ["sample.json"], "no temporary file is left");

        // A write that can't be renamed (the file is a folder) removes its temporary file.
        let folder = dir.join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("inside"), b"x").unwrap();
        assert!(write(&folder, b"bytes").is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_old_temporary_files_are_stale() {
        let dir = temp_dir("stale");
        let fresh = dir.join("cover.jpg.1-0.tmp");
        let old = dir.join("cover.jpg.1-1.tmp");
        let old_other = dir.join("cover.jpg");
        for path in [&fresh, &old, &old_other] {
            fs::write(path, b"x").unwrap();
        }
        let hour_ago = SystemTime::now() - Duration::from_secs(60 * 60);
        for path in [&old, &old_other] {
            let handle = fs::File::options().write(true).open(path).unwrap();
            handle.set_modified(hour_ago).unwrap();
        }
        assert!(!is_stale_temp(&fresh));
        assert!(is_stale_temp(&old));
        assert!(!is_stale_temp(&old_other), "not a temporary file");
        assert!(!is_stale_temp(&dir.join("missing.tmp")));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rename_and_read_retry_recover_from_transient_sharing_lock() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = temp_dir("sharing-retry");
        let file = dir.join("state.json");
        fs::write(&file, b"v1").unwrap();

        // Hold an exclusive handle briefly (~25 ms), then release it while `write` / `read_with_retry`
        // retries cleanly.
        let lock_path = file.clone();
        let holder = std::thread::spawn(move || {
            let guard = OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&lock_path)
                .unwrap();
            std::thread::sleep(Duration::from_millis(25));
            drop(guard);
        });
        std::thread::sleep(Duration::from_millis(5));
        write(&file, b"v2").unwrap();
        holder.join().unwrap();
        assert_eq!(read_with_retry(&file).unwrap(), b"v2");

        // An existing `<name>.<pid>-<n>.tmp` leftover must not fail or be deleted by `write`.
        let orphan = dir.join(format!("state.json.{}-0.tmp", std::process::id()));
        fs::write(&orphan, b"leftover").unwrap();
        write(&file, b"v3").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"v3");
        assert!(orphan.exists(), "must not delete pre-existing tmp file");
        fs::remove_dir_all(&dir).unwrap();
    }
}
