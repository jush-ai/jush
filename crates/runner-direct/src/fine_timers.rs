//! Timers that wake on time while a runner's peer is connected.
//!
//! QUIC spreads what it sends over time, a few milliseconds' worth at each
//! wake. Windows wakes a sleeping thread only every 15.6 ms unless a process
//! asks for more, which leaves most of a link unused: about 3 MB/s where 18
//! would go. The finer clock costs power, so it is asked for only while a peer
//! that needs it lives.

/// Asks for timers of 1 ms, until it is dropped.
pub(crate) struct FineTimers(());

impl FineTimers {
    pub(crate) fn hold() -> Self {
        #[cfg(windows)]
        // SAFETY: the call takes a number and touches no memory; each is
        // matched by the one in `drop`.
        #[allow(unsafe_code)]
        unsafe {
            windows_sys::Win32::Media::timeBeginPeriod(1);
        }
        Self(())
    }
}

impl Drop for FineTimers {
    fn drop(&mut self) {
        #[cfg(windows)]
        // SAFETY: as in `hold`, whose call this ends.
        #[allow(unsafe_code)]
        unsafe {
            windows_sys::Win32::Media::timeEndPeriod(1);
        }
    }
}
