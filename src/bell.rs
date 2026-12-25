//! Waits for keys and for the background threads at the same time, so that neither has to wait
//! for a timer.

use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::ptr;
use std::time::Duration;

/// The background threads ring it when they have news.
pub struct Bell {
    event: OwnedHandle,
    /// The input of this console, whatever the standard input is.
    keys: File,
}

impl Bell {
    pub fn new() -> io::Result<Self> {
        let keys = File::options().read(true).write(true).open("CONIN$")?;
        // SAFETY: the pointers may be null, the new handle belongs to nobody else.
        let event = unsafe {
            let event = CreateEventW(ptr::null(), 0, 0, ptr::null());
            if event.is_null() {
                return Err(io::Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(event)
        };
        Ok(Self { event, keys })
    }

    /// If nobody waits now, the next wait ends at once.
    pub fn ring(&self) {
        // SAFETY: the handle is open.
        unsafe { SetEvent(self.event.as_raw_handle()) };
    }

    /// Waits until it rings, something is pressed or the time is up.
    pub fn wait(&self, limit: Duration) -> io::Result<()> {
        const WAIT_FAILED: u32 = u32::MAX;
        let handles = [self.event.as_raw_handle(), self.keys.as_raw_handle()];
        // One more: a wait that is cut to whole milliseconds would end too early.
        let limit = limit.as_millis() as u32 + 1;
        // SAFETY: the handles are open, and there are as many as it is told.
        let result =
            unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, limit) };
        if result == WAIT_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateEventW(
        security: *const u8,
        manual_reset: i32,
        initial_state: i32,
        name: *const u16,
    ) -> RawHandle;
    fn SetEvent(event: RawHandle) -> i32;
    fn WaitForMultipleObjects(
        count: u32,
        handles: *const RawHandle,
        wait_all: i32,
        milliseconds: u32,
    ) -> u32;
}
