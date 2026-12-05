//! COM setup for the threads that use the Shell's COM objects (shortcuts, launching, opening
//! folders).

use std::marker::PhantomData;
use windows::Win32::System::Com::{
    COINIT, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED, CoInitializeEx,
    CoUninitialize,
};

/// Initializes COM for the current thread and balances it on drop. Not `Send`, so it is always
/// dropped on the thread that created it.
pub(crate) struct ComGuard {
    initialized: bool,
    _not_send: PhantomData<*const ()>,
}

impl ComGuard {
    pub(crate) fn new() -> Self {
        Self::init(COINIT_MULTITHREADED)
    }

    /// Initializes a single-threaded apartment (`COINIT_APARTMENTTHREADED`), as Windows Shell
    /// functions (`ShellExecuteExW`, `SHOpenFolderAndSelectItems`) expect.
    pub(crate) fn sta() -> Self {
        Self::init(COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
    }

    fn init(mode: COINIT) -> Self {
        // SAFETY: plain COM initialization. If the thread already uses another apartment model
        // (RPC_E_CHANGED_MODE) COM is still usable, but must not be uninitialized by us.
        let hr = unsafe { CoInitializeEx(None, mode) };
        Self {
            initialized: hr.is_ok(),
            _not_send: PhantomData,
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: balances the successful CoInitializeEx in `init`; the guard is not `Send`,
            // so this runs on the same thread.
            unsafe { CoUninitialize() };
        }
    }
}
