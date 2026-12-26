//! A device offered as a surface (`jush_live_view::surface`): a program on
//! this computer, such as `jush skydive`, watches and operates it for the
//! agent.
//!
//! The operator joins the device's capture as one more viewer, of the lit
//! display, and the window shows it as the agent's use of the device. The
//! device keeps its controls meanwhile: one that is turned or folded gives the
//! operator pictures of its new size.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use jush_command_package_mobile_protocol::mobile::SCREENSHOT_LONG_SIDE;
use jush_live_view::{
    input::{Input, Item},
    stream::StreamHandle,
    surface::{Offer, Operating},
    viewer::{Shares, share},
};
use jush_live_view_protocol::{Platform, ViewerInput};
use tokio::time::{Instant, sleep_until, timeout_at};
use tokio_util::sync::CancellationToken;

use super::{DeviceInput, Giver, Hub, Layout, Shows};
use crate::{
    devices::{AgentUsing, OpenDevice},
    error::MobileError,
};

/// How long an app that draws something else meanwhile, such as a blinking
/// cursor or a pressed row, takes to show what an input did: the systems' own
/// apps took up to 0.27 s on a simulator and 0.30 s on an emulator.
const SHOWS: Duration = Duration::from_millis(300);
/// How long a device may take to draw anything after an input: a page that
/// loads for the first time took up to 1.6 s, and drew nothing until then. One
/// that drew nothing by then has nothing new to show.
const DRAWS: Duration = Duration::from_secs(2);

/// The last input of an operator that the device took: when it had, and how
/// many pictures the device had drawn before.
#[derive(Clone, Copy)]
pub(super) struct Took {
    pub at: Instant,
    pub drawn: u64,
}

/// Offers `open` at an address of its own until it closes.
pub(super) async fn offer(hub: &Arc<Hub>, open: &Arc<OpenDevice>) -> Result<String, MobileError> {
    let surface = DeviceSurface { hub: hub.clone(), open: open.clone(), took: Arc::default() };
    jush_live_view::surface::offer(surface, &hub.tasks)
        .await
        .map_err(|error| MobileError::Failed(format!("{} could not be offered: {error}", open.handle)))
}

struct DeviceSurface {
    hub: Arc<Hub>,
    open: Arc<OpenDevice>,
    took: Arc<Mutex<Option<Took>>>,
}

impl Offer for DeviceSurface {
    type Layout = Layout;
    type Deliver = DeviceInput;

    /// The name its window shows and the handle the commands take.
    fn name(&self) -> String {
        format!("{} {}", self.open.name, self.open.handle)
    }

    fn ended(&self) -> CancellationToken {
        self.open.closed.clone()
    }

    fn size(layout: &Layout) -> (u32, u32) {
        (layout.points.x.round() as u32, layout.points.y.round() as u32)
    }

    fn message(&self, input: ViewerInput) -> ViewerInput {
        input
    }

    /// Neither platform tells when an app drew what an input did, so this is
    /// the first picture since the input began, and a moment more. What a
    /// device takes no notice of, such as a pointer that moves above the
    /// screen, waits for nothing.
    async fn drawn(&self) {
        let Some(took) = *self.took.lock().expect("the last input is intact") else { return };
        let mut drawn = self.open.device.drawn();
        let drew = async {
            let _drew = drawn.wait_for(|drawn| *drawn > took.drawn).await;
        };
        let (_drew, ()) = tokio::join!(timeout_at(took.at + DRAWS, drew), sleep_until(took.at + SHOWS));
    }

    async fn join(&self, platform: Platform) -> Option<Operating<Self>> {
        let shows = Shows::of(&self.open, None)?;
        let viewer = self.hub.viewer();
        let (handle, fit, view) = self.hub.join(&self.open, &shows, viewer);
        // As large as the agent sees the screen itself; a window that shows it
        // larger has the capture larger.
        let pixels = shows.screen.borrow().pixels;
        fit.show(viewer, share((SCREENSHOT_LONG_SIDE, SCREENSHOT_LONG_SIDE), pixels));
        // The operator lets go of what it holds as it leaves, also of a device
        // that closed, which may stay booted: only its input's end ends this.
        let (input, delivery) = Input::start(
            &self.hub.tasks,
            CancellationToken::new(),
            DeviceInput { giver: Giver::Program(self.took.clone()), mac: platform == Platform::Mac },
        );
        input.control(Item::Watch(Some(self.open.clone()))).await;
        let membership = Membership {
            hub: self.hub.clone(),
            open: self.open.clone(),
            shows,
            handle,
            fit,
            viewer,
            _using: self.open.agent_uses(),
        };
        Some(Operating { view, input, delivery, membership: Box::new(membership) })
    }
}

/// The operator's place among the device's viewers, left as it drops.
struct Membership {
    hub: Arc<Hub>,
    open: Arc<OpenDevice>,
    shows: Shows,
    handle: Arc<StreamHandle<Layout>>,
    fit: Shares,
    viewer: u64,
    _using: AgentUsing,
}

impl Drop for Membership {
    fn drop(&mut self) {
        self.fit.leave(self.viewer);
        self.hub.leave(&self.open, &self.shows, &self.handle, self.viewer);
    }
}
