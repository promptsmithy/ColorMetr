//! Keeps a second copy of the app from opening.

#[cfg(windows)]
mod imp {
    use std::ptr::null;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
    use windows_sys::Win32::System::Threading::{CreateMutexW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, IsIconic, SMTO_ABORTIFHUNG, SW_RESTORE, SendMessageTimeoutW, SetForegroundWindow, ShowWindow,
        WM_NULL,
    };

    const WINDOW: &str = "Local\\ColorMetr-window";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// Holds the claim until the program ends.
    pub struct Only(HANDLE);

    impl Drop for Only {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    pub fn take(name: &str) -> Option<Only> {
        unsafe {
            let h = CreateMutexW(null(), 0, wide(name).as_ptr());
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(h);
                return None;
            }
            // If Windows refuses the name, opening matters more.
            Some(Only(h))
        }
    }

    /// Whether the main window is open, in any copy.
    pub fn window_open() -> bool {
        unsafe {
            let h = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, wide(WINDOW).as_ptr());
            if !h.is_null() {
                CloseHandle(h);
            }
            !h.is_null()
        }
    }

    /// Brings the window of the other copy to the front, if it has one that
    /// works.
    pub fn show_other() -> bool {
        unsafe {
            // The class is the one winit uses, so a folder called ColorMetr does not match.
            let w = FindWindowW(wide("Window Class").as_ptr(), wide("ColorMetr").as_ptr());
            if w.is_null() {
                return false;
            }
            // One that is closing still exists for a moment, but does not answer.
            let mut answer = 0;
            if SendMessageTimeoutW(w, WM_NULL, 0, 0, SMTO_ABORTIFHUNG, 300, &mut answer) == 0 {
                return false;
            }
            if IsIconic(w) != 0 {
                ShowWindow(w, SW_RESTORE);
            }
            SetForegroundWindow(w);
            true
        }
    }

    pub fn claim(updated: bool) -> Option<Only> {
        // The other copy may just be closing, or not have a window yet. After an
        // update the previous version needs a moment longer.
        let wait = Duration::from_secs(if updated { 15 } else { 4 });
        let mut shown = false;
        let start = Instant::now();
        while start.elapsed() < wait {
            if let Some(only) = take(WINDOW) {
                return Some(only);
            }
            // Shown at once, but it may be about to close. So this copy stays a
            // little longer and opens if that happens. After an update it is the
            // previous version, which always closes.
            if !updated && !shown {
                shown = show_other();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if !shown {
            show_other();
        }
        None
    }
}

#[cfg(not(windows))]
mod imp {
    pub struct Only;

    pub fn claim(_updated: bool) -> Option<Only> {
        Some(Only)
    }
}

pub use imp::claim;
#[cfg(windows)]
pub use imp::{show_other, take, window_open};

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn only_one_copy_gets_the_claim() {
        let name = "Local\\ColorMetr-test";
        let first = super::imp::take(name).unwrap();
        assert!(super::imp::take(name).is_none());
        drop(first);
        assert!(super::imp::take(name).is_some());
    }
}
