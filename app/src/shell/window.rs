//! The window's frame: its own title bar, its look (light or dark, Mica), minimum size and DPI
//! changes.
//!
//! - **Title bar**: `WM_NCCALCSIZE` keeps Windows' frame on the left, right and bottom (resize
//!   borders and the shadow) but gives the caption's space to the client area, as Windows Terminal
//!   does, for both `wparam != 0` (`NCCALCSIZE_PARAMS`) and `wparam == 0` (`RECT`). A maximized
//!   window hangs its frame off the screen, so its top is inset by that much.
//!   Because `windows-window` forwards re-entrant messages directly to `DefWindowProcW` while its
//!   `FnMut` handler is active (`dispatching`), `install_frame_hook` wraps the window's
//!   `GWLP_WNDPROC` outside `windows-window` so `WM_NCCALCSIZE`, `WM_GETMINMAXINFO` and
//!   `WM_ERASEBKGND` are always answered even during nested modal loops or synchronous `SetWindowPos`
//!   calls. `ensure_custom_frame` also checks `rcClient.top` against `rcWindow.top` on activation,
//!   display changes and DWM changes as a self-healing backstop.
//!   The view draws the title bar; `WM_NCHITTEST` answers `HTTOP` along the top edge,
//!   `HTMINBUTTON`/`HTMAXBUTTON`/`HTCLOSE` over the drawn buttons (so Windows 11 shows Snap Layouts
//!   over maximize) and `HTCAPTION` over the rest of the bar (dragging, double-click, the system
//!   menu).
//! - **The look** (`set_look`): a dark or light frame and system menu
//!   (`DWMWA_USE_IMMERSIVE_DARK_MODE`), Windows 11's backdrop (`DWMWA_SYSTEMBACKDROP_TYPE`:
//!   Mica, Mica Alt, Acrylic, or none), window corner preference (`DWMWA_WINDOW_CORNER_PREFERENCE`),
//!   and 1 px frame border colour (`DWMWA_BORDER_COLOR`). The window has no GDI surface
//!   (`WS_EX_NOREDIRECTIONBITMAP`) and draws through DirectComposition, so the backdrop shows
//!   wherever a frame is clear. Extending the frame into the client area
//!   (`DwmExtendFrameIntoClientArea`) isn't needed for that, and made Windows draw its own caption
//!   buttons beside the view's.
//! - **Minimum size** and **DPI**: sizes given in DIPs follow the window's monitor;
//!   `set_frame_ui_scale` keeps `frame_wndproc`'s `WM_GETMINMAXINFO` synced with the logical UI
//!   scale, and `WM_DPICHANGED` reads its suggested bounds (`dpi_rect`) and applies `set_bounds`
//!   outside `wndproc`.
//!
//! Window handles travel as `isize` (`hwnd` turns one back into an `HWND`).

use std::cell::Cell;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TABBEDWINDOW, DWMSBT_TRANSIENTWINDOW,
    DWMWA_BORDER_COLOR, DWMWA_COLOR_DEFAULT, DWMWA_COLOR_NONE, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT,
    DWMWCP_DONOTROUND, DWMWCP_ROUNDSMALL, DWMWINDOWATTRIBUTE, DwmSetWindowAttribute,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, GWLP_WNDPROC, GetClientRect, GetWindowInfo, GetWindowLongPtrW,
    GetWindowPlacement, HTCLIENT, HTTOP, HTTOPLEFT, HTTOPRIGHT, MINMAXINFO, NCCALCSIZE_PARAMS,
    PostMessageW, SM_CXPADDEDBORDER, SM_CYFRAME, SPI_GETCLIENTAREAANIMATION, SW_MAXIMIZE,
    SW_MINIMIZE, SW_RESTORE, SW_SHOWMAXIMIZED, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW, WINDOWINFO,
    WINDOWPLACEMENT, WM_CLOSE, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_NCCALCSIZE, WM_NCDESTROY,
    WM_NCHITTEST, WNDPROC,
};

use super::ctx::WindowCommand;

pub fn hwnd(value: isize) -> HWND {
    HWND(value as *mut _)
}

/// What Windows draws around and behind the window, plus the logical UI scale percentage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    /// A dark frame and system menu, and dark Mica / Acrylic.
    pub dark: bool,
    /// Windows' backdrop behind the window; `None` for the theme's solid colour.
    pub backdrop: Option<Backdrop>,
    /// Windows 11 corner rounding preference; `None` leaves the OS default untouched.
    pub corners: Option<Corners>,
    /// Windows 11 1 px frame border colour; `None` leaves the OS default untouched.
    pub border: Option<BorderColor>,
    /// Logical UI scale percentage (`90`, `100`, `112`), applied to Direct2D/DirectWrite DPI.
    pub ui_scale_percent: u16,
}

impl Look {
    /// Logical UI scale multiplier (`0.50..=2.00`).
    pub fn ui_scale(self) -> f32 {
        f32::from(self.ui_scale_percent.clamp(50, 200)) / 100.0
    }
}

/// Windows 11's backdrops: Mica, Mica Alt (more of the desktop's colours, as tabbed apps use),
/// and Acrylic (frosted blur showing windows behind).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backdrop {
    Mica,
    MicaAlt,
    Acrylic,
}

/// Windows 11 window corner rounding (`DWMWA_WINDOW_CORNER_PREFERENCE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corners {
    Rounded,
    Small,
    Square,
}

/// Windows 11 window border colour (`DWMWA_BORDER_COLOR`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BorderColor {
    Default,
    Color([u8; 3]),
    None,
}

/// Stateless outer `GWLP_WNDPROC` data for the UI thread's main window. Stored in a `Cell`
/// (plain `Copy`, never borrowed across calls) so re-entrant `WM_NCCALCSIZE`, `WM_GETMINMAXINFO`
/// and `WM_ERASEBKGND` are always handled before `windows-window`'s `dispatching` guard can divert
/// them to `DefWindowProcW`.
#[derive(Clone, Copy)]
struct FrameHook {
    hwnd: isize,
    previous: WNDPROC,
    min_size: (f32, f32),
    ui_scale_percent: u16,
}

thread_local! {
    static FRAME_HOOK: Cell<Option<FrameHook>> = const { Cell::new(None) };
}

/// Wraps `window`'s `GWLP_WNDPROC` so stateless frame messages (`WM_NCCALCSIZE`,
/// `WM_GETMINMAXINFO`, `WM_ERASEBKGND`) run outside `windows-window`'s re-entrancy guard.
/// Must be called on the window's UI thread right after creation; refuses a second live hook on
/// this thread until `WM_NCDESTROY` clears the active slot.
pub fn install_frame_hook(window: isize, min_size: (f32, f32), ui_scale_percent: u16) -> bool {
    if FRAME_HOOK.with(Cell::get).is_some() {
        return false;
    }
    let proc_ptr = frame_wndproc as *const () as usize as isize;
    // SAFETY: `window` is our newly created top-level window on this thread and `frame_wndproc`
    // has the `WNDPROC` signature and forwards all unhandled messages to the previous procedure.
    let prev = unsafe { SetWindowLongPtrW(hwnd(window), GWLP_WNDPROC, proc_ptr) };
    if prev == 0 || prev == proc_ptr {
        return false;
    }
    // SAFETY: `SetWindowLongPtrW(GWLP_WNDPROC)` returned a non-zero valid `WNDPROC` pointer.
    let previous = unsafe { std::mem::transmute::<usize, WNDPROC>(prev as usize) };
    FRAME_HOOK.with(|slot| {
        slot.set(Some(FrameHook {
            hwnd: window,
            previous,
            min_size,
            ui_scale_percent,
        }));
    });
    true
}

/// Updates the logical UI scale percentage used by `frame_wndproc` for `WM_GETMINMAXINFO`.
pub fn set_frame_ui_scale(ui_scale_percent: u16) {
    FRAME_HOOK.with(|slot| {
        if let Some(mut hook) = slot.get() {
            hook.ui_scale_percent = ui_scale_percent;
            slot.set(Some(hook));
        }
    });
}

unsafe extern "system" fn frame_wndproc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let Some(hook) = FRAME_HOOK
        .with(Cell::get)
        .filter(|hook| hook.hwnd == window.0 as isize)
    else {
        // SAFETY: no active hook matches `window`; fall back to Windows' default procedure.
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    };
    match message {
        WM_NCCALCSIZE => {
            // SAFETY: `wparam`/`lparam` are the live `WM_NCCALCSIZE` payload from Windows.
            if let Some(result) = unsafe { nc_calc_size(hook.hwnd, wparam.0, lparam.0) } {
                return LRESULT(result);
            }
        }
        WM_GETMINMAXINFO => {
            let ui_scale = f32::from(hook.ui_scale_percent.clamp(50, 200)) / 100.0;
            let scale = dpi(hook.hwnd) as f32 * ui_scale / 96.0;
            // SAFETY: `lparam` is the live `MINMAXINFO` pointer of this `WM_GETMINMAXINFO`.
            unsafe { min_size(lparam.0, hook.min_size, scale) };
            return LRESULT(0);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_NCDESTROY => {
            FRAME_HOOK.with(|slot| slot.set(None));
            let self_ptr = frame_wndproc as *const () as usize as isize;
            // SAFETY: queries the current head of `window`'s `WNDPROC` chain.
            let current = unsafe { GetWindowLongPtrW(window, GWLP_WNDPROC) };
            if current == self_ptr
                && let Some(prev_fn) = hook.previous
            {
                // SAFETY: `frame_wndproc` is still the chain head, so restoring `prev_fn` cannot
                // clobber an external overlay/IME/accessibility subclass installed above it.
                unsafe {
                    SetWindowLongPtrW(window, GWLP_WNDPROC, prev_fn as *const () as usize as isize);
                }
            }
        }
        _ => {}
    }
    // SAFETY: `hook.previous` is the valid `WNDPROC` replaced by `install_frame_hook`.
    unsafe { CallWindowProcW(hook.previous, window, message, wparam, lparam) }
}

/// Recalculates the frame through our `WM_NCCALCSIZE` (both at startup, before our handler saw
/// creation, and from `ensure_custom_frame` if Windows ever restores a native caption).
pub fn setup(window: isize) {
    let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
    // SAFETY: only asks Windows to send WM_NCCALCSIZE again.
    let _ = unsafe { SetWindowPos(hwnd(window), None, 0, 0, 0, 0, flags) };
}

/// Expected top inset (`rcClient.top - rcWindow.top`): `0` when normal, `frame_thickness` when
/// maximized.
pub fn expected_top_inset(maximized: bool, dpi: u32) -> i32 {
    if maximized { frame_thickness(dpi) } else { 0 }
}

/// Self-healing check run outside `wndproc`: if Windows restored a standard caption
/// (`rcClient.top` shifted below `rcWindow.top + expected_top_inset`), recalculate the frame via
/// `SWP_FRAMECHANGED`. No-ops with zero redraw when the frame is already intact or minimized.
pub fn ensure_custom_frame(window: isize) {
    let mut info = WINDOWINFO {
        cbSize: size_of::<WINDOWINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a valid out-pointer with `cbSize` set.
    if unsafe { GetWindowInfo(hwnd(window), &mut info) }.is_err() {
        return;
    }
    // Iconic (minimized) windows report synthetic rectangles.
    if info.rcClient.bottom <= info.rcClient.top {
        return;
    }
    let actual = info.rcClient.top - info.rcWindow.top;
    let expected = expected_top_inset(is_maximized(window), dpi(window));
    if actual > expected {
        setup(window);
    }
}

/// Gives the window `look`; true when Windows' backdrop shows behind it now. Windows 11 22H2 and
/// later honour `DWMWA_SYSTEMBACKDROP_TYPE`; Windows 11 21H2+ honours corner preference and border
/// colour; older builds refuse them safely and the window stays solid.
pub fn set_look(window: isize, look: Look) -> bool {
    apply_look(window, None, look, false)
}

/// Applies only the DWM attributes that changed from `previous` to `look`, avoiding redundant
/// backdrop resets (which can flicker Mica/Acrylic during live colour picker drags).
pub fn apply_look(
    window: isize,
    previous: Option<Look>,
    look: Look,
    was_transparent: bool,
) -> bool {
    if previous.is_none_or(|p| p.dark != look.dark) {
        set_attribute(window, DWMWA_USE_IMMERSIVE_DARK_MODE, u32::from(look.dark));
    }
    let transparent = if previous.is_none_or(|p| p.backdrop != look.backdrop) {
        let backdrop = match look.backdrop {
            Some(Backdrop::Mica) => DWMSBT_MAINWINDOW.0,
            Some(Backdrop::MicaAlt) => DWMSBT_TABBEDWINDOW.0,
            Some(Backdrop::Acrylic) => DWMSBT_TRANSIENTWINDOW.0,
            None => DWMSBT_NONE.0,
        };
        let applied = set_attribute(window, DWMWA_SYSTEMBACKDROP_TYPE, backdrop as u32);
        applied && look.backdrop.is_some()
    } else {
        was_transparent
    };
    if previous.is_none_or(|p| p.corners != look.corners)
        && let Some(corners) = look.corners
    {
        let preference = match corners {
            Corners::Rounded => DWMWCP_DEFAULT.0,
            Corners::Small => DWMWCP_ROUNDSMALL.0,
            Corners::Square => DWMWCP_DONOTROUND.0,
        };
        set_attribute(window, DWMWA_WINDOW_CORNER_PREFERENCE, preference as u32);
    }
    if previous.is_none_or(|p| p.border != look.border)
        && let Some(border) = look.border
    {
        let colorref = match border {
            BorderColor::Default => DWMWA_COLOR_DEFAULT,
            BorderColor::None => DWMWA_COLOR_NONE,
            // Win32 COLORREF layout is 0x00BBGGRR.
            BorderColor::Color([r, g, b]) => {
                u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
            }
        };
        set_attribute(window, DWMWA_BORDER_COLOR, colorref);
    }
    transparent
}

/// One of the window's DWM attributes, a 4-byte value; true when Windows took it.
fn set_attribute(window: isize, attribute: DWMWINDOWATTRIBUTE, value: u32) -> bool {
    // SAFETY: a valid window and a 4-byte value that outlives the call.
    unsafe {
        DwmSetWindowAttribute(
            hwnd(window),
            attribute,
            std::ptr::from_ref(&value).cast(),
            size_of::<u32>() as u32,
        )
    }
    .is_ok()
}

/// Whether Windows shows animations (Settings, Accessibility, Visual effects, Animation effects):
/// when it doesn't, animated art keeps still. Shown when the setting can't be read.
pub fn animations_shown() -> bool {
    let mut shown = windows_core::BOOL(1);
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL to the pointer, which lives for the call.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut shown).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    read.is_err() || shown.as_bool()
}

pub fn dpi(window: isize) -> u32 {
    // SAFETY: a plain query on a window handle.
    let dpi = unsafe { GetDpiForWindow(hwnd(window)) };
    if dpi == 0 { 96 } else { dpi }
}

pub fn is_maximized(window: isize) -> bool {
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: `placement` is a valid out-pointer with its length set.
    let ok = unsafe { GetWindowPlacement(hwnd(window), &mut placement) };
    ok.is_ok() && placement.showCmd == SW_SHOWMAXIMIZED.0 as u32
}

/// The frame's thickness at the window's DPI: how far a maximized window hangs off the screen.
fn frame_thickness(dpi: u32) -> i32 {
    // SAFETY: plain metric queries.
    let frame = unsafe { GetSystemMetricsForDpi(SM_CYFRAME, dpi) };
    // SAFETY: as above.
    let padding = unsafe { GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi) };
    frame + padding
}

/// `WM_NCCALCSIZE`: the standard frame, minus the caption, for both `wparam != 0`
/// (`NCCALCSIZE_PARAMS`, whose first field `rgrc[0]` is the proposed `RECT`) and `wparam == 0`
/// (a plain `RECT`).
///
/// # Safety
/// `lparam` must be `0` or a valid pointer to this `WM_NCCALCSIZE`'s `RECT` (`wparam == 0`) or
/// `NCCALCSIZE_PARAMS` (`wparam != 0`), live for the duration of the call.
pub(super) unsafe fn nc_calc_size(window: isize, wparam: usize, lparam: isize) -> Option<isize> {
    if lparam == 0 {
        return None;
    }
    let rect = if wparam == 0 {
        lparam as *mut RECT
    } else {
        let params = lparam as *mut NCCALCSIZE_PARAMS;
        // SAFETY: caller guarantees `lparam` points to `NCCALCSIZE_PARAMS` when `wparam != 0`.
        unsafe { &raw mut (*params).rgrc[0] }
    };
    // SAFETY: `rect` points to the proposed window rectangle for this `WM_NCCALCSIZE`.
    let top = unsafe { (*rect).top };
    // SAFETY: the same message, passed on unchanged to get Windows' frame.
    let result =
        unsafe { DefWindowProcW(hwnd(window), WM_NCCALCSIZE, WPARAM(wparam), LPARAM(lparam)) }.0;
    if result != 0 {
        return Some(result);
    }
    let inset = expected_top_inset(is_maximized(window), dpi(window));
    // SAFETY: `rect` points to the client rectangle `DefWindowProcW` just calculated.
    let bottom = unsafe { (*rect).bottom };
    let new_top = top.saturating_add(inset).min(bottom);
    // SAFETY: as above; only the top edge is moved back up (clamped so it cannot invert).
    unsafe { (*rect).top = new_top };
    Some(0)
}

/// `WM_NCHITTEST` before the view is asked: Windows' own answer for the side and bottom borders,
/// `HTTOP` (and the top corners) along the top edge. `None`: the client area, for the view.
pub fn border_hit(window: isize, wparam: usize, lparam: isize) -> Option<isize> {
    // SAFETY: the same message, passed on unchanged.
    let default =
        unsafe { DefWindowProcW(hwnd(window), WM_NCHITTEST, WPARAM(wparam), LPARAM(lparam)) }.0;
    if default != HTCLIENT as isize {
        return Some(default);
    }
    if is_maximized(window) {
        return None;
    }
    let (x, y) = client_point(window, lparam);
    let edge = frame_thickness(dpi(window));
    if y >= edge {
        return None;
    }
    let width = client_width(window);
    Some(if x < edge * 2 {
        HTTOPLEFT as isize
    } else if x >= width - edge * 2 {
        HTTOPRIGHT as isize
    } else {
        HTTOP as isize
    })
}

fn client_width(window: isize) -> i32 {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid out-pointer.
    let _ = unsafe { GetClientRect(hwnd(window), &mut rect) };
    rect.right - rect.left
}

/// A mouse message's screen point (`lparam` of `WM_NCHITTEST`, `WM_MOUSEWHEEL` and the `WM_NC*`
/// messages), in client pixels.
pub fn client_point(window: isize, lparam: isize) -> (i32, i32) {
    let x = i32::from(lparam as i16);
    let y = i32::from((lparam >> 16) as i16);
    let (ox, oy) = client_origin(window);
    (x - ox, y - oy)
}

/// The client area's top-left corner on the screen, in pixels.
/// Uses `GetWindowInfo` rather than `ClientToScreen`/`ScreenToClient` so `app` needs no GDI
/// feature at all.
pub fn client_origin(window: isize) -> (i32, i32) {
    let mut info = WINDOWINFO {
        cbSize: size_of::<WINDOWINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a valid out-pointer with `cbSize` set.
    if unsafe { GetWindowInfo(hwnd(window), &mut info) }.is_ok() {
        (info.rcClient.left, info.rcClient.top)
    } else {
        (0, 0)
    }
}

/// `WM_GETMINMAXINFO`: the smallest size in logical DIPs, scaled by `scale` (pixels per logical
/// DIP: monitor DPI × `ui_scale` / 96).
///
/// # Safety
/// `lparam` must be `0` or a valid writable `MINMAXINFO` pointer from a live `WM_GETMINMAXINFO`.
pub(super) unsafe fn min_size(lparam: isize, min: (f32, f32), scale: f32) {
    if lparam == 0 {
        return;
    }
    let info = lparam as *mut MINMAXINFO;
    // SAFETY: non-null `lparam` points to this message's MINMAXINFO.
    unsafe {
        (*info).ptMinTrackSize = POINT {
            x: (min.0 * scale).ceil() as i32,
            y: (min.1 * scale).ceil() as i32,
        };
    }
}

/// Grows a non-maximized window up to `min` (at `scale`) when an Interface scale increase makes
/// the new minimum track size larger than the current window.
pub fn enforce_min_size(window: isize, min: (f32, f32), scale: f32) {
    if is_maximized(window) {
        return;
    }
    let mut info = WINDOWINFO {
        cbSize: size_of::<WINDOWINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a valid out-pointer with `cbSize` set.
    if unsafe { GetWindowInfo(hwnd(window), &mut info) }.is_err() {
        return;
    }
    let win_w = info.rcWindow.right - info.rcWindow.left;
    let win_h = info.rcWindow.bottom - info.rcWindow.top;
    let min_w = (min.0 * scale).ceil() as i32;
    let min_h = (min.1 * scale).ceil() as i32;
    if win_w >= min_w && win_h >= min_h {
        return;
    }
    let flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
    // SAFETY: plain resize of our own window up to its minimum track size.
    let _ = unsafe {
        SetWindowPos(
            hwnd(window),
            None,
            0,
            0,
            win_w.max(min_w),
            win_h.max(min_h),
            flags,
        )
    };
}

/// Reads the suggested rectangle from `WM_DPICHANGED`'s `lparam` as `(left, top, width, height)`.
///
/// # Safety
/// `lparam` must be `0` or a valid readable `RECT` pointer from a live `WM_DPICHANGED`.
pub(super) unsafe fn dpi_rect(lparam: isize) -> Option<(i32, i32, i32, i32)> {
    if lparam == 0 {
        return None;
    }
    // SAFETY: non-null `lparam` points to this `WM_DPICHANGED`'s suggested `RECT`.
    let rect = unsafe { *(lparam as *const RECT) };
    Some((
        rect.left,
        rect.top,
        rect.right - rect.left,
        rect.bottom - rect.top,
    ))
}

/// Moves and resizes the window to the given outer bounds (deferred from `WM_DPICHANGED` so
/// `SetWindowPos` runs outside `wndproc` and `WM_SIZE` reaches `Shell` cleanly).
pub fn set_bounds(window: isize, left: i32, top: i32, width: i32, height: i32) {
    let flags = SWP_NOZORDER | SWP_NOACTIVATE;
    // SAFETY: a plain move and resize of our own window.
    let _ = unsafe { SetWindowPos(hwnd(window), None, left, top, width, height, flags) };
}

pub fn command(window: isize, command: WindowCommand) {
    let show = match command {
        WindowCommand::Minimize => SW_MINIMIZE,
        WindowCommand::Maximize if is_maximized(window) => SW_RESTORE,
        WindowCommand::Maximize => SW_MAXIMIZE,
        WindowCommand::Show => {
            // SAFETY: restores our own window if minimized, and brings it to the front.
            let _ = unsafe { ShowWindow(hwnd(window), SW_RESTORE) };
            // SAFETY: as above.
            let _ = unsafe { SetForegroundWindow(hwnd(window)) };
            return;
        }
        WindowCommand::Close => {
            // SAFETY: asks our own window to close, as its close button would.
            let _ = unsafe { PostMessageW(Some(hwnd(window)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            return;
        }
        // The shell's loop gives the window its look, and tells the renderer (`run`).
        WindowCommand::Look(look) => {
            set_look(window, look);
            return;
        }
    };
    // SAFETY: shows our own window in the new state.
    let _ = unsafe { ShowWindow(hwnd(window), show) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_APP};
    use windows_window::Window;

    fn top_inset(window: isize) -> i32 {
        let mut info = WINDOWINFO {
            cbSize: size_of::<WINDOWINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `info` is a valid out-pointer with `cbSize` set.
        unsafe { GetWindowInfo(hwnd(window), &mut info) }.unwrap();
        info.rcClient.top - info.rcWindow.top
    }

    #[test]
    fn frame_hook_keeps_custom_title_bar_across_reentrant_set_window_pos_and_wparam_zero() {
        const WM_REENTER_RESIZE: u32 = WM_APP + 50;

        let window = Window::new("Frame hook test")
            .client_size(640, 480)
            .no_redirection_bitmap()
            .visible(false)
            .on_message(|raw_hwnd, message, _, _| {
                if message == WM_REENTER_RESIZE {
                    // Simulates `WM_DPICHANGED` or a nested modal loop triggering `SetWindowPos`
                    // while `windows-window`'s `dispatching` guard is active.
                    set_bounds(raw_hwnd as isize, -2000, -2000, 700, 500);
                    return Some(0);
                }
                None
            })
            .create()
            .unwrap();
        let handle = window.hwnd() as isize;
        assert!(install_frame_hook(handle, (860.0, 520.0), 100));
        // Second install on the same window is refused rather than chaining `frame_wndproc` to itself.
        assert!(!install_frame_hook(handle, (860.0, 520.0), 100));
        setup(handle);
        assert_eq!(top_inset(handle), 0);

        // Re-entrant `SetWindowPos` inside `windows-window`'s handler must still strip the caption.
        // SAFETY: sends our test message to our live hidden window on this thread.
        let _ = unsafe {
            SendMessageW(
                hwnd(handle),
                WM_REENTER_RESIZE,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            )
        };
        assert_eq!(top_inset(handle), 0);

        // `WM_NCCALCSIZE` with `wparam == 0` (`*mut RECT`) must also strip the caption.
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        // SAFETY: `rect` is a valid `RECT` for `WM_NCCALCSIZE` with `wparam == 0`.
        let _ = unsafe {
            SendMessageW(
                hwnd(handle),
                WM_NCCALCSIZE,
                Some(WPARAM(0)),
                Some(LPARAM(&raw mut rect as isize)),
            )
        };
        assert_eq!(rect.top, 0);

        drop(window);
        assert!(FRAME_HOOK.with(Cell::get).is_none());
    }

    #[test]
    fn ensure_custom_frame_repairs_restored_native_caption() {
        let window = Window::new("Ensure frame test")
            .client_size(640, 480)
            .no_redirection_bitmap()
            .visible(false)
            .create()
            .unwrap();
        let handle = window.hwnd() as isize;
        // Before `setup`, `CreateWindowExW` calculated the standard caption height (> 0).
        assert!(top_inset(handle) > 0);
        assert!(install_frame_hook(handle, (860.0, 520.0), 100));
        ensure_custom_frame(handle);
        assert_eq!(top_inset(handle), 0);
        drop(window);
        assert!(FRAME_HOOK.with(Cell::get).is_none());
    }
}
