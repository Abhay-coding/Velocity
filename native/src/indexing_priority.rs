/// Windows background mode lowers CPU, I/O and memory priority together.
/// Reset it before returning the blocking worker to Tokio's thread pool.
pub(crate) struct Background {
    #[cfg(windows)]
    active: bool,
}

impl Background {
    pub(crate) fn enter(enabled: bool) -> Self {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
            };
            let active = enabled
                && unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) }
                    != 0;
            Self { active }
        }
        #[cfg(not(windows))]
        {
            let _ = enabled;
            Self {}
        }
    }
}

#[cfg(windows)]
impl Drop for Background {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_END,
        };
        if self.active {
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) };
        }
    }
}
