//! Astryx patch R51: frames on demand.
//!
//! Upstream's vsync thread invalidates every window at every vertical blank, so
//! an app with nothing to draw still wakes two threads at the display's refresh
//! rate. Here a window says when it wants a frame ([`FrameDemand::request`],
//! which GPUI reaches through `PlatformWindow::frame_waker` and
//! `schedule_frame`), the vsync thread invalidates only the windows that asked,
//! and with none asking it sleeps on [`VsyncWake`]: no thread of an idle app
//! runs.
//!
//! What the per-frame loop did besides asking for frames is kept by other means:
//! a removed Direct3D device signals [`DeviceRemovedEvent`], a cloaked window is
//! reported by a WinEvent hook (`platform.rs`), and a touchpad gesture keeps
//! frames coming while Direct Manipulation has something to report
//! (`direct_manipulation.rs`).

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::Context as _;
use gpui_util::ResultExt;
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_FAILED},
        Graphics::Direct3D11::{ID3D11Device, ID3D11Device4},
        System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects},
    },
    core::Interface as _,
};

/// How often a sleeping vsync thread looks at the Direct3D device when the
/// device can't signal its own removal.
const DEVICE_POLL: Duration = Duration::from_secs(1);

/// What wakes the vsync thread while no window wants a frame: an auto-reset
/// event, signalled by a window that asks for one and by the platform when it
/// stops the thread.
pub(crate) struct VsyncWake(HANDLE);

// SAFETY: an event handle may be signalled and waited on from any thread.
unsafe impl Send for VsyncWake {}
unsafe impl Sync for VsyncWake {}

impl VsyncWake {
    pub(crate) fn new() -> anyhow::Result<Arc<Self>> {
        let event = unsafe { CreateEventW(None, false, false, None) }
            .context("creating the vsync wake event")?;
        Ok(Arc::new(Self(event)))
    }

    /// Wakes the vsync thread if it sleeps; otherwise its next sleep ends at
    /// once, and it finds out why by looking.
    pub(crate) fn wake(&self) {
        unsafe { SetEvent(self.0) }.log_err();
    }

    /// Blocks until [`Self::wake`] or until `device_removed` signals. Without
    /// that event it also returns after [`DEVICE_POLL`], for the caller to look
    /// at the device itself.
    pub(crate) fn wait(&self, device_removed: Option<HANDLE>) {
        let handles = [self.0, device_removed.unwrap_or_default()];
        let (handles, timeout) = match device_removed {
            Some(_) => (&handles[..], INFINITE),
            None => (&handles[..1], DEVICE_POLL.as_millis() as u32),
        };
        if unsafe { WaitForMultipleObjects(handles, false, timeout) } == WAIT_FAILED {
            log::error!(
                "waiting for a frame request failed: {}",
                std::io::Error::last_os_error()
            );
            // Never spin on a wait that can't block.
            std::thread::sleep(DEVICE_POLL);
        }
    }
}

impl Drop for VsyncWake {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) }.log_err();
    }
}

/// Whether one window wants a frame at the next vertical blank. The window and
/// the vsync thread each hold one.
#[derive(Clone)]
pub(crate) struct FrameDemand {
    wanted: Arc<AtomicBool>,
    wake: Arc<VsyncWake>,
}

impl FrameDemand {
    pub(crate) fn new(wake: Arc<VsyncWake>) -> Self {
        Self {
            wanted: Arc::new(AtomicBool::new(false)),
            wake,
        }
    }

    /// Asks for a frame: the vsync thread invalidates the window at the next
    /// vertical blank, or at once if it was asleep. Asking again before then
    /// changes nothing.
    pub(crate) fn request(&self) {
        if !self.wanted.swap(true, Ordering::AcqRel) {
            self.wake.wake();
        }
    }

    pub(crate) fn is_wanted(&self) -> bool {
        self.wanted.load(Ordering::Acquire)
    }

    /// Takes the request, for the vsync thread to serve it.
    pub(crate) fn take(&self) -> bool {
        self.wanted.swap(false, Ordering::AcqRel)
    }
}

/// Signals when the Direct3D device is removed, so that the vsync thread hears
/// of it while it sleeps. It looked at the device on every frame before.
pub(crate) struct DeviceRemovedEvent {
    event: Option<HANDLE>,
    registration: Option<(ID3D11Device4, u32)>,
}

impl DeviceRemovedEvent {
    pub(crate) fn new(device: &ID3D11Device) -> Self {
        let event = unsafe { CreateEventW(None, false, false, None) }
            .context("creating the device removal event")
            .log_err();
        let mut this = Self {
            event,
            registration: None,
        };
        this.watch(device);
        this
    }

    /// Watches `device` in place of the one before it.
    pub(crate) fn watch(&mut self, device: &ID3D11Device) {
        self.unregister();
        let Some(event) = self.event else {
            return;
        };
        self.registration = device
            .cast::<ID3D11Device4>()
            .and_then(|device| {
                let cookie = unsafe { device.RegisterDeviceRemovedEvent(event) }?;
                Ok((device, cookie))
            })
            .context("registering for the removal of the Direct3D device")
            .log_err();
    }

    /// The event to wait on, when the device signals it.
    pub(crate) fn handle(&self) -> Option<HANDLE> {
        self.registration.as_ref().and(self.event)
    }

    fn unregister(&mut self) {
        if let Some((device, cookie)) = self.registration.take() {
            unsafe { device.UnregisterDeviceRemoved(cookie) };
        }
    }
}

impl Drop for DeviceRemovedEvent {
    fn drop(&mut self) {
        self.unregister();
        if let Some(event) = self.event.take() {
            unsafe { CloseHandle(event) }.log_err();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn a_request_is_taken_once_and_wakes_once() {
        let wake = VsyncWake::new().unwrap();
        let demand = FrameDemand::new(wake.clone());
        assert!(!demand.is_wanted());
        assert!(!demand.take());

        demand.request();
        demand.request();
        assert!(demand.is_wanted());
        // The request signalled the event, so a wait returns at once.
        let start = Instant::now();
        wake.wait(None);
        assert!(start.elapsed() < DEVICE_POLL / 2);

        assert!(demand.take());
        assert!(!demand.take());
        assert!(!demand.is_wanted());
    }

    #[test]
    fn a_request_from_another_thread_ends_the_wait() {
        let wake = VsyncWake::new().unwrap();
        let demand = FrameDemand::new(wake.clone());
        // A second event that nothing signals stands in for the device's.
        let never = unsafe { CreateEventW(None, false, false, None) }.unwrap();
        let asker = std::thread::spawn({
            let demand = demand.clone();
            move || {
                std::thread::sleep(Duration::from_millis(50));
                demand.request();
            }
        });
        let start = Instant::now();
        wake.wait(Some(never));
        let waited = start.elapsed();
        asker.join().unwrap();
        unsafe { CloseHandle(never) }.unwrap();
        assert!(
            waited >= Duration::from_millis(40),
            "woke early: {waited:?}"
        );
        assert!(demand.take());
    }

    #[test]
    fn without_a_device_event_the_wait_ends_for_a_look_at_the_device() {
        let wake = VsyncWake::new().unwrap();
        let start = Instant::now();
        wake.wait(None);
        let waited = start.elapsed();
        assert!(waited >= DEVICE_POLL - Duration::from_millis(100));
        assert!(waited < DEVICE_POLL * 3);
    }
}
