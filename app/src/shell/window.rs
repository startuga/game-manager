//! The window's frame: its own title bar, its look (light or dark, Mica), minimum size and DPI
//! changes.
//!
//! - **Title bar**: `WM_NCCALCSIZE` keeps Windows' frame on the left, right and bottom (resize
//!   borders and the shadow) but gives the caption's space to the client area, as Windows Terminal
//!   does. A maximized window hangs its frame off the screen, so its top is inset by that much.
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
//! - **Minimum size** and **DPI**: sizes given in DIPs follow the window's monitor.
//!
//! Window handles travel as `isize` (`hwnd` turns one back into an `HWND`).

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMSBT_TABBEDWINDOW, DWMSBT_TRANSIENTWINDOW,
    DWMWA_BORDER_COLOR, DWMWA_COLOR_DEFAULT, DWMWA_COLOR_NONE, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT,
    DWMWCP_DONOTROUND, DWMWCP_ROUNDSMALL, DWMWINDOWATTRIBUTE, DwmSetWindowAttribute,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GetClientRect, GetWindowInfo, GetWindowPlacement, HTCLIENT, HTTOP, HTTOPLEFT,
    HTTOPRIGHT, MINMAXINFO, NCCALCSIZE_PARAMS, PostMessageW, SM_CXPADDEDBORDER, SM_CYFRAME,
    SPI_GETCLIENTAREAANIMATION, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOWMAXIMIZED,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetForegroundWindow, SetWindowPos, ShowWindow,
    SystemParametersInfoW, WINDOWINFO, WINDOWPLACEMENT, WM_CLOSE, WM_NCCALCSIZE, WM_NCHITTEST,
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

/// The frame recalculated through our `WM_NCCALCSIZE` (the window was created before the handler
/// could see it).
pub fn setup(window: isize) {
    let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
    // SAFETY: only asks Windows to send WM_NCCALCSIZE again.
    let _ = unsafe { SetWindowPos(hwnd(window), None, 0, 0, 0, 0, flags) };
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

/// `WM_NCCALCSIZE` with `wparam` set: the standard frame, minus the caption.
pub fn nc_calc_size(window: isize, wparam: usize, lparam: isize) -> Option<isize> {
    if wparam == 0 || lparam == 0 {
        return None;
    }
    let params = lparam as *mut NCCALCSIZE_PARAMS;
    // SAFETY: with wparam set, lparam points to the NCCALCSIZE_PARAMS of this message.
    let top = unsafe { (*params).rgrc[0].top };
    // SAFETY: the same message, passed on unchanged to get Windows' frame.
    let result =
        unsafe { DefWindowProcW(hwnd(window), WM_NCCALCSIZE, WPARAM(wparam), LPARAM(lparam)) }.0;
    if result != 0 {
        return Some(result);
    }
    let inset = if is_maximized(window) {
        frame_thickness(dpi(window))
    } else {
        0
    };
    // SAFETY: as above; only the top edge is moved back up.
    unsafe { (*params).rgrc[0].top = top + inset };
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
pub fn min_size(lparam: isize, min: (f32, f32), scale: f32) {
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

/// `WM_DPICHANGED`: moves the window to the rectangle Windows suggests for the new DPI.
pub fn dpi_changed(window: isize, lparam: isize) {
    if lparam == 0 {
        return;
    }
    // SAFETY: non-null `lparam` points to this message's suggested RECT.
    let rect = unsafe { *(lparam as *const RECT) };
    let flags = SWP_NOZORDER | SWP_NOACTIVATE;
    // SAFETY: a plain move and resize of our own window.
    let _ = unsafe {
        SetWindowPos(
            hwnd(window),
            None,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            flags,
        )
    };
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
