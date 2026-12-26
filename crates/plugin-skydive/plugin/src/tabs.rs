//! The `skydive` kind's tabs on the backend: one for each window of a task on
//! a device.
//!
//! - A connection that starts opens its task's window, unless the window is
//!   open already; the window stays when the connection ends, with what was
//!   written and the last picture.
//! - Once the conversation stops running, the windows of the tasks that ended
//!   close by themselves, one the user looks at once they looked away.
//! - The work's tabs of the kind are the windows the device lists, as one
//!   change (`PluginPort::mirror_tabs`). A window has a number of its own, so
//!   a task that goes on after its window was closed opens a new one, and a
//!   closed one never comes back.
//! - Closing a tab closes the window on its device, which stops the task. A
//!   device that cannot hear of it then closes it when it lists the task
//!   again: the mirroring answers the listed windows whose tab the user
//!   closed.
//!
//! One conversation's work runs one piece at a time.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use jush_command_package_skydive_protocol::skydive::{
    CloseInput, ListInput, ListResult, SkydiveOperation, Task, TaskId, TidyInput, TidyResult,
};
use jush_plugin_interface::{CallKind, PluginError, PluginPort, Tidied};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use jush_web_api_protocol::work::{CreateWorkTab, WorkTab};
use serde_json::{Map, Value};
use tokio::sync::Mutex;

use crate::page;

/// The kind whose tabs the plugin takes part in.
pub const KIND: &str = "skydive";

fn tab_id(on: &DeviceId, task: &TaskId, window: u32) -> String {
    format!("{KIND}-{on}-{}-{window}", task.as_str())
}

/// The task and the window's number of a tab [`tab_id`] named.
fn window_of(tab: &str) -> Option<CloseInput> {
    let (rest, window) = tab.rsplit_once('-')?;
    let (_, task) = rest.rsplit_once('-')?;
    Some(CloseInput { id: TaskId::try_from(task.to_owned()).ok()?, window: window.parse().ok()? })
}

/// One conversation's work at a time.
#[derive(Default)]
pub struct Work {
    locks: RefCell<HashMap<ConversationId, Rc<Mutex<()>>>>,
}

impl Work {
    fn lock(&self, conversation: &ConversationId) -> Rc<Mutex<()>> {
        self.locks.borrow_mut().entry(conversation.clone()).or_default().clone()
    }

    /// Closes the window of a tab its user closed.
    pub async fn removed(&self, conversation: &ConversationId, port: &PluginPort, tab: &WorkTab) {
        let lock = self.lock(conversation);
        let _turn = lock.lock().await;
        close(port, &tab.id).await;
    }

    /// Makes the work's tabs on the port's device its tasks' windows.
    pub async fn sync(&self, conversation: &ConversationId, port: &PluginPort) -> Result<(), PluginError> {
        let lock = self.lock(conversation);
        let _turn = lock.lock().await;
        let listed = page::ask::<ListResult, _>(port, SkydiveOperation::List, ListInput {}, CallKind::Looks).await;
        let tasks = match listed {
            Ok(ListResult { tasks }) => tasks,
            // A stopped device's windows stay as they were until it lists
            // its tasks again.
            Err(failure) if page::stopped(&failure) => return Ok(()),
            Err(failure) => return Err(page::refused(failure)),
        };
        let Some(on) = port.device().await? else {
            return Ok(());
        };
        let tabs = tasks.iter().filter_map(|task| tab(&on, task)).collect();
        for closed in port.on(on.clone()).mirror_tabs(KIND, tabs).await? {
            close(port, &closed).await;
        }
        Ok(())
    }
}

fn tab(on: &DeviceId, task: &Task) -> Option<CreateWorkTab> {
    let data = Map::from_iter([
        ("task".to_owned(), Value::from(task.id.as_str())),
        // What the tab is named by.
        ("surface".to_owned(), Value::from(task.surface.clone())),
    ]);
    Some(CreateWorkTab {
        id: tab_id(on, &task.id, task.window?),
        kind: KIND.into(),
        device: Some(on.clone()),
        data,
        index: None,
    })
}

/// Closes the windows of the tasks that ended, on each device the
/// conversation has one on; those looked at and those of a task at work are
/// left. The closed ones' tabs go once the device tells of it
/// ([`Work::sync`]).
pub async fn tidy(port: &PluginPort) -> Tidied {
    let work = match port.work_tabs().await {
        Ok(work) => work,
        Err(error) => {
            tracing::info!(event = "skydive_window.tidy_failed", %error, "the conversation's tabs were not read");
            return Tidied::Whole;
        }
    };
    let devices: BTreeSet<DeviceId> = work.tabs.into_iter().filter_map(|tab| tab.device).collect();
    let mut tidied = Tidied::Whole;
    for device in devices {
        let port = port.on(device);
        match page::ask::<TidyResult, _>(&port, SkydiveOperation::Tidy, TidyInput {}, CallKind::Looks).await {
            Ok(TidyResult { left }) if left.is_empty() => {}
            Ok(_) => tidied = Tidied::Left,
            // A stopped or offline device's windows wait for the
            // conversation's next stop.
            Err(error) => {
                tracing::info!(event = "skydive_window.tidy_failed", %error, "the ended tasks' windows stay");
            }
        }
    }
    tidied
}

/// Closes the window of the tab `tab`. One the device cannot close now stays
/// until the device lists it again, when the mirroring answers it.
async fn close(port: &PluginPort, tab: &str) {
    let Some(input) = window_of(tab) else { return };
    if let Err(error) = page::ask::<Task, _>(port, SkydiveOperation::Close, input, CallKind::Operates).await {
        tracing::info!(event = "skydive_window.close_deferred", tab, %error, "a task whose tab was closed stops when its device lists it again");
    }
}
