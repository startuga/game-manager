//! What the app's logic uses to reach beyond its state: background work, the Open dialog and the
//! window's own commands.
//!
//! - **Background work** (`spawn_background`) runs on the Windows thread pool (windows-threading).
//!   Its `Message` goes back through a channel, and `WM_WAKE` wakes the window to read it, so
//!   blocking work (disk, registry, network) never runs on the UI thread. `spawn_stream` is the
//!   same for work that sends several messages; `spawn_shell` runs Windows Shell calls
//!   (`ShellExecuteExW`, `SHOpenFolderAndSelectItems`) on a short-lived dedicated thread so they
//!   own a clean STA COM apartment without colliding with WinRT MTA on the thread pool or blocking
//!   the window's `WndProc` (e.g. during a UAC prompt).
//! - **A message later** (`after`): a window timer sends it once the time has passed ("Starting…"
//!   for a few seconds, My PC's countdown), so no pool thread waits for it.
//! - **The window's scaling** (`scale`), for pictures made at the window's own pixel size.
//! - **A quiet message** (`quiet`): one that changed nothing shown, so the shell doesn't build the
//!   view again (play tracking's look every 5 seconds).
//! - **Effects** (the Open dialog, window commands, deferred `WM_DPICHANGED` bounds (`SetBounds`),
//!   frame checks (`EnsureFrame`), and timers (`After`)) are queued and run by the message loop
//!   between messages, with no state borrowed: a modal dialog's own message loop then reaches the
//!   window normally.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::Sender;
use std::time::Duration;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Posted when background work sent a message.
pub const WM_WAKE: u32 = WM_APP + 1;

/// The window commands the title bar's buttons give, and the window's look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowCommand {
    Minimize,
    /// Maximize, or restore when maximized.
    Maximize,
    /// Restore when minimized, and come to the front.
    Show,
    Close,
    /// A dark or light frame, and Windows' backdrop (Mica) or none.
    Look(super::window::Look),
}

/// The Open dialog's options.
#[derive(Default)]
pub struct FilePicker {
    pub title: String,
    /// Display name and `*.ext` patterns, in order.
    pub filters: Vec<(String, String)>,
    pub folder: Option<PathBuf>,
}

impl FilePicker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// A filter for files with these extensions.
    pub fn filter_extensions<'a>(
        mut self,
        name: &str,
        extensions: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        let patterns: Vec<String> = extensions
            .into_iter()
            .map(|ext| format!("*.{ext}"))
            .collect();
        self.filters.push((name.to_owned(), patterns.join(";")));
        self
    }

    /// A filter for every file.
    pub fn filter_all(mut self) -> Self {
        self.filters
            .push(("All files".to_owned(), "*.*".to_owned()));
        self
    }

    /// The folder it opens in.
    pub fn folder(mut self, folder: PathBuf) -> Self {
        self.folder = Some(folder);
        self
    }

    /// Opens the dialog once the current message is handled; `then` makes the message for what
    /// was picked (`None`: cancelled).
    pub fn request<M>(
        self,
        ctx: &Ctx<M>,
        then: impl FnOnce(Result<Option<PathBuf>, String>) -> M + 'static,
    ) {
        ctx.effects
            .borrow_mut()
            .push(Effect::PickFile(self, Box::new(then)));
    }
}

/// Work for the message loop.
pub enum Effect<M> {
    PickFile(
        FilePicker,
        Box<dyn FnOnce(Result<Option<PathBuf>, String>) -> M>,
    ),
    Window(WindowCommand),
    /// Moves and resizes the window (deferred from `WM_DPICHANGED` so `SetWindowPos` runs outside
    /// `wndproc` and `WM_SIZE` reaches `Shell` cleanly).
    SetBounds {
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    },
    /// Verifies that the custom title bar frame is intact and recalculates it (`SWP_FRAMECHANGED`)
    /// only if Windows restored a native caption.
    EnsureFrame,
    /// A message to send once the time has passed.
    After(Duration, M),
}

pub struct Ctx<M> {
    /// Shared with background tasks so tasks spawned before `set_window` (during startup, and the
    /// long-lived store watcher) observe the real HWND once the window is created.
    hwnd: Arc<AtomicIsize>,
    /// The window's display scaling (1.0 at 96 DPI), kept current by the shell.
    scale: Cell<f32>,
    sender: Sender<M>,
    effects: RefCell<Vec<Effect<M>>>,
    /// The message being handled changed nothing shown (`quiet`).
    quiet: Cell<bool>,
    /// When `true` (test harness `Ctx::headless`), background tasks are recorded instead of
    /// spawned on the Windows thread pool or OS threads.
    #[cfg(test)]
    headless: bool,
    #[cfg(test)]
    background_spawns: Cell<usize>,
    #[cfg(test)]
    stream_spawns: Cell<usize>,
    #[cfg(test)]
    thread_spawns: Cell<usize>,
}

impl<M: Send + 'static> Ctx<M> {
    pub fn new(sender: Sender<M>) -> Self {
        Self {
            hwnd: Arc::new(AtomicIsize::new(0)),
            scale: Cell::new(1.0),
            sender,
            effects: RefCell::new(Vec::new()),
            quiet: Cell::new(false),
            #[cfg(test)]
            headless: false,
            #[cfg(test)]
            background_spawns: Cell::new(0),
            #[cfg(test)]
            stream_spawns: Cell::new(0),
            #[cfg(test)]
            thread_spawns: Cell::new(0),
        }
    }

    /// Creates a deterministic test context that records background spawns and effects without
    /// launching OS/pool threads or posting to a Win32 `HWND`.
    #[cfg(test)]
    pub fn headless() -> Self {
        let (sender, _rx) = std::sync::mpsc::channel();
        Self {
            headless: true,
            ..Self::new(sender)
        }
    }

    /// Returns `(background_and_shell, stream, thread)` spawns recorded since the last call,
    /// resetting them (the first count includes both `spawn_background` and `spawn_shell`).
    #[cfg(test)]
    pub fn take_spawn_counts(&self) -> (usize, usize, usize) {
        (
            self.background_spawns.replace(0),
            self.stream_spawns.replace(0),
            self.thread_spawns.replace(0),
        )
    }

    /// The window's display scaling: 1.0 at 96 DPI, 1.5 at 150%. Pictures made for the window
    /// are sized with it; `App::scale_changed` says when it changes.
    pub fn scale(&self) -> f32 {
        self.scale.get()
    }

    pub fn set_scale(&self, scale: f32) {
        self.scale.set(scale);
    }

    /// The window that background work wakes. Also wakes it once immediately so messages sent
    /// while `hwnd` was still `0` are drained right away.
    pub fn set_window(&self, hwnd: isize) {
        self.hwnd.store(hwnd, Ordering::Release);
        wake(hwnd);
    }

    /// Clears the stored HWND when the window is destroyed (`WM_DESTROY`) so background workers
    /// never post `WM_WAKE` to a destroyed or recycled handle.
    pub fn clear_window(&self) {
        self.hwnd.store(0, Ordering::Release);
    }

    /// Runs `work` on the thread pool; its message comes back to `update` on the UI thread.
    pub fn spawn_background<F>(&self, work: F)
    where
        F: FnOnce() -> M + Send + 'static,
    {
        #[cfg(test)]
        if self.headless {
            self.background_spawns.set(self.background_spawns.get() + 1);
            drop(work);
            return;
        }
        let sender = self.sender.clone();
        let hwnd = Arc::clone(&self.hwnd);
        windows_threading::submit(move || {
            if sender.send(work()).is_ok() {
                wake(hwnd.load(Ordering::Acquire));
            }
        });
    }

    /// Runs `work` on the thread pool like `spawn_background`, for work with several things to
    /// say: every message it sends comes back to `update`, in order, as it is sent (covers
    /// arriving one by one).
    pub fn spawn_stream<F>(&self, work: F)
    where
        F: FnOnce(&dyn Fn(M)) + Send + 'static,
    {
        #[cfg(test)]
        if self.headless {
            self.stream_spawns.set(self.stream_spawns.get() + 1);
            drop(work);
            return;
        }
        let sender = self.sender.clone();
        let hwnd = Arc::clone(&self.hwnd);
        windows_threading::submit(move || {
            work(&|message| {
                if sender.send(message).is_ok() {
                    wake(hwnd.load(Ordering::Acquire));
                }
            });
        });
    }

    /// Runs `work` on a short-lived dedicated thread (for Windows Shell calls such as
    /// `ShellExecuteExW` and `SHOpenFolderAndSelectItems` that need a clean STA COM apartment and
    /// must not block or re-enter the window's `WndProc` during UAC prompts).
    pub fn spawn_shell<F>(&self, work: F) -> std::io::Result<()>
    where
        F: FnOnce() -> M + Send + 'static,
    {
        #[cfg(test)]
        if self.headless {
            self.background_spawns.set(self.background_spawns.get() + 1);
            drop(work);
            return Ok(());
        }
        let sender = self.sender.clone();
        let hwnd = Arc::clone(&self.hwnd);
        std::thread::Builder::new()
            .name("shell-exec".to_owned())
            .spawn(move || {
                if sender.send(work()).is_ok() {
                    wake(hwnd.load(Ordering::Acquire));
                }
            })
            .map(|_| ())
    }

    /// Runs `work` on a thread of its own, for work that lasts as long as the window (the stores'
    /// watcher), which would hold a pool thread for good. Every message it sends comes back to
    /// `update`; sending answers `false` once the window is gone, so the work can end.
    pub fn spawn_thread<F>(&self, name: &str, work: F)
    where
        F: FnOnce(&dyn Fn(M) -> bool) + Send + 'static,
    {
        #[cfg(test)]
        if self.headless {
            self.thread_spawns.set(self.thread_spawns.get() + 1);
            drop(work);
            return;
        }
        let sender = self.sender.clone();
        let hwnd = Arc::clone(&self.hwnd);
        let _ = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                work(&|message| {
                    let sent = sender.send(message).is_ok();
                    if sent {
                        wake(hwnd.load(Ordering::Acquire));
                    }
                    sent
                });
            });
    }

    /// Sends `message` to `update` once `delay` has passed (a window timer, so no thread waits).
    pub fn after(&self, delay: Duration, message: M) {
        self.effects
            .borrow_mut()
            .push(Effect::After(delay, message));
    }

    /// Says the message being handled changed nothing the view shows, so the shell doesn't build
    /// and lay it out again (a play-tracking tick that saw nothing new, every 5 seconds, would
    /// otherwise rebuild a large library each time).
    pub fn quiet(&self) {
        self.quiet.set(true);
    }

    /// Whether the message just handled was quiet; the next one starts out loud.
    pub fn take_quiet(&self) -> bool {
        self.quiet.replace(false)
    }

    /// Minimizes, maximizes or closes the window once the current message is handled.
    pub fn window(&self, command: WindowCommand) {
        self.effects.borrow_mut().push(Effect::Window(command));
    }

    /// Queues a `SetWindowPos` move/resize to run after the current message returns.
    pub(super) fn set_bounds(&self, left: i32, top: i32, width: i32, height: i32) {
        self.effects.borrow_mut().push(Effect::SetBounds {
            left,
            top,
            width,
            height,
        });
    }

    /// Queues a frame-integrity check (`window::ensure_custom_frame`) to run after the current
    /// message returns.
    pub(super) fn ensure_frame(&self) {
        self.effects.borrow_mut().push(Effect::EnsureFrame);
    }

    /// The queued effects, to run with nothing borrowed.
    pub fn take_effects(&self) -> Vec<Effect<M>> {
        std::mem::take(&mut self.effects.borrow_mut())
    }
}

/// Wakes the window's message loop to read the channel.
pub fn wake(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    // SAFETY: posting to a window handle; if the window is gone the call fails harmlessly.
    let _ = unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_WAKE, WPARAM(0), LPARAM(0)) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn tasks_spawned_before_set_window_see_the_updated_handle() {
        let (tx, rx) = mpsc::channel();
        let ctx = Ctx::new(tx);
        let shared = Arc::clone(&ctx.hwnd);
        assert_eq!(shared.load(Ordering::Acquire), 0);
        // Spawn before `set_window`: the task still sends and sees the updated handle once set.
        let (ready_tx, ready_rx) = mpsc::channel();
        ctx.spawn_thread("test-wake", move |send| {
            let _ = ready_rx.recv();
            let _ = send(42u32);
        });
        ctx.set_window(0x1234);
        assert_eq!(shared.load(Ordering::Acquire), 0x1234);
        ready_tx.send(()).unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)), Ok(42));
    }
}
