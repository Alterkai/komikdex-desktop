//! Lets background conversion give way to everything else on Windows.

/// Lowers the current thread's priority until dropped.
pub(crate) struct LowPriority;

impl LowPriority {
    pub fn new() -> Self {
        #[cfg(windows)]
        set(windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL);
        Self
    }
}

impl Drop for LowPriority {
    fn drop(&mut self) {
        #[cfg(windows)]
        set(windows_sys::Win32::System::Threading::THREAD_PRIORITY_NORMAL);
    }
}

#[cfg(windows)]
fn set(priority: i32) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
    // SAFETY: the pseudo handle of the calling thread is always valid.
    unsafe {
        SetThreadPriority(GetCurrentThread(), priority);
    }
}
