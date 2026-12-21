/// Log a warning only the first time a given call site executes.
///
/// Intended for intentionally unsupported commands and UI stubs so repeated
/// calls do not flood the log.
#[macro_export]
macro_rules! warn_once {
    ($($arg:tt)*) => {{
        use std::sync::atomic::{AtomicBool, Ordering};
        static WARNED: AtomicBool = AtomicBool::new(false);
        if !WARNED.swap(true, Ordering::Relaxed) {
            log::warn!($($arg)*);
        }
    }};
}
