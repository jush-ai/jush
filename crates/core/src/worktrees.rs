//! The linked worktrees of the directories the core's starter follows
//! (`Starter::followed_directories`), as the user's runners report them.
//!
//! Each connected runner is told its device's directories when it connects and
//! whenever they change, and reports each one's worktrees
//! (`crates/runner-device/src/worktrees.rs`). The starter hears the reports
//! one after another, in the order they came.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

use jush_runner_protocol::wire::LinkedWorktree;
use jush_shared_gates::SerialGate;
use jush_web_api_protocol::ids::DeviceId;

use crate::Core;

/// The core's part.
#[derive(Default)]
pub(crate) struct WorktreesHeld {
    /// The directories each runner was told last.
    told: RefCell<HashMap<DeviceId, BTreeSet<String>>>,
    /// Orders the reports.
    reports: SerialGate,
}

impl Core {
    /// The directories the starter follows changed: every connected runner
    /// whose device's differ from what it was told hears them.
    pub async fn followed_directories_changed(&self) {
        let mut directories = match self.starter().followed_directories().await {
            Ok(directories) => directories,
            Err(error) => {
                // The runners keep the directories they were told last,
                // until the next change or connection tells them again.
                tracing::warn!(event = "worktrees.directories_unread", error = &error as &dyn std::error::Error, "the runners were not told of the directories whose worktrees they report");
                return;
            }
        };
        let mut told = self.worktrees.told.borrow_mut();
        told.retain(|device, _| self.devices().connected(device));
        // A device whose last directory went is told it has none, so that one
        // followed again is new to it.
        for device in told.keys() {
            directories.entry(device.clone()).or_default();
        }
        for (device, directories) in directories {
            let Some(link) = self.devices().link(&device) else {
                continue;
            };
            if told.get(&device) == Some(&directories) {
                continue;
            }
            link.projects(directories.iter().cloned().collect());
            told.insert(device, directories);
        }
    }

    /// `device`'s runner connected: it holds no directories, so it is told
    /// them again, and reports every one's worktrees.
    pub(crate) async fn directories_presence(&self, device: &DeviceId) {
        self.worktrees.told.borrow_mut().remove(device);
        self.followed_directories_changed().await;
    }

    /// `device`'s runner reported the worktrees of `directory`, which the
    /// starter hears after the reports before it.
    pub(crate) fn worktrees_reported(&self, device: &DeviceId, directory: String, worktrees: Vec<LinkedWorktree>) {
        let core = self.this();
        let device = device.clone();
        // Tasks start in the order they were spawned, so the reports take
        // their turns in the order they came.
        self.tasks().spawn_local(async move {
            let _turn = core.worktrees.reports.acquire().await;
            if let Err(error) = core.starter().worktrees_reported(&device, directory, worktrees).await {
                tracing::warn!(event = "worktrees.store_failed", device_id = %device, error = &error as &dyn std::error::Error, "a directory's worktrees were not stored");
            }
        });
    }

    /// Waits until the starter heard the reports that came before, so what
    /// follows a move finds the worktree a command added right before it.
    pub(crate) async fn worktrees_heard(&self) {
        // A report that came before the caller has its task spawned, which
        // takes its turn once this one yields.
        tokio::task::yield_now().await;
        drop(self.worktrees.reports.acquire().await);
    }
}
