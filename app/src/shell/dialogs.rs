//! The system's dialogs: the Open dialog (`IFileOpenDialog`, replacing windows-pickers) and the
//! message box that reports a failure to start.
//!
//! The Open dialog is modal to the window, which Windows disables while it is open. It runs from
//! the message loop with no state borrowed (`ctx::Effect`), so the window keeps drawing under it.

use std::path::PathBuf;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FileOpenDialog, IFileOpenDialog, IShellItem,
    SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::{HRESULT, HSTRING, PCWSTR, w};

use super::ctx::FilePicker;

/// HRESULT_FROM_WIN32(ERROR_CANCELLED): the user closed the dialog.
const CANCELLED: HRESULT = HRESULT(0x8007_04C7_u32 as i32);

/// Shows the Open dialog for `owner`; `None` when cancelled.
pub fn pick_file(owner: isize, picker: &FilePicker) -> Result<Option<PathBuf>, String> {
    pick(owner, picker).map_err(|e| e.message())
}

fn pick(owner: isize, picker: &FilePicker) -> windows::core::Result<Option<PathBuf>> {
    // SAFETY: the UI thread initialized COM (single-threaded) before the window was created.
    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }?;
    if !picker.title.is_empty() {
        // SAFETY: the title is a valid wide string for the call.
        unsafe { dialog.SetTitle(&HSTRING::from(picker.title.as_str())) }?;
    }
    // The strings must outlive SetFileTypes, which copies them.
    let strings: Vec<(HSTRING, HSTRING)> = picker
        .filters
        .iter()
        .map(|(name, spec)| (HSTRING::from(name.as_str()), HSTRING::from(spec.as_str())))
        .collect();
    let specs: Vec<COMDLG_FILTERSPEC> = strings
        .iter()
        .map(|(name, spec)| COMDLG_FILTERSPEC {
            pszName: PCWSTR(name.as_ptr()),
            pszSpec: PCWSTR(spec.as_ptr()),
        })
        .collect();
    if !specs.is_empty() {
        // SAFETY: `specs` holds entries pointing into `strings`, alive for the call.
        unsafe { dialog.SetFileTypes(&specs) }?;
    }
    if let Some(folder) = &picker.folder {
        // SAFETY: the path is a valid wide string; no bind context.
        let item: windows::core::Result<IShellItem> =
            unsafe { SHCreateItemFromParsingName(&HSTRING::from(folder.as_os_str()), None) };
        if let Ok(item) = item {
            // Best-effort initial folder: a non-directory path must never prevent the dialog from
            // opening.
            // SAFETY: `item` is a live shell item.
            let _ = unsafe { dialog.SetFolder(&item) };
        }
    }
    // SAFETY: queries the dialog's current options.
    let options = unsafe { dialog.GetOptions() }?;
    let options = options | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM;
    // SAFETY: adding flags to the dialog's own options.
    unsafe { dialog.SetOptions(options) }?;
    // SAFETY: `owner` is the app's window, alive while the dialog is modal to it.
    match unsafe { dialog.Show(Some(HWND(owner as *mut _))) } {
        Ok(()) => {}
        Err(error) if error.code() == CANCELLED => return Ok(None),
        Err(error) => return Err(error),
    }
    // SAFETY: Show succeeded, so the dialog has a result.
    let item = unsafe { dialog.GetResult() }?;
    // SAFETY: a file-system item (FOS_FORCEFILESYSTEM) has a path.
    let name = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }?;
    // SAFETY: GetDisplayName returned a valid, null-terminated string.
    let path = unsafe { name.to_string() };
    // SAFETY: the string was allocated by the Shell with CoTaskMemAlloc and is freed once.
    unsafe { CoTaskMemFree(Some(name.0.cast())) };
    let path =
        path.map_err(|_| windows::core::Error::from_hresult(HRESULT(0x8007_0057_u32 as i32)))?;
    Ok(Some(PathBuf::from(path)))
}

/// The app has no console, so a failure to start would otherwise end it without a word.
pub fn show_start_error(message: &str) {
    let text = HSTRING::from(format!("Game Manager could not start.\n\n{message}"));
    // SAFETY: both strings are valid wide strings that outlive the call; no owner window.
    unsafe { MessageBoxW(None, &text, w!("Game Manager"), MB_OK | MB_ICONERROR) };
}
