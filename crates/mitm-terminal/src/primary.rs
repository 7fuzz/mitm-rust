//! The Linux PRIMARY selection that middle-click pastes: text is offered the moment it is selected, separately from the
//! clipboard that Ctrl+C fills. Does nothing on other platforms.
#[cfg(target_os = "linux")]
mod platform {
    use arboard::{Clipboard, GetExtLinux, LinuxClipboardKind, SetExtLinux};
    use std::sync::Mutex;

    /// The selection is served by this handle, so it lives as long as the process instead of one call.
    static HANDLE: Mutex<Option<Clipboard>> = Mutex::new(None);

    fn with<T>(f: impl FnOnce(&mut Clipboard) -> Option<T>) -> Option<T> {
        let mut handle = HANDLE.lock().ok()?;
        if handle.is_none() {
            *handle = Clipboard::new().ok();
        }
        f(handle.as_mut()?)
    }

    pub fn set(text: &str) {
        with(|c| c.set().clipboard(LinuxClipboardKind::Primary).text(text.to_string()).ok());
    }

    pub fn get() -> Option<String> {
        with(|c| c.get().clipboard(LinuxClipboardKind::Primary).text().ok())
    }
}

#[cfg(not(target_os = "linux"))]
mod platform {
    pub fn set(_: &str) {}

    pub fn get() -> Option<String> {
        None
    }
}

pub use platform::{get, set};

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn selection_is_separate_from_the_clipboard() {
        let Ok(mut clipboard) = arboard::Clipboard::new() else { return };
        let _ = clipboard.set_text("from the clipboard");
        super::set("from the selection");
        if super::get().is_none() {
            return;
        }
        assert_eq!(super::get().as_deref(), Some("from the selection"));
        assert_eq!(clipboard.get_text().ok().as_deref(), Some("from the clipboard"));
    }
}
