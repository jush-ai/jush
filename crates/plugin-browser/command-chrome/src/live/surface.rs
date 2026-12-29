//! A tab offered as a surface (`jush_live_view::surface`): a program on the
//! device, such as `jush skydive`, watches and operates it for the agent.
//!
//! The operator joins the hub as a viewer without a panel, and the tab keeps
//! the size it has until the operator leaves: what the user's own view asks for
//! meanwhile waits.

use std::{
    sync::{Arc, Weak},
    time::Duration,
};

use jush_command_package_browser_protocol::live::LiveViewerMessage;
use jush_live_view::{
    input::Item,
    surface::{Offer, Operating},
};
use jush_live_view_protocol::{Platform, ViewerInput};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::driver::operation::{BrowserError, Result};
use crate::live::{
    hub::Hub,
    input::{BrowserInput, Input},
    observers,
    protocol::BrowserViewport,
};
use crate::tabs::tab::BrowserTab;
use crate::traced::SpawnTraced as _;

/// How long a page may take to draw what an input did. One that takes longer
/// is busy, and what it shows by then is what there is to see.
const DRAWS: Duration = Duration::from_secs(2);
/// How long a picture the page drew may take to the tab's capture, which has
/// no way to ask whether one is still coming.
const CAPTURED: Duration = Duration::from_millis(50);

/// Offers `tab` at an address of its own until it closes.
pub(crate) async fn offer(hub: &Arc<Hub>, tab: &BrowserTab, tasks: &TaskTracker) -> Result<String> {
    let surface = TabSurface {
        // The hub keeps the address, not the other way round.
        hub: Arc::downgrade(hub),
        tab: tab.clone(),
        tasks: tasks.clone(),
    };
    jush_live_view::surface::offer(surface, tasks)
        .await
        .map_err(|error| BrowserError::Configuration(format!("the tab could not be offered: {error}")))
}

struct TabSurface {
    hub: Weak<Hub>,
    tab: BrowserTab,
    tasks: TaskTracker,
}

impl Offer for TabSurface {
    type Layout = BrowserViewport;
    type Deliver = BrowserInput;

    fn name(&self) -> String {
        format!("Browser {}", self.tab.id())
    }

    fn ended(&self) -> CancellationToken {
        self.tab.ended().clone()
    }

    fn size(layout: &BrowserViewport) -> (u32, u32) {
        (layout.width, layout.height)
    }

    fn message(&self, input: ViewerInput) -> LiveViewerMessage {
        LiveViewerMessage::Input { tab: self.tab.id().clone(), input }
    }

    async fn drawn(&self) {
        // A page that waits for its dialog's answer draws nothing.
        let mut dialog = self.tab.state().dialog.watch();
        tokio::select! {
            _ = dialog.wait_for(|dialog| dialog.is_some()) => {}
            // A page that is being replaced fails, and has nothing to draw.
            _drawn = tokio::time::timeout(DRAWS, observers::drawn(&self.tab)) => {}
        }
        tokio::time::sleep(CAPTURED).await;
    }

    async fn join(&self, platform: Platform) -> Option<Operating<Self>> {
        // What the hub could not do is about a panel, which this viewer
        // never has.
        let hub = self.hub.upgrade()?;
        let operation = self.tab.operate();
        let (membership, _notices) = hub.join().await.ok()?;
        let view = membership.watch(Some(&self.tab)).await?;
        self.observe(hub);
        let (input, delivery) = Input::start(
            &self.tasks,
            self.tab.ended().clone(),
            BrowserInput::operator(platform == Platform::Mac),
        );
        input.control(Item::Watch(Some(self.tab.clone()))).await;
        // The operation ends first: the hub sizes the tab again as the
        // membership ends.
        Some(Operating { view, input, delivery, membership: Box::new((operation, membership)) })
    }
}

impl TabSurface {
    /// Starts the tab's observer, which opens the lists of selects in the page,
    /// where the pictures show them. It starts beside the pictures, since a
    /// navigation that never commits holds it.
    fn observe(&self, hub: Arc<Hub>) {
        let tab = self.tab.clone();
        self.tasks.spawn_traced(async move {
            let observed = tokio::select! {
                () = tab.ended().cancelled() => return,
                observed = hub.observer(&tab) => observed,
            };
            if let Err(error) = observed {
                tracing::warn!(event = "surface.observer_failed", tab = %tab.id(), %error, "an operated tab has no observer, so the lists of its selects show in no picture");
            }
        });
    }
}
