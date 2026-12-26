//! Named kernel objects that make running processes visible to each other
//! and to the installer. Windows removes them when the last process that
//! holds a handle ends, so a crash cannot leave a stale lock behind.
//!
//! The names carry no prefix and therefore belong to the logon session,
//! which matches the per-user installation.

use std::thread;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, INFINITE, SetEvent, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
use windows::core::{HSTRING, Result};

/// Held by every process of this project. Setup and Uninstall check it to
/// avoid replacing or deleting files in use; keep the name in sync with
/// AppMutex in installer/setup.iss.
const RUNNING_MUTEX: &str = "audio-multiplexer-running";

/// Base name of the objects that restrict the GUI to one instance. Two
/// engines would play the same audio twice on the same devices.
const GUI_NAME: &str = "audio-multiplexer-gui";

struct OwnedHandle(HANDLE);

// Kernel handles are valid in every thread of the process.
unsafe impl Send for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Marks this process as running for as long as the value lives.
pub struct RunningMarker {
    _mutex: OwnedHandle,
}

impl RunningMarker {
    pub fn new() -> Result<Self> {
        let (mutex, _) = create_mutex(RUNNING_MUTEX)?;
        Ok(Self { _mutex: mutex })
    }
}

/// Returns the mutex and whether another process had created it before.
fn create_mutex(name: &str) -> Result<(OwnedHandle, bool)> {
    // Keep the string alive until after GetLastError. Dropping a temporary
    // here could call into Windows between CreateMutexW and GetLastError.
    let name = HSTRING::from(name);
    unsafe {
        let handle = CreateMutexW(None, false, &name)?;
        // Success leaves ERROR_ALREADY_EXISTS as the only other information.
        let existed = GetLastError() == ERROR_ALREADY_EXISTS;
        Ok((OwnedHandle(handle), existed))
    }
}

/// The only GUI instance of this session.
pub struct GuiInstance {
    _mutex: OwnedHandle,
    show: Option<OwnedHandle>,
}

impl GuiInstance {
    /// Returns None if another instance is running. That instance was then
    /// asked to show its window.
    pub fn acquire() -> Result<Option<Self>> {
        Self::acquire_named(GUI_NAME)
    }

    fn acquire_named(name: &str) -> Result<Option<Self>> {
        // Create the event before the mutex: whoever finds the mutex can
        // rely on the event of the first instance.
        let show = unsafe {
            CreateEventW(None, false, false, &HSTRING::from(format!("{name}-show")))
                .map(OwnedHandle)?
        };
        let (mutex, existed) = create_mutex(name)?;
        if !existed {
            return Ok(Some(Self {
                _mutex: mutex,
                show: Some(show),
            }));
        }
        unsafe {
            // Only the process the user just started may pass on the right
            // to come to the foreground. Showing the window works without it.
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            SetEvent(show.0)?;
        }
        Ok(None)
    }

    /// Calls `callback` on a separate thread whenever a second instance was
    /// started. The thread ends with the process.
    pub fn on_show_request(&mut self, callback: impl Fn() + Send + 'static) {
        let Some(show) = self.show.take() else {
            return;
        };
        thread::spawn(move || {
            let show = show;
            while unsafe { WaitForSingleObject(show.0, INFINITE) } == WAIT_OBJECT_0 {
                callback();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    #[test]
    fn second_instance_is_refused_and_notifies_the_first() {
        let name = format!("audio-multiplexer-test-{}", std::process::id());
        let mut first = GuiInstance::acquire_named(&name).unwrap().unwrap();
        let (tx, rx) = channel();
        first.on_show_request(move || {
            let _ = tx.send(());
        });
        for _ in 0..2 {
            assert!(GuiInstance::acquire_named(&name).unwrap().is_none());
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        drop(first);
        assert!(GuiInstance::acquire_named(&name).unwrap().is_some());
    }

    #[test]
    fn running_marker_is_visible_to_other_openers() {
        let _marker = RunningMarker::new().unwrap();
        assert!(create_mutex(RUNNING_MUTEX).unwrap().1);
    }
}
