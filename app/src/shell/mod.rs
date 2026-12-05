//! The Win32 window around the Direct2D toolkit: windows-window's HWND and message loop, and the
//! glue that turns window messages into toolkit events and app messages.
//!
//! - **The app** (`App`) is Elm-style, as it was on WinUI: `update` takes a message, `view` builds
//!   the element tree from the state. Background work and dialogs go through `Ctx`.
//! - **Each change** rebuilds the view and lays it out; pointer hover and the like only redraw.
//!   Drawing happens when something changed (no CPU at rest), or every frame while something
//!   animates (`render::Drawn::animating`), never while minimized.
//! - **Messages** reach `Shell` through windows-window's handler. The state is borrowed with
//!   `try_borrow_mut`: a message sent to the window while it is busy gets Windows' default
//!   handling. Because `windows-window` itself forwards re-entrant messages to `DefWindowProcW`
//!   while dispatching, `window::install_frame_hook` wraps `GWLP_WNDPROC` outside `windows-window`
//!   so stateless frame messages (`WM_NCCALCSIZE`, `WM_GETMINMAXINFO`, `WM_ERASEBKGND`) are always
//!   answered even during nested modal loops. After each message the caret and the IME follow the
//!   text box with the keyboard (`text_input::follow_focus`).
//! - **Live resizing** happens inside Windows' modal size loop, so `WM_SIZE` lays out and draws
//!   at once.
//! - **The title bar** is part of the view. Elements keyed `CAPTION_DRAG`, `CAPTION_MIN`,
//!   `CAPTION_MAX` and `CAPTION_CLOSE` tell `WM_NCHITTEST` where the draggable bar and the caption
//!   buttons are (`window.rs`). Over the buttons the pointer arrives as non-client messages, which
//!   are fed to the toolkit like client ones.
//! - **Keys**: `WM_KEYDOWN` goes to the text box with the keyboard first (`text_input.rs`), then
//!   becomes a toolkit key; `WM_CHAR` and the IME's messages type into the box. The Menu key and
//!   Shift+F10 arrive as a keyboard `WM_CONTEXTMENU` (`Key::Menu`, or a text box's menu).
//! - **No child windows**: text boxes are drawn like everything else, so nothing but Direct2D
//!   paints the client area.
//! - **Files dropped** on the window (`WM_DROPFILES`) go to `App::drop_files`.
//! - **Another start's request** (`WM_COPYDATA` marked by `instance::COPY_DATA_MARK`, a desktop
//!   shortcut's `play:<game id>`) goes to `App::command`. `Options::minimized` opens the window
//!   minimized and not in front (a shortcut's game takes the front); `WindowCommand::Show`
//!   brings it back.
//! - **Near the screen**: after each layout the shell works out which watched elements
//!   (`El::watch`) are on the screen or within one window height of it (`input::near_keys`).
//!   When that set changes it goes to `App::near_screen`, and the app's answer is laid out before
//!   the frame is drawn — up to two passes so newly materialized virtualized rows immediately
//!   report their inner watched tiles (`tile:<id>`) in the same frame.
//! - **UI Automation & teardown**: UIA stays lazy until `WM_GETOBJECT` asks for the root (seeded
//!   without re-entrant events via `Uia::seed`) and disconnects on `WM_DESTROY` or early loop exit
//!   alongside `Ctx::clear_window`.
//! - **Display scaling**: `Ctx::scale` holds the window's (set before the first message, and at
//!   `WM_DPICHANGED`, which defers moving/resizing via `Effect::SetBounds` outside `wndproc` so
//!   `WM_SIZE` reaches `Shell` cleanly, and calls `App::scale_changed`), for pictures the app makes
//!   at the window's pixel size (icons).
//! - **The look**: `Options::look` is given to the window before it shows, and later through
//!   `WindowCommand::Look`; the renderer leaves its frames clear while Windows' backdrop shows
//!   (`window::set_look` says when). Windows' own colours and light or dark mode changing
//!   (`WM_SETTINGCHANGE` naming "ImmersiveColorSet", `WM_DWMCOLORIZATIONCOLORCHANGED`) go to
//!   `App::look_changed`.
//! - **Efficiency mode** follows `WM_ACTIVATEAPP` (`efficiency.rs`), and so does the gamepad
//!   (`gamepad.rs`): read from `GAMEPAD_TIMER` only while the window is in front, its directions
//!   and A, B, Y going through `key` as the keyboard's do, its other buttons to `App::gamepad`.
//!   Returning from inactive to active also queues `Effect::EnsureFrame` (`window::ensure_custom_frame`,
//!   as do `WM_DISPLAYCHANGE` and `WM_DWMCOMPOSITIONCHANGED`) and calls `App::activated`.
//! - **Animated pictures** (`ui::animation`) play while the window is in front and Windows shows
//!   animations (`window::animations_shown`, followed through `WM_SETTINGCHANGE`). The window is
//!   drawn when a frame is due (`wait_for_frame`): a timer (`ANIMATION_TIMER`) wakes the loop
//!   shortly before, then it waits for the display's refreshes without drawing (`DwmFlush`), so a
//!   24-frame animation draws 24 times a second, not at the display's rate.
//! - **UI Automation**: `WM_GETOBJECT` and the actions it posts (`ui::uia`).
//!
//! Windows' message constants are `u32` in these bindings, and the app's own (`WM_WAKE`,
//! `WM_UIA_ACTION`, `WM_CAPTURE`) are `u32` too.

pub mod ctx;
pub mod dialogs;
pub mod efficiency;
pub mod gamepad;
pub mod instance;
mod text_input;
pub mod window;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT,
    TrackMouseEvent, VIRTUAL_KEY, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT,
    VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    HTCAPTION, HTCLIENT, HTCLOSE, HTMAXBUTTON, HTMINBUTTON, IDC_IBEAM, IDC_SIZEWE, KillTimer,
    LoadCursorW, SIZE_MINIMIZED, SPI_SETCLIENTAREAANIMATION, SW_SHOWMINNOACTIVE, SW_SHOWNORMAL,
    SetCursor, SetTimer, ShowWindow, WM_ACTIVATEAPP, WM_APP, WM_CAPTURECHANGED, WM_CHAR,
    WM_CONTEXTMENU, WM_COPYDATA, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_DROPFILES,
    WM_DWMCOLORIZATIONCOLORCHANGED, WM_DWMCOMPOSITIONCHANGED, WM_ERASEBKGND, WM_GETMINMAXINFO,
    WM_GETOBJECT, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_SETCONTEXT,
    WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCCALCSIZE, WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSELEAVE,
    WM_NCMOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WM_SETTINGCHANGE,
    WM_SIZE, WM_TIMER,
};
use windows_canvas::is_device_lost;
use windows_window::{Window, run_with};

use crate::ui::el::{El, Kind, Rect};
use crate::ui::input::{self, Button, Frame, Key, KeyResult, UiState};
use crate::ui::layout::{Layout, key_id};
use crate::ui::render::{Renderer, Text};
use crate::ui::theme;
use crate::ui::uia::{self, Action, Uia, WM_UIA_ACTION};
use ctx::{Ctx, Effect, WM_WAKE, WindowCommand};
use text_input::{CARET_TIMER, Clicks};
use window::hwnd;

/// Keys of the title bar's elements, which the window's hit-testing looks for.
pub const CAPTION_DRAG: &str = "caption:drag";
pub const CAPTION_MIN: &str = "caption:min";
pub const CAPTION_MAX: &str = "caption:max";
pub const CAPTION_CLOSE: &str = "caption:close";

/// The tooltip's timer.
const TOOLTIP_TIMER: usize = 1;
/// The first id of the timers `Ctx::after` sets; the shell's own are below it.
const FIRST_LATER_TIMER: usize = 1000;
/// Fires a moment after a frame dropped pictures' bitmaps: Direct2D then releases its textures
/// that went unused meanwhile (`Renderer::trim`).
const TRIM_TIMER: usize = 3;
const TRIM_DELAY_MS: u32 = 2000;
/// Fires when an animation's next frame is due (`render::Drawn::next_frame`).
const ANIMATION_TIMER: usize = 4;
/// Reads the gamepad while the window is in front (`gamepad`).
const GAMEPAD_TIMER: usize = 5;
/// Within this of an animation's next frame, the loop waits for the display's refreshes instead
/// of a timer (a timer is only good to about 16 ms).
const SOON: Duration = Duration::from_millis(20);

/// The F of Ctrl+F (its virtual-key code is its letter's).
const FIND_KEY: VIRTUAL_KEY = VIRTUAL_KEY(b'F' as u16);

/// Posted by a check script: draws the current frame into the PNG named by the
/// `GAME_MANAGER_CAPTURE` environment variable (one pixel per DIP), so a session without screen
/// capture can see the window. Nothing happens without the variable.
pub const WM_CAPTURE: u32 = WM_APP + 9;
const CAPTURE_VARIABLE: &str = "GAME_MANAGER_CAPTURE";

/// What a view knows of its window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowInfo {
    /// The client area in DIPs.
    pub size: (f32, f32),
    pub maximized: bool,
}

pub trait App: 'static {
    type Message: Clone + Send + 'static;
    fn update(&mut self, message: Self::Message, ctx: &Ctx<Self::Message>);
    fn view(&self, window: &WindowInfo) -> El<Self::Message>;
    /// Escape, when nothing of the toolkit's (a drop-down list) was open.
    fn escape(&self) -> Option<Self::Message>;
    /// Files dropped on the window; `None` when they aren't wanted now.
    fn drop_files(&self, paths: Vec<PathBuf>) -> Option<Self::Message>;
    /// The key of the text box Ctrl+F goes to, if any.
    fn search_box(&self) -> Option<&'static str> {
        None
    }
    /// The window's display scaling changed (another monitor, a new setting); `Ctx::scale` has
    /// the new one already.
    fn scale_changed(&self, _scale: f32) -> Option<Self::Message> {
        None
    }
    /// The keys of watched elements (`El::watch`) on the screen or within one window height of
    /// it, each time that set changes (scrolling, another page, a resize): the app keeps ready
    /// what they show.
    fn near_screen(&self, _keys: &HashSet<String>) -> Option<Self::Message> {
        None
    }
    /// Windows' colours or its light or dark mode changed: the app reads them again.
    fn look_changed(&self) -> Option<Self::Message> {
        None
    }
    /// The window came back to the front (`WM_ACTIVATEAPP` transitioning from inactive to active):
    /// the app can refresh external state such as NVIDIA driver profiles changed in another tool.
    fn activated(&self) -> Option<Self::Message> {
        None
    }
    /// A gamepad button that is the app's to act on (the previous or next tab, Play, Library);
    /// the pad's other buttons and its directions arrive as keys (`gamepad`).
    fn gamepad(&self, _button: gamepad::PadButton) -> Option<Self::Message> {
        None
    }
    /// Text another start of the app handed over (`instance`): `play:<game id>` from a desktop
    /// shortcut; `None` when it isn't a request the app takes.
    fn command(&self, _text: &str) -> Option<Self::Message> {
        None
    }
}

pub struct Options {
    pub title: String,
    /// The first client size, and the smallest, in DIPs.
    pub size: (f32, f32),
    pub min_size: (f32, f32),
    /// How the window looks from its first frame (the app sets its palette before `run`).
    pub look: window::Look,
    /// Opens minimized and not in front (started by a desktop shortcut to play a game).
    pub minimized: bool,
}

type State<A> = Rc<RefCell<Option<Shell<A>>>>;

/// Opens the window and runs until it closes. `make` builds the app with the context it starts
/// its first background work with.
pub fn run<A: App>(
    make: impl FnOnce(&Ctx<A::Message>) -> A,
    options: Options,
) -> windows_core::Result<()> {
    // The UI thread's apartment: single-threaded, as the Open dialog (`IFileOpenDialog`), UI
    // Automation and drag-and-drop need. It is never left: the process ends with the window.
    // SAFETY: plain COM initialization of this thread.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let (sender, receiver) = mpsc::channel();
    let ctx = Rc::new(Ctx::new(sender));
    let app = make(&ctx);
    let state: State<A> = Rc::new(RefCell::new(None));
    let handler = Rc::clone(&state);
    let min = options.min_size;
    // Per-monitor DPI awareness before anything measures (windows-window sets it too, but only
    // when creating the window, after the first size below is worked out).
    // SAFETY: a process-wide setting, made before any window exists.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    // SAFETY: a plain query; the first size uses the system's DPI until the window has its own.
    let scale = unsafe { GetDpiForSystem() } as f32 / 96.0;
    let ui_scale_percent = Rc::new(Cell::new(options.look.ui_scale_percent));
    let route_ui_scale = Rc::clone(&ui_scale_percent);
    let window = Window::new(&options.title)
        .client_size(
            (options.size.0 * scale) as i32,
            (options.size.1 * scale) as i32,
        )
        // Everything is drawn through DirectComposition: no GDI surface under it (it would show
        // where frames are clear, in place of Mica).
        .no_redirection_bitmap()
        .visible(false)
        .on_message(move |hwnd, message, wparam, lparam| {
            route(
                &handler,
                hwnd as isize,
                message,
                wparam,
                lparam,
                min,
                &route_ui_scale,
            )
        })
        .create()?;
    let handle = window.hwnd() as isize;
    ctx.set_window(handle);
    // Before any message reaches `update`: the app sizes its pictures with it.
    ctx.set_scale(window::dpi(handle) as f32 * options.look.ui_scale() / 96.0);
    window::install_frame_hook(handle, min, options.look.ui_scale_percent);
    window::setup(handle);
    let transparent = window::set_look(handle, options.look);
    // SAFETY: our window accepts files dropped from Explorer.
    unsafe { DragAcceptFiles(hwnd(handle), true) };
    let mut shell = Shell::new(app, Rc::clone(&ctx), receiver, handle, options.look);
    shell.transparent = transparent;
    *state.borrow_mut() = Some(shell);
    let show = if options.minimized {
        SW_SHOWMINNOACTIVE
    } else {
        SW_SHOWNORMAL
    };
    // SAFETY: shows our window.
    let _ = unsafe { ShowWindow(hwnd(handle), show) };

    let result = run_with(|| {
        // Effects run with nothing borrowed: a dialog's own loop reaches the window normally.
        for effect in ctx.take_effects() {
            match effect {
                Effect::PickFile(picker, then) => {
                    let message = then(dialogs::pick_file(handle, &picker));
                    if let Some(shell) = state.borrow_mut().as_mut() {
                        shell.dispatch(message);
                    }
                }
                Effect::Window(WindowCommand::Look(look)) => {
                    let (previous, was_transparent) = state
                        .borrow()
                        .as_ref()
                        .map_or((None, false), |shell| (Some(shell.look), shell.transparent));
                    ui_scale_percent.set(look.ui_scale_percent);
                    window::set_frame_ui_scale(look.ui_scale_percent);
                    let transparent = window::apply_look(handle, previous, look, was_transparent);
                    let grew_scale = {
                        let mut guard = state.borrow_mut();
                        guard.as_mut().and_then(|shell| {
                            let prev_scale = shell.look.ui_scale_percent;
                            shell.apply_look(look, transparent);
                            (look.ui_scale_percent > prev_scale).then(|| shell.scale())
                        })
                    };
                    // Run outside `state.borrow_mut()` so synchronous WM_GETMINMAXINFO / WM_SIZE
                    // updates `shell.size` cleanly.
                    if let Some(effective_scale) = grew_scale {
                        window::enforce_min_size(handle, min, effective_scale);
                    }
                }
                Effect::Window(command) => window::command(handle, command),
                Effect::SetBounds {
                    left,
                    top,
                    width,
                    height,
                } => window::set_bounds(handle, left, top, width, height),
                Effect::EnsureFrame => window::ensure_custom_frame(handle),
                Effect::After(delay, message) => {
                    if let Some(shell) = state.borrow_mut().as_mut() {
                        shell.after(delay, message);
                    }
                }
            }
        }
        let mut guard = state.borrow_mut();
        let Some(shell) = guard.as_mut() else {
            return Ok(false);
        };
        shell.drain();
        shell.render()
    });
    // Disconnect UIA providers even if the message loop exited early on error before WM_DESTROY.
    if let Some(shell) = state.borrow().as_ref()
        && shell.uia.is_active()
    {
        shell.uia.disconnect(shell.hwnd);
    }
    // The renderer's swap chain goes before the window.
    state.borrow_mut().take();
    drop(window);
    result
}

/// Every window message reaching `windows-window`: the stateless frame arms act as a pre-hook /
/// fallback path behind `window::install_frame_hook`, then the shell's own messages.
fn route<A: App>(
    state: &State<A>,
    handle: isize,
    message: u32,
    wparam: usize,
    lparam: isize,
    min: (f32, f32),
    ui_scale_percent: &Cell<u16>,
) -> Option<isize> {
    match message {
        WM_NCCALCSIZE => {
            // SAFETY: `wparam`/`lparam` are the live `WM_NCCALCSIZE` payload from Windows.
            return unsafe { window::nc_calc_size(handle, wparam, lparam) };
        }
        WM_GETMINMAXINFO => {
            let ui_scale = f32::from(ui_scale_percent.get().clamp(50, 200)) / 100.0;
            let scale = window::dpi(handle) as f32 * ui_scale / 96.0;
            // SAFETY: `lparam` is the live `MINMAXINFO` pointer of this `WM_GETMINMAXINFO`.
            unsafe { window::min_size(lparam, min, scale) };
            return Some(0);
        }
        WM_ERASEBKGND => return Some(1),
        _ => {}
    }
    let Ok(mut guard) = state.try_borrow_mut() else {
        return None;
    };
    let shell = guard.as_mut()?;
    let result = shell.message(message, wparam, lparam);
    shell.follow_focus();
    result
}

struct Shell<A: App> {
    app: A,
    ctx: Rc<Ctx<A::Message>>,
    receiver: Receiver<A::Message>,
    hwnd: isize,
    ui: UiState,
    text: Text,
    frame: Option<Frame<A::Message>>,
    renderer: Option<Renderer>,
    uia: Uia,
    dpi: u32,
    /// Last applied window look (used to diff DWM attributes and track `ui_scale_percent`).
    look: window::Look,
    /// The client area in pixels.
    size: (u32, u32),
    /// The view must be built and laid out again.
    stale: bool,
    /// The frame must be drawn again.
    redraw: bool,
    minimized: bool,
    /// The window is in front (`WM_ACTIVATEAPP`), and Windows shows animations: animated
    /// pictures play.
    in_front: bool,
    /// The gamepad, read while the window is in front.
    gamepad: gamepad::Gamepad,
    animations_shown: bool,
    /// When an animation's next frame is due.
    frame_due: Option<Instant>,
    tracking: bool,
    /// The text box a dialog opened with (its first control), given the keyboard once.
    dialog_edit: Option<u64>,
    /// The watched elements near the screen, as the app last heard them (`App::near_screen`).
    near: HashSet<String>,
    /// The window has the keyboard focus (the caret blinks only then).
    window_focused: bool,
    /// The text box whose caret blinks and for which the IME is on.
    caret_box: Option<u64>,
    /// A high surrogate from `WM_CHAR`, waiting for its pair.
    high_surrogate: Option<u16>,
    /// The last press, for double- and triple-clicks in text boxes.
    last_click: Option<Clicks>,
    /// Messages waiting for their timer (`Ctx::after`), by timer id.
    later: HashMap<usize, A::Message>,
    /// The next such timer's id.
    next_later: usize,
    /// Windows' backdrop shows behind the window: frames leave it clear.
    transparent: bool,
    /// True while our window holds Win32 mouse capture (`SetCapture`).
    has_capture: bool,
}

/// `WM_SETTINGCHANGE`'s setting is "ImmersiveColorSet": Windows' colours or light or dark mode.
fn names_colors(lparam: isize) -> bool {
    if lparam == 0 {
        return false;
    }
    let name = windows_core::PCWSTR(lparam as *const u16);
    // SAFETY: a non-null `lparam` of `WM_SETTINGCHANGE` is a null-terminated string Windows keeps
    // for the message's handling.
    unsafe { name.to_string() }.is_ok_and(|name| name == "ImmersiveColorSet")
}

fn low(value: isize) -> i32 {
    i32::from(value as i16)
}

fn high(value: isize) -> i32 {
    i32::from((value >> 16) as i16)
}

impl<A: App> Shell<A> {
    fn new(
        app: A,
        ctx: Rc<Ctx<A::Message>>,
        receiver: Receiver<A::Message>,
        handle: isize,
        look: window::Look,
    ) -> Self {
        Self {
            app,
            ctx,
            receiver,
            hwnd: handle,
            ui: UiState::default(),
            text: Text::new(),
            frame: None,
            renderer: None,
            uia: Uia::new(handle),
            dpi: window::dpi(handle),
            look,
            size: (0, 0),
            stale: true,
            redraw: true,
            minimized: false,
            in_front: true,
            gamepad: gamepad::Gamepad::default(),
            animations_shown: window::animations_shown(),
            frame_due: None,
            tracking: false,
            dialog_edit: None,
            near: HashSet::new(),
            window_focused: false,
            caret_box: None,
            high_surrogate: None,
            last_click: None,
            later: HashMap::new(),
            transparent: false,
            has_capture: false,
            next_later: FIRST_LATER_TIMER,
        }
    }

    /// Reads the gamepad while the window is in front, as often as `Gamepad::interval` says;
    /// stops, forgetting what was held, when it isn't.
    fn follow_gamepad(&mut self) {
        if self.in_front {
            let ms = u32::try_from(self.gamepad.interval().as_millis()).unwrap_or(u32::MAX);
            // SAFETY: our own window's timer, set again with the new interval.
            let _ = unsafe { SetTimer(Some(hwnd(self.hwnd)), GAMEPAD_TIMER, ms, None) };
        } else {
            // SAFETY: stops our own timer.
            let _ = unsafe { KillTimer(Some(hwnd(self.hwnd)), GAMEPAD_TIMER) };
            self.gamepad.forget();
        }
    }

    /// Sends `message` to the app once `delay` has passed, through a one-shot window timer.
    fn after(&mut self, delay: Duration, message: A::Message) {
        let id = self.next_later;
        self.next_later = self.next_later.wrapping_add(1).max(FIRST_LATER_TIMER);
        let ms = u32::try_from(delay.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: a timer on our own window; its id is ours alone.
        let set = unsafe { SetTimer(Some(hwnd(self.hwnd)), id, ms, None) };
        if set != 0 {
            self.later.insert(id, message);
        }
    }

    /// Monitor DPI scaled by the user's Interface scale choice (`UiScale`).
    fn effective_dpi(&self) -> f32 {
        self.dpi as f32 * self.look.ui_scale()
    }

    fn scale(&self) -> f32 {
        self.effective_dpi() / 96.0
    }

    /// Client pixels to DIPs.
    fn dips(&self, x: i32, y: i32) -> (f32, f32) {
        (x as f32 / self.scale(), y as f32 / self.scale())
    }

    fn dispatch(&mut self, message: A::Message) {
        self.app.update(message, &self.ctx);
        // A quiet message (`Ctx::quiet`) changed nothing shown: the view isn't built again.
        if !self.ctx.take_quiet() {
            self.stale = true;
        }
    }

    fn dispatch_some(&mut self, message: Option<A::Message>) {
        if let Some(message) = message {
            self.dispatch(message);
        }
    }

    /// Messages from background work.
    fn drain(&mut self) {
        while let Ok(message) = self.receiver.try_recv() {
            self.dispatch(message);
        }
    }

    /// Builds the view and lays it out; keeps the text boxes in step and refreshes UI Automation.
    fn layout(&mut self) {
        self.text.next_frame();
        let size = self.dips(self.size.0 as i32, self.size.1 as i32);
        let info = WindowInfo {
            size,
            maximized: window::is_maximized(self.hwnd),
        };
        let root = self.app.view(&info);
        let rect = Rect::new(0.0, 0.0, size.0, size.1);
        self.ui.window = rect;
        let placed = Layout::new(&self.text, &self.ui.scroll).place(&root, rect);
        let frame = Frame { root, placed };
        self.ui.forget_missing(&frame);
        self.ui.follow_menu(&frame);
        self.ui.sync_edits(&frame);
        // A dialog whose first control is a text box (Rename, Add a game) gives it the keyboard
        // as it opens, its text selected.
        let dialog_edit = frame
            .modal_layer()
            .and_then(|_| frame.focusables().first().copied())
            .filter(|id| {
                frame
                    .find(*id)
                    .is_some_and(|hit| matches!(hit.el.kind, Kind::Edit { .. }))
            });
        if dialog_edit != self.dialog_edit {
            self.dialog_edit = dialog_edit;
            if let Some(id) = dialog_edit {
                self.select_all_in(id);
            }
        }
        self.frame = Some(frame);
        self.fit_edits();
        self.stale = false;
        self.redraw = true;
        self.refresh_uia();
    }

    /// Tells the app when the watched elements near the screen have changed, and lays out its
    /// answer at once when it marked the view stale, so the frame about to be drawn shows it. Runs
    /// up to two passes so newly materialized virtualized rows immediately report their inner
    /// watched tiles (`tile:<id>`) in the same frame.
    fn follow_near(&mut self) {
        for _ in 0..2 {
            let Some(frame) = &self.frame else {
                return;
            };
            let near = input::near_keys(frame, self.ui.window);
            if near == self.near {
                return;
            }
            let message = self.app.near_screen(&near);
            self.near = near;
            if let Some(message) = message {
                self.dispatch(message);
                if self.stale {
                    self.layout();
                    continue;
                }
            }
            break;
        }
    }

    fn uia_tree(&self) -> Option<uia::AccessTree> {
        let frame = self.frame.as_ref()?;
        let mut tree = uia::snapshot(frame, self.ui.focus, self.ui.open_dropdown);
        tree.scale = self.scale();
        let origin = window::client_origin(self.hwnd);
        tree.origin = (origin.0 as f32, origin.1 as f32);
        Some(tree)
    }

    fn refresh_uia(&self) {
        if !self.uia.is_active() {
            return;
        }
        if let Some(tree) = self.uia_tree() {
            self.uia.update(tree);
        }
    }

    /// Populates the initial UIA snapshot during `WM_GETOBJECT` without raising re-entrant
    /// automation events.
    fn seed_uia(&self) {
        if let Some(tree) = self.uia_tree() {
            self.uia.seed(tree);
        }
    }

    /// Updates cached look, backdrop transparency, and logical UI scale from `WindowCommand::Look`.
    fn apply_look(&mut self, look: window::Look, transparent: bool) {
        let prev_scale = self.look.ui_scale_percent;
        self.look = look;
        if self.transparent != transparent {
            self.transparent = transparent;
            if let Some(renderer) = &mut self.renderer {
                renderer.set_transparent(transparent);
            }
        }
        if prev_scale != look.ui_scale_percent {
            self.ctx.set_scale(self.scale());
            let message = self.app.scale_changed(self.scale());
            self.dispatch_some(message);
            self.stale = true;
        }
        self.redraw = true;
    }

    /// Lays out and draws what changed. Returns whether to draw again at once (animation).
    fn render(&mut self) -> windows_core::Result<bool> {
        if self.minimized || self.size.0 == 0 || self.size.1 == 0 {
            return Ok(false);
        }
        if self.stale || self.frame.is_none() {
            self.layout();
            self.follow_near();
        }
        if !self.redraw
            && let Some(keep_going) = self.wait_for_frame()
        {
            return Ok(keep_going);
        }
        if !self.redraw {
            return Ok(false);
        }
        if self.renderer.is_none() {
            // SAFETY: the shell, which owns the renderer, is dropped before the window (`run`).
            let renderer = unsafe {
                Renderer::new(
                    self.hwnd,
                    self.size.0,
                    self.size.1,
                    self.effective_dpi(),
                    self.transparent,
                )
            }?;
            let mut renderer = renderer;
            renderer.set_play(self.in_front && self.animations_shown);
            self.renderer = Some(renderer);
        }
        let dpi = self.effective_dpi();
        let (Some(renderer), Some(frame)) = (self.renderer.as_mut(), self.frame.as_ref()) else {
            return Ok(false);
        };
        if let Err(error) = renderer.resize(self.size.0, self.size.1, dpi) {
            if is_device_lost(error.code()) {
                self.renderer = None;
                self.redraw = true;
                return Ok(true);
            }
            return Err(error);
        }
        let drawn = match renderer.draw(frame, &self.ui, &self.text) {
            Ok(drawn) => drawn,
            Err(error) if is_device_lost(error.code()) => {
                self.renderer = None;
                self.redraw = true;
                return Ok(true);
            }
            Err(error) => return Err(error),
        };
        // An animation's next frame is waited for (`wait_for_frame`).
        self.frame_due = drawn.next_frame.map(|next| Instant::now() + next);
        let animating = drawn.animating || self.frame_due.is_some();
        self.redraw = drawn.animating;
        if drawn.dropped {
            // SAFETY: a timer on our own window; the same id restarts a running one.
            unsafe { SetTimer(Some(hwnd(self.hwnd)), TRIM_TIMER, TRIM_DELAY_MS, None) };
        }
        if !drawn.presented {
            // The device was lost: a new one draws the next frame.
            self.renderer = None;
            self.redraw = true;
            return Ok(true);
        }
        Ok(animating)
    }

    /// Waits for the animation frame due at `frame_due`: `None` when there is none, or it is due
    /// (`redraw` is then set). Within `SOON` of it, waits for the display's next refresh without
    /// drawing (`DwmFlush`) and asks to be called again (`Some(true)`); earlier, sets a timer for
    /// then and lets the loop sleep (`Some(false)`).
    fn wait_for_frame(&mut self) -> Option<bool> {
        let due = self.frame_due?;
        let now = Instant::now();
        if now >= due {
            self.redraw = true;
            return None;
        }
        let left = due - now;
        if left <= SOON {
            // SAFETY: takes nothing; it returns once the compositor has shown its next frame.
            if unsafe { DwmFlush() }.is_ok() {
                return Some(true);
            }
            // DWM unavailable (RDP disconnect, locked workstation): fall back to a timer instead
            // of spinning at 100% CPU for the whole `SOON` window.
            let ms = u32::try_from(left.as_millis()).unwrap_or(u32::MAX).max(1);
            // SAFETY: a timer on our own window; the same id restarts a running one.
            unsafe { SetTimer(Some(hwnd(self.hwnd)), ANIMATION_TIMER, ms, None) };
            return Some(false);
        }
        let ms = u32::try_from((left - SOON).as_millis())
            .unwrap_or(u32::MAX)
            .max(1);
        // SAFETY: a timer on our own window; the same id restarts a running one.
        unsafe { SetTimer(Some(hwnd(self.hwnd)), ANIMATION_TIMER, ms, None) };
        Some(false)
    }

    /// Animated pictures play, or keep still, as `in_front` and `animations_shown` now say.
    fn follow_play(&mut self) {
        let play = self.in_front && self.animations_shown;
        if let Some(renderer) = &mut self.renderer {
            renderer.set_play(play);
        }
        self.redraw = true;
    }

    fn message(&mut self, message: u32, wparam: usize, lparam: isize) -> Option<isize> {
        match message {
            WM_WAKE => {
                self.drain();
                Some(0)
            }
            WM_SIZE => {
                self.minimized = wparam == SIZE_MINIMIZED as usize;
                if self.minimized {
                    efficiency::trim();
                    return Some(0);
                }
                self.size = ((lparam & 0xFFFF) as u32, ((lparam >> 16) & 0xFFFF) as u32);
                // Inside Windows' size loop the message loop doesn't run: draw now.
                self.stale = true;
                let _ = self.render();
                Some(0)
            }
            WM_DPICHANGED => {
                self.dpi = (wparam & 0xFFFF) as u32;
                // SAFETY: `lparam` is this `WM_DPICHANGED`'s suggested `RECT` pointer.
                if let Some((left, top, width, height)) = unsafe { window::dpi_rect(lparam) } {
                    self.ctx.set_bounds(left, top, width, height);
                }
                self.stale = true;
                // Pictures made for the old pixel size are made again.
                self.ctx.set_scale(self.scale());
                let message = self.app.scale_changed(self.scale());
                self.dispatch_some(message);
                Some(0)
            }
            WM_ACTIVATEAPP => {
                let was_in_front = self.in_front;
                efficiency::set(wparam == 0);
                self.in_front = wparam != 0;
                self.follow_play();
                self.follow_gamepad();
                if self.in_front && !was_in_front {
                    self.ctx.ensure_frame();
                    let message = self.app.activated();
                    self.dispatch_some(message);
                }
                None
            }
            WM_DISPLAYCHANGE | WM_DWMCOMPOSITIONCHANGED => {
                self.ctx.ensure_frame();
                None
            }
            WM_SETTINGCHANGE if wparam == SPI_SETCLIENTAREAANIMATION.0 as usize => {
                self.animations_shown = window::animations_shown();
                self.follow_play();
                None
            }
            WM_SETTINGCHANGE if names_colors(lparam) => {
                let message = self.app.look_changed();
                self.dispatch_some(message);
                Some(0)
            }
            WM_DWMCOLORIZATIONCOLORCHANGED => {
                let message = self.app.look_changed();
                self.dispatch_some(message);
                Some(0)
            }
            WM_SETFOCUS | WM_KILLFOCUS => {
                self.window_focused = message == WM_SETFOCUS;
                if !self.window_focused && self.ui.edit_menu.take().is_some() {
                    self.redraw = true;
                }
                None
            }
            WM_MOUSEMOVE => {
                self.track_leave(false);
                let (x, y) = self.dips(low(lparam), high(lparam));
                if !self.edit_menu_move(x, y) {
                    self.pointer_move(x, y);
                    self.edit_drag(x);
                }
                Some(0)
            }
            WM_MOUSELEAVE | WM_NCMOUSELEAVE => {
                self.tracking = false;
                self.redraw |= self.ui.pointer_leave();
                None
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
                // SAFETY: the keyboard comes to our own window.
                let _ = unsafe { SetFocus(Some(hwnd(self.hwnd))) };
                // SAFETY: capturing the pointer for our own window until the button is released.
                let _ = unsafe { SetCapture(hwnd(self.hwnd)) };
                self.has_capture = true;
                let (x, y) = self.dips(low(lparam), high(lparam));
                if self.edit_menu_press(x, y) {
                    return Some(0);
                }
                let button = if message == WM_LBUTTONDOWN {
                    Button::Left
                } else {
                    Button::Right
                };
                self.pointer_down(x, y, button);
                if button == Button::Left {
                    self.edit_press(x, y);
                }
                Some(0)
            }
            WM_LBUTTONUP | WM_RBUTTONUP => {
                if self.has_capture {
                    self.has_capture = false;
                    // SAFETY: releases the capture taken on the button's press.
                    let _ = unsafe { ReleaseCapture() };
                }
                let (x, y) = self.dips(low(lparam), high(lparam));
                self.ui.selecting = None;
                if self.edit_menu_release(x, y) {
                    return Some(0);
                }
                let button = if message == WM_LBUTTONUP {
                    Button::Left
                } else {
                    Button::Right
                };
                // A right-click on a text box opens its menu, and gives it the keyboard.
                if button == Button::Right
                    && let Some(id) = self.edit_at(x, y)
                {
                    self.ui.pressed = None;
                    self.ui.focus = Some(id);
                    self.ui.focus_visible = false;
                    self.open_edit_menu(id, (x, y));
                    return Some(0);
                }
                self.pointer_up(x, y, button);
                Some(0)
            }
            WM_CAPTURECHANGED => {
                self.has_capture = false;
                if self.ui.cancel_capture() {
                    self.redraw = true;
                }
                None
            }
            WM_MOUSEWHEEL => {
                let (px, py) = window::client_point(self.hwnd, lparam);
                let (x, y) = self.dips(px, py);
                let notches = f32::from((wparam >> 16) as i16) / 120.0;
                let frame = self.frame.as_ref()?;
                if self.ui.wheel(frame, x, y, notches) {
                    self.stale = true;
                }
                Some(0)
            }
            WM_TIMER if wparam == CARET_TIMER => {
                self.blink();
                Some(0)
            }
            WM_TIMER if wparam == ANIMATION_TIMER => {
                // SAFETY: stops our own timer; `wait_for_frame`, after this message, takes over.
                let _ = unsafe { KillTimer(Some(hwnd(self.hwnd)), ANIMATION_TIMER) };
                Some(0)
            }
            WM_TIMER if wparam == GAMEPAD_TIMER => {
                let before = self.gamepad.interval();
                for press in self.gamepad.poll(Instant::now()) {
                    match press {
                        gamepad::Press::Key(key) => self.key(key),
                        gamepad::Press::Button(button) => {
                            let message = self.app.gamepad(button);
                            self.dispatch_some(message);
                        }
                    }
                }
                // Found or lost a pad: polled faster or slower from now on.
                if self.gamepad.interval() != before {
                    self.follow_gamepad();
                }
                Some(0)
            }
            WM_TIMER if wparam == TRIM_TIMER => {
                // SAFETY: stops our own timer.
                let _ = unsafe { KillTimer(Some(hwnd(self.hwnd)), TRIM_TIMER) };
                if let Some(renderer) = &self.renderer {
                    renderer.trim(TRIM_DELAY_MS / 2);
                }
                Some(0)
            }
            WM_TIMER if self.later.contains_key(&wparam) => {
                // SAFETY: stops our own one-shot timer.
                let _ = unsafe { KillTimer(Some(hwnd(self.hwnd)), wparam) };
                if let Some(message) = self.later.remove(&wparam) {
                    self.dispatch(message);
                }
                Some(0)
            }
            WM_TIMER if wparam == TOOLTIP_TIMER => {
                // SAFETY: stops our own timer.
                let _ = unsafe { KillTimer(Some(hwnd(self.hwnd)), TOOLTIP_TIMER) };
                self.redraw |= self.ui.show_tooltip();
                Some(0)
            }
            WM_KEYDOWN if self.edit_menu_key_down(VIRTUAL_KEY(wparam as u16)) => Some(0),
            WM_KEYDOWN if VIRTUAL_KEY(wparam as u16) == FIND_KEY && self.control() => {
                self.focus_search();
                Some(0)
            }
            WM_KEYDOWN if self.edit_key(VIRTUAL_KEY(wparam as u16)) => Some(0),
            WM_KEYDOWN => {
                let key = key_of(VIRTUAL_KEY(wparam as u16), self.shift())?;
                self.key(key);
                Some(0)
            }
            WM_CHAR if self.edit_char(wparam as u16) => Some(0),
            // The Menu key and Shift+F10 reach us from Windows' default handling as a
            // `WM_CONTEXTMENU` at (-1, -1); a right-click is handled at `WM_RBUTTONUP`.
            WM_CONTEXTMENU if lparam as i32 == -1 => {
                if !self.edit_menu_key() {
                    self.key(Key::Menu);
                }
                Some(0)
            }
            WM_IME_SETCONTEXT => Some(self.ime_set_context(wparam, lparam)),
            WM_IME_STARTCOMPOSITION => {
                self.ime_place();
                Some(0)
            }
            WM_IME_COMPOSITION => {
                self.ime_composition(lparam);
                Some(0)
            }
            WM_IME_ENDCOMPOSITION => {
                self.ime_end();
                Some(0)
            }
            // Another start's request (`instance::hand_over`).
            WM_COPYDATA => {
                // SAFETY: `lparam` is this WM_COPYDATA's COPYDATASTRUCT, live while it is handled.
                let text = unsafe { instance::handed_over(lparam) };
                let message = text.and_then(|text| self.app.command(&text));
                let taken = message.is_some();
                self.dispatch_some(message);
                Some(isize::from(taken))
            }
            WM_DROPFILES => {
                let paths = dropped_paths(wparam);
                let message = self.app.drop_files(paths);
                self.dispatch_some(message);
                Some(0)
            }
            WM_NCHITTEST => Some(self.hit_test(wparam, lparam)),
            WM_SETCURSOR if (lparam & 0xFFFF) as u32 == HTCLIENT => self.set_cursor(),
            WM_NCMOUSEMOVE if is_caption_button(wparam) => {
                self.track_leave(true);
                let (px, py) = window::client_point(self.hwnd, lparam);
                let (x, y) = self.dips(px, py);
                self.pointer_move(x, y);
                Some(0)
            }
            WM_NCMOUSEMOVE => {
                self.redraw |= self.ui.pointer_leave();
                None
            }
            WM_NCLBUTTONDOWN if is_caption_button(wparam) => {
                let (px, py) = window::client_point(self.hwnd, lparam);
                let (x, y) = self.dips(px, py);
                self.pointer_down(x, y, Button::Left);
                Some(0)
            }
            WM_NCLBUTTONUP if is_caption_button(wparam) => {
                let (px, py) = window::client_point(self.hwnd, lparam);
                let (x, y) = self.dips(px, py);
                self.pointer_up(x, y, Button::Left);
                Some(0)
            }
            WM_CAPTURE => {
                self.capture();
                Some(0)
            }
            WM_GETOBJECT => {
                if Uia::is_root_request(lparam) && !self.uia.is_active() {
                    self.uia.activate();
                    self.seed_uia();
                }
                self.uia.get_object(self.hwnd, wparam, lparam)
            }
            WM_DESTROY => {
                self.ctx.clear_window();
                self.uia.disconnect(self.hwnd);
                None
            }
            WM_UIA_ACTION => {
                if let Some(action) = Action::from_wparam(wparam) {
                    self.uia_action(action, lparam as u64, (wparam >> 8) as u32);
                }
                Some(0)
            }
            _ => None,
        }
    }

    /// `WM_CAPTURE`: the current frame as a PNG, for checks.
    fn capture(&mut self) {
        let Some(path) = std::env::var_os(CAPTURE_VARIABLE) else {
            return;
        };
        if self.stale || self.frame.is_none() {
            self.layout();
            self.follow_near();
        }
        let (Some(renderer), Some(frame)) = (self.renderer.as_mut(), self.frame.as_ref()) else {
            return;
        };
        if let Ok((width, height, pixels)) = renderer.capture(frame, &self.ui, &self.text) {
            let _ = crate::ui::image::save_png(&pixels, width, height, std::path::Path::new(&path));
        }
    }

    fn shift(&self) -> bool {
        // SAFETY: a plain query of the keyboard state.
        let state = unsafe { GetKeyState(i32::from(VK_SHIFT.0)) };
        state < 0
    }

    fn control(&self) -> bool {
        // SAFETY: a plain query of the keyboard state.
        let state = unsafe { GetKeyState(i32::from(VK_CONTROL.0)) };
        state < 0
    }

    /// Ctrl+F: the app's search box takes the keyboard, its text selected.
    fn focus_search(&mut self) {
        let Some(key) = self.app.search_box() else {
            return;
        };
        self.ui.edit_menu = None;
        self.select_all_in(key_id(key));
    }

    /// Text box `id` takes the keyboard with its text selected, so typing replaces it.
    fn select_all_in(&mut self, id: u64) {
        let Some(state) = self.ui.edits.get_mut(&id) else {
            return;
        };
        state.edit.select_all();
        self.ui.focus = Some(id);
        self.ui.focus_visible = false;
        self.fit_edit(id);
        self.restart_caret();
    }

    /// Asks for `WM_MOUSELEAVE` (or `WM_NCMOUSELEAVE` over the caption buttons).
    fn track_leave(&mut self, non_client: bool) {
        if self.tracking && !non_client {
            return;
        }
        let flags = if non_client {
            TME_LEAVE | TME_NONCLIENT
        } else {
            TME_LEAVE
        };
        let mut track = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: flags,
            hwndTrack: hwnd(self.hwnd),
            dwHoverTime: 0,
        };
        // SAFETY: `track` is a valid, sized structure for our own window.
        let _ = unsafe { TrackMouseEvent(&mut track) };
        self.tracking = !non_client;
    }

    fn pointer_move(&mut self, x: f32, y: f32) {
        let Some(frame) = &self.frame else {
            return;
        };
        let had_tip = self.ui.tooltip.as_ref().map(|tip| tip.id);
        let (changed, message) = self.ui.pointer_move(frame, x, y);
        if changed {
            self.redraw = true;
            // A dragged scrollbar thumb moves the content: a new layout.
            self.stale |= self.ui.dragging();
        }
        let tip = self.ui.tooltip.as_ref().map(|tip| tip.id);
        if tip.is_some() && tip != had_tip {
            // SAFETY: a timer on our own window; the same id replaces a running one.
            unsafe {
                SetTimer(
                    Some(hwnd(self.hwnd)),
                    TOOLTIP_TIMER,
                    theme::TOOLTIP_DELAY_MS,
                    None,
                )
            };
        }
        // A dragged grip's position.
        self.dispatch_some(message);
    }

    /// `WM_SETCURSOR` over the client area: the left-right arrows over a resize grip, the I-beam
    /// over a text box.
    fn set_cursor(&self) -> Option<isize> {
        let frame = self.frame.as_ref()?;
        let resource = if self.ui.resize_cursor(frame) {
            IDC_SIZEWE
        } else if self.ui.edit_menu.is_none()
            && self.edit_at(self.ui.pointer.0, self.ui.pointer.1).is_some()
        {
            IDC_IBEAM
        } else {
            return None;
        };
        // SAFETY: a system cursor; no module.
        if let Ok(cursor) = unsafe { LoadCursorW(None, resource) } {
            // SAFETY: shows a system cursor, which needs no freeing.
            unsafe { SetCursor(Some(cursor)) };
        }
        Some(1)
    }

    fn pointer_down(&mut self, x: f32, y: f32, button: Button) {
        let Some(frame) = &self.frame else {
            return;
        };
        let (_, message) = self.ui.pointer_down(frame, x, y, button);
        // A press on a scrollbar or a list opening changes the layout or what is drawn on top.
        self.stale = true;
        self.dispatch_some(message);
    }

    fn pointer_up(&mut self, x: f32, y: f32, button: Button) {
        let Some(frame) = &self.frame else {
            return;
        };
        let (changed, message) = self.ui.pointer_up(frame, x, y, button);
        if changed {
            self.stale = true;
        }
        self.dispatch_some(message);
    }

    fn key(&mut self, key: Key) {
        let Some(frame) = &self.frame else {
            return;
        };
        match self.ui.key(frame, key) {
            KeyResult::Message(message) => self.dispatch(message),
            KeyResult::Changed => self.stale = true,
            KeyResult::Unhandled if key == Key::Escape => {
                let message = self.app.escape();
                self.dispatch_some(message);
            }
            KeyResult::Unhandled => {}
        }
        // Tabbing onto a text box selects its text, as Windows' dialogs do.
        if let Key::Tab { .. } = key
            && let Some(id) = self.edit_target()
        {
            self.select_all_in(id);
        }
    }

    /// What UI Automation asked of an element; `value` is the one RangeValue's SetValue gave.
    fn uia_action(&mut self, action: Action, id: u64, value: u32) {
        let Some(frame) = &self.frame else {
            return;
        };
        let Some(hit) = frame.find(id) else {
            return;
        };
        match action {
            Action::Invoke => {
                let message = hit
                    .el
                    .enabled
                    .then(|| hit.el.on_click.as_deref().cloned())
                    .flatten();
                self.dispatch_some(message);
            }
            // Like the keyboard, these scroll the element into view first.
            Action::Focus => {
                self.ui.focus = Some(id);
                self.ui.scroll_into_view(frame, id);
                self.stale = true;
            }
            Action::Expand => {
                if let Kind::DropDown { selected, .. } = &hit.el.kind {
                    let selected = *selected;
                    self.ui.scroll_into_view(frame, id);
                    self.ui.open_dropdown = Some(id);
                    self.ui.dropdown_hover = selected;
                    self.stale = true;
                }
            }
            Action::Collapse => {
                self.ui.open_dropdown = None;
                self.stale = true;
            }
            Action::SetValue => {
                let message = match &hit.el.kind {
                    Kind::Slider {
                        min,
                        max,
                        on_change,
                        ..
                    } if hit.el.enabled => Some(on_change(value.clamp(*min, *max))),
                    _ => None,
                };
                self.dispatch_some(message);
            }
            // A text box's whole text, as if typed over it.
            Action::SetText => {
                let editable = hit.el.enabled && matches!(hit.el.kind, Kind::Edit { .. });
                if let Some(text) = self.uia.take_text(id)
                    && editable
                {
                    self.set_edit_text(id, &text);
                }
            }
        }
    }

    /// `WM_NCHITTEST`: borders, the caption buttons, the draggable bar, else the client area.
    fn hit_test(&self, wparam: usize, lparam: isize) -> isize {
        if let Some(border) = window::border_hit(self.hwnd, wparam, lparam) {
            return border;
        }
        let Some(frame) = &self.frame else {
            return HTCLIENT as isize;
        };
        let (px, py) = window::client_point(self.hwnd, lparam);
        let (x, y) = self.dips(px, py);
        let within = |key: &str| {
            frame
                .find(key_id(key))
                .is_some_and(|hit| hit.placed.clip.contains(x, y))
        };
        if within(CAPTION_MIN) {
            return HTMINBUTTON as isize;
        }
        if within(CAPTION_MAX) {
            return HTMAXBUTTON as isize;
        }
        if within(CAPTION_CLOSE) {
            return HTCLOSE as isize;
        }
        if within(CAPTION_DRAG) && frame.hit(x, y).is_none() {
            return HTCAPTION as isize;
        }
        HTCLIENT as isize
    }
}

fn is_caption_button(hit: usize) -> bool {
    [HTMINBUTTON, HTMAXBUTTON, HTCLOSE]
        .iter()
        .any(|code| *code as usize == hit)
}

fn key_of(key: VIRTUAL_KEY, shift: bool) -> Option<Key> {
    Some(match key {
        VK_TAB => Key::Tab { shift },
        VK_RETURN => Key::Enter,
        VK_SPACE => Key::Space,
        VK_ESCAPE => Key::Escape,
        VK_UP => Key::Up,
        VK_DOWN => Key::Down,
        VK_LEFT => Key::Left,
        VK_RIGHT => Key::Right,
        VK_PRIOR => Key::PageUp,
        VK_NEXT => Key::PageDown,
        VK_HOME => Key::Home,
        VK_END => Key::End,
        _ => return None,
    })
}

/// The paths of a `WM_DROPFILES`; the drop's handle is released.
fn dropped_paths(wparam: usize) -> Vec<PathBuf> {
    let drop = HDROP(wparam as *mut _);
    // SAFETY: index 0xFFFFFFFF asks for the count; no buffer.
    let count = unsafe { DragQueryFileW(drop, u32::MAX, None) };
    let mut paths = Vec::new();
    for index in 0..count {
        // SAFETY: a valid index; no buffer asks for the length.
        let length = unsafe { DragQueryFileW(drop, index, None) } as usize;
        let mut buffer = vec![0u16; length + 1];
        // SAFETY: `buffer` holds the path and its terminator.
        let copied = unsafe { DragQueryFileW(drop, index, Some(&mut buffer)) } as usize;
        // As Windows wrote it: a path need not be valid Unicode.
        paths.push(PathBuf::from(OsString::from_wide(
            &buffer[..copied.min(length)],
        )));
    }
    // SAFETY: releases the drop's memory once, after the last query.
    unsafe { DragFinish(drop) };
    paths
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_core::HRESULT;

    #[test]
    fn recognizes_dxgi_and_d2d_device_lost_errors() {
        for code in [
            0x887A_0005u32,
            0x887A_0006,
            0x887A_0007,
            0x887A_0020,
            0x8899_000C,
        ] {
            assert!(is_device_lost(HRESULT(code as i32)), "0x{code:08X}");
        }
        assert!(!is_device_lost(HRESULT(0x8007_000E_u32 as i32)));
    }
}
