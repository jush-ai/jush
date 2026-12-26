//! One capture of the live view for an emulator
//! (`crates/plugin-mobile/command/src/android/mod.rs`): the emulator's one
//! stream of pictures (`screen.rs`), coded for the view by
//! `jush-live-view-coding`.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use jush_live_view::stream::{Capture as _, CaptureEvent};
use jush_live_view_coding::PictureCapture;
use jush_shared_openh264::Load;

use super::screen::{Event, Screen, Subscription};
use crate::driver::DeviceCapture;

/// A running capture; dropping it stops it.
pub struct AndroidCapture {
    capture: PictureCapture,
    _subscription: Subscription,
}

impl AndroidCapture {
    /// Starts capturing the emulator's pictures at most `size`, encoding
    /// them with the hardware encoder or else with the library `load`
    /// reaches.
    pub fn start(screen: &Arc<Screen>, load: Load, size: (u32, u32), fps: u32, bitrate: u32) -> Self {
        let (capture, shown) = PictureCapture::start(load, size, fps, bitrate);
        let subscription = screen.subscribe(size.0.max(size.1), move |event| match event {
            Event::Picture(picture, _) => {
                // A picture across where the capture is upright, or the other
                // way, is from before a turn, which the capture of the
                // turned screen shows instead.
                if (picture.width > picture.height) == (size.0 > size.1) {
                    shown.picture(picture);
                }
            }
            Event::Missed(_) => {}
            Event::Ended(reason) => shown.ended(reason),
        });
        Self { capture, _subscription: subscription }
    }
}

impl DeviceCapture for AndroidCapture {
    fn next(&mut self) -> BoxFuture<'_, Option<CaptureEvent>> {
        Box::pin(self.capture.next())
    }

    fn ack(&self, sequence: u32, window: u32) {
        self.capture.ack(sequence, window);
    }

    fn key_frame(&self) {
        self.capture.key_frame();
    }

    fn encoding(&self, bitrate: u32, fps: u32) {
        self.capture.encoding(bitrate, fps);
    }

    fn repeat(&self) {
        self.capture.repeat();
    }

    fn mark(&self, mark: u32) {
        self.capture.mark(mark);
    }
}
