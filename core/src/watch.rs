//! New installs noticed: the places the store scanners read their games from, waited on in the
//! background, so the app scans again when one changes (a game installed or removed in its
//! store) without the user pressing Rescan.
//!
//! - **The places** (`places`), each from its scanner: Steam's own `steamapps`
//!   (`libraryfolders.vdf`) and each library's (its `appmanifest_*.acf`); the Epic launcher's
//!   data folder (`installations.jsonl`) and its legacy `Manifests`; GOG Galaxy's configured
//!   library folders; the EA app's `InstallData` folder; and the registry keys of GOG, the EA app
//!   and Ubisoft Connect (`HKLM`). Xbox games (packages) and games added by hand aren't watched:
//!   Rescan still finds them.
//! - **Waiting** (`wait`): one change notification per folder (file names and writes in it, not
//!   below) and per key (names and values, below it too), plus an optional manual-reset `Stop`
//!   cancellation event, all waited on at once (at most 64), until one fires, `Stop` is signaled,
//!   or the timeout passes, after which the caller gathers the places again (a library added). A
//!   place that can't be opened is left out. Each handle has an owner that closes it.
//! - **A change** says only that something changed: a store writes its files many times while
//!   installing, so the app waits for a quiet moment before scanning.

use crate::{ea, epic, gog, steam, ubisoft};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FindCloseChangeNotification,
    FindFirstChangeNotificationW,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME,
    RegCloseKey, RegNotifyChangeKeyValue, RegOpenKeyExW,
};
use windows::Win32::System::SystemServices::MAXIMUM_WAIT_OBJECTS;
use windows::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{HSTRING, PCWSTR};

/// A place a store keeps its games' list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    Folder(PathBuf),
    /// A key under `HKEY_LOCAL_MACHINE`.
    Key(String),
}

/// What ended a wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Woke {
    Changed,
    TimedOut,
    /// Cancelled by a `Stop` signal.
    Stopped,
}

/// A manual-reset Win32 event shared between a watcher thread and its owner so shutdown wakes
/// `wait_until` immediately instead of waiting for the timeout.
#[derive(Clone)]
pub struct Stop(Arc<EventHandle>);

struct EventHandle(HANDLE);

// SAFETY: A Win32 event handle is a process-global kernel object safe to signal (`SetEvent`) and
// wait on (`WaitForSingleObject` / `WaitForMultipleObjects`) from any thread; `Drop` closes it
// once when the last `Arc` drops.
unsafe impl Send for EventHandle {}
// SAFETY: Same as `Send`: Win32 event APIs synchronize internally inside the kernel.
unsafe impl Sync for EventHandle {}

impl Drop for EventHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: handle returned by `CreateEventW`, closed once here.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

impl Stop {
    /// Creates an unsignaled cancellation handle; `None` only if the OS refuses to create an event.
    pub fn new() -> Option<Self> {
        // SAFETY: an unnamed manual-reset event, initially unsignaled, default security.
        let handle = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.ok()?;
        Some(Self(Arc::new(EventHandle(handle))))
    }

    /// Signals every thread waiting on this handle to stop immediately.
    pub fn signal(&self) {
        // SAFETY: `self.0.0` is a live event handle kept open by the `Arc`.
        let _ = unsafe { SetEvent(self.0.0) };
    }

    /// Sleeps for up to `duration`, returning `true` immediately if `signal` was called.
    pub fn wait_timeout(&self, duration: Duration) -> bool {
        let millis = u32::try_from(duration.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: `self.0.0` is a live event handle kept open by the `Arc`.
        let result = unsafe { WaitForSingleObject(self.0.0, millis) };
        result == WAIT_OBJECT_0
    }

    fn handle(&self) -> HANDLE {
        self.0.0
    }
}

/// The places the store scanners read, those on this PC. Blocking (reads Steam's library list).
pub fn places() -> Vec<Place> {
    let mut places: Vec<Place> = steam::watched_folders()
        .into_iter()
        .chain(epic::watched_folders())
        .chain(gog::watched_folders())
        .chain(ea::watched_folders())
        .filter(|folder| folder.is_dir())
        .map(Place::Folder)
        .collect();
    places.extend(
        gog::WATCHED_KEYS
            .iter()
            .chain(ea::WATCHED_KEYS)
            .chain(ubisoft::WATCHED_KEYS)
            .map(|key| Place::Key((*key).to_owned())),
    );
    places
}

/// Waits until one of `places` changes, or `timeout` passes. With none that can be opened it
/// only waits. Blocking.
pub fn wait(places: &[Place], timeout: Duration) -> Woke {
    wait_until(places, timeout, None)
}

/// Like `wait`, returning `Woke::Stopped` immediately whenever `stop` is signaled.
pub fn wait_until(places: &[Place], timeout: Duration, stop: Option<&Stop>) -> Woke {
    let max_watches = (MAXIMUM_WAIT_OBJECTS as usize).saturating_sub(usize::from(stop.is_some()));
    let watches: Vec<Watch> = places
        .iter()
        .filter_map(Watch::open)
        .take(max_watches)
        .collect();
    let millis = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
    if watches.is_empty() {
        return match stop {
            Some(stop) if stop.wait_timeout(timeout) => Woke::Stopped,
            Some(_) => Woke::TimedOut,
            None => {
                std::thread::sleep(timeout);
                Woke::TimedOut
            }
        };
    }
    let mut handles: Vec<HANDLE> = Vec::with_capacity(watches.len() + usize::from(stop.is_some()));
    if let Some(stop) = stop {
        handles.push(stop.handle());
    }
    handles.extend(watches.iter().map(Watch::handle));
    // SAFETY: `handles` holds handles that `stop` and `watches` own and keep open over the call.
    let result = unsafe { WaitForMultipleObjects(&handles, false, millis) };
    if stop.is_some() && result == WAIT_OBJECT_0 {
        Woke::Stopped
    } else if (result.0 as usize) < handles.len() {
        Woke::Changed
    } else if result == WAIT_TIMEOUT {
        Woke::TimedOut
    } else {
        // WAIT_FAILED (or an abandoned wait) returns immediately; back off so the watcher loop
        // cannot spin at 100% CPU on a broken handle, while still waking promptly on `stop`.
        let backoff = timeout.min(Duration::from_secs(5));
        match stop {
            Some(stop) if stop.wait_timeout(backoff) => Woke::Stopped,
            Some(_) => Woke::TimedOut,
            None => {
                std::thread::sleep(backoff);
                Woke::TimedOut
            }
        }
    }
}

/// An open change notification, closed when dropped.
enum Watch {
    Folder(HANDLE),
    Key { key: HKEY, event: HANDLE },
}

impl Watch {
    fn open(place: &Place) -> Option<Self> {
        match place {
            Place::Folder(folder) => {
                let path = HSTRING::from(folder.as_os_str());
                // SAFETY: a null-terminated path; the handle is owned by the `Watch` made below.
                let handle = unsafe {
                    FindFirstChangeNotificationW(
                        &path,
                        false,
                        FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE,
                    )
                };
                handle.ok().map(Watch::Folder)
            }
            Place::Key(path) => {
                let name = HSTRING::from(path.as_str());
                let mut key = HKEY::default();
                // SAFETY: a predefined key, a null-terminated name and a valid out-pointer.
                let opened =
                    unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, &name, None, KEY_NOTIFY, &mut key) };
                if opened.is_err() || key.is_invalid() {
                    return None;
                }
                // SAFETY: an unnamed manual-reset event, not signalled, default security.
                let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
                    .ok()
                    .unwrap_or_default();
                // Owned from here, so a failure below closes what is open.
                let watch = Watch::Key { key, event };
                if event.is_invalid() {
                    return None;
                }
                // SAFETY: a key opened with KEY_NOTIFY and an event, both owned by `watch`.
                let armed = unsafe {
                    RegNotifyChangeKeyValue(
                        key,
                        true,
                        REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET,
                        Some(event),
                        true,
                    )
                };
                armed.is_ok().then_some(watch)
            }
        }
    }

    fn handle(&self) -> HANDLE {
        match self {
            Watch::Folder(handle) => *handle,
            Watch::Key { event, .. } => *event,
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        match self {
            Watch::Folder(handle) => {
                // SAFETY: a handle from FindFirstChangeNotificationW, closed once.
                let _ = unsafe { FindCloseChangeNotification(*handle) };
            }
            Watch::Key { key, event } => {
                // SAFETY: a key from RegOpenKeyExW, closed once; this also ends its notification.
                let _ = unsafe { RegCloseKey(*key) };
                if !event.is_invalid() {
                    // SAFETY: an event from CreateEventW, closed once after the key.
                    let _ = unsafe { CloseHandle(*event) };
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Instant;

    #[test]
    fn a_new_file_wakes_the_wait_and_quiet_times_out() {
        let dir = std::env::temp_dir().join(format!("GM-Watch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let places = [Place::Folder(dir.clone())];

        let started = Instant::now();
        assert_eq!(wait(&places, Duration::from_millis(200)), Woke::TimedOut);
        assert!(started.elapsed() >= Duration::from_millis(150));

        let writer = {
            let file = dir.join("appmanifest_220.acf");
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                fs::write(file, b"\"AppState\" {}").unwrap();
            })
        };
        assert_eq!(wait(&places, Duration::from_secs(10)), Woke::Changed);
        writer.join().unwrap();

        // A place that doesn't exist is left out; with none, the wait only times out.
        let missing = [
            Place::Folder(dir.join("missing")),
            Place::Key(r"SOFTWARE\GM-No-Such-Key".into()),
        ];
        assert_eq!(wait(&missing, Duration::from_millis(50)), Woke::TimedOut);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn this_pcs_places_open() {
        // Read only: whatever stores this PC has, their places are listed and can be waited on.
        let places = places();
        assert_eq!(wait(&places, Duration::from_millis(10)), Woke::TimedOut);
    }

    #[test]
    fn stop_event_cancels_wait_immediately() {
        let dir = std::env::temp_dir().join(format!("GM-Watch-Stop-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let places = [Place::Folder(dir.clone())];

        // Cancelling while watching a live directory wakes immediately.
        let stop = Stop::new().unwrap();
        let trigger = stop.clone();
        let signaler = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            trigger.signal();
        });
        let started = Instant::now();
        assert_eq!(
            wait_until(&places, Duration::from_secs(10), Some(&stop)),
            Woke::Stopped
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        signaler.join().unwrap();

        // Already-signaled stop also cancels empty-places waits immediately.
        let started = Instant::now();
        assert_eq!(
            wait_until(&[], Duration::from_secs(10), Some(&stop)),
            Woke::Stopped
        );
        assert!(started.elapsed() < Duration::from_millis(200));
        assert!(stop.wait_timeout(Duration::from_secs(10)));
        fs::remove_dir_all(&dir).unwrap();
    }
}
