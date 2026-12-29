//! Changes of a conversation (`crates/core-device-access/src/transition.rs`, §
//! Lifecycle access).
//!
//! Every change goes through one entry, `Core::transition`.
//!
//! - A change of the record's settings, such as the model's, waits while a
//!   transition holds the conversation, and is then applied as if it arrived
//!   afterwards. The model settings change one at a time (`settings.rs`).
//! - A release is a transition. It holds the conversation, with its idle tree
//!   reserved, its file transfers, user streams and the one-shot calls admitted
//!   like them ended, and its file gate reserved. It commits, then tells the
//!   connected devices the conversation reaches to let go of it, and waits for
//!   none (`crates/core/src/lifecycle/conversations.rs`).
//! - A leave of a device the conversation reached applies at once and waits
//!   for no device, whatever the conversation does, as a move does: the
//!   device leaves, its jobs are asked to stop, those
//!   of a subagent that works there excepted, and it answers; the device hears
//!   the release once they and that subagent ended.
//! - A move stops and waits for nothing: it reads its destination as typed, ends the
//!   transfers and streams, and commits, advancing the execution-context
//!   revision, so each agent's next request names the new place. The commands
//!   running then finish where they started; the device it left hears the
//!   release once they ended. Each move logs one line with its id, its devices,
//!   how long each step took and its outcome.
//!
//! A transition waits for no other work: a conversation that is busy refuses
//! it. The core reserves the idle tree; device access holds the rest and runs the
//! transition's steps (`jush_core_device_access::transition`).

use jush_core_store::StorageError;
use jush_core_store::conversation_index::{
    ConversationChange, ConversationRecord, RecordChange, SettingsChange, TargetSwitch,
};
use jush_core_device_access::access::Leaving;
use jush_core_device_access::{conversation_of, root_of};
use jush_core_device_access::transition::{ChangeRefusal, Switched};
use jush_core_sync::Part;
use jush_shared_gates::{Purpose, Reservation};
use jush_web_api_protocol::conversations::{
    ConversationPatch, ConversationTarget, ConversationUpdate, FieldResult, PatchField,
};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use std::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::Core;

/// How long each step of a move took, in milliseconds, as its log line says.
#[derive(Default)]
struct MoveSteps {
    check: u64,
    transfers: u64,
    commit: u64,
}

impl Core {
    /// Has the devices of the user's conversation `id` let go of it: its open
    /// transfers and streams end, its waits for the user do, and its devices
    /// close its browser and delete its scratch files, one that is away once
    /// it is back. The conversation keeps its history, and holds its devices
    /// again with its next work. A conversation whose work runs refuses.
    pub async fn release(&self, id: &ConversationId) -> Result<(), ChangeRefusal> {
        self.transition(id, RecordChange::Released(true).into()).await
    }

    /// Releases the user's conversations `ids` as [`Self::release`] does,
    /// together with `change`, which runs once every one of them is held and
    /// before any device hears of it. A conversation whose work runs refuses,
    /// and so does an error of `change`: then none is released.
    pub async fn release_with<T, E: From<ChangeRefusal>>(
        &self,
        ids: &[ConversationId],
        change: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        let access = self.device_core();
        let mut trees = Vec::new();
        for id in ids {
            let record = self.owned_record(id).await?;
            trees.push((record, self.reserve_idle_tree(id)?));
        }
        let mut held = Vec::new();
        for (record, tree) in trees {
            let hold = access.hold_for_transition(&record.id, tree).await?;
            if self.control().waiting(&record.id).await.map_err(ChangeRefusal::from)? {
                return Err(ChangeRefusal::TurnInFlight.into());
            }
            held.push((record, hold));
        }
        let changed = change.await?;
        for (record, _hold) in &held {
            if let Err(error) = access.release(record).await {
                // `change` is made: the devices keep what they hold of the
                // conversation until it is released again.
                tracing::warn!(event = "conversation.release_failed", conversation = %record.id, %error, "a conversation's devices were not told to let go of it");
                continue;
            }
            self.stop_idle(&record.id);
            self.mark(Part::Conversation(record.id.clone()));
        }
        Ok(changed)
    }

    /// Applies `change` to the user's conversation `id`, and shows it on the
    /// user's pages.
    pub async fn transition(
        &self,
        id: &ConversationId,
        change: ConversationChange,
    ) -> Result<(), ChangeRefusal> {
        self.transition_switching(id, change, &CancellationToken::new()).await.map(drop)
    }

    /// Moves the user's conversation `id` to `to` through `transition`,
    /// answering the move made; none when it runs there already. `cancel`
    /// ends the move until its commit starts, which it then does not
    /// interrupt.
    pub(crate) async fn move_to(
        &self,
        id: &ConversationId,
        to: ConversationTarget,
        cancel: &CancellationToken,
    ) -> Result<Option<Switched>, ChangeRefusal> {
        self.transition_switching(id, ConversationChange::Target(to), cancel).await
    }

    /// `transition`, answering the switch it made when `change` is a target
    /// switch that moved the conversation.
    async fn transition_switching(
        &self,
        id: &ConversationId,
        change: ConversationChange,
        cancel: &CancellationToken,
    ) -> Result<Option<Switched>, ChangeRefusal> {
        // A change of what the summary says goes to every page; one of the
        // metadata alone only to the pages that show the conversation.
        let summarized = matches!(
            change,
            ConversationChange::Target(_)
                | ConversationChange::Settings(_)
                | ConversationChange::Record(RecordChange::Released(_))
        );
        let switched = self.apply_change(id, change, cancel).await;
        if switched.is_ok() || matches!(switched, Err(ChangeRefusal::SettingsRefresh(_))) {
            self.mark(if summarized { Part::Conversation(id.clone()) } else { Part::Metadata(id.clone()) });
        }
        switched
    }

    async fn apply_change(
        &self,
        id: &ConversationId,
        change: ConversationChange,
        cancel: &CancellationToken,
    ) -> Result<Option<Switched>, ChangeRefusal> {
        let access = self.device_core();
        let record = self.owned_record(id).await?;
        match change {
            ConversationChange::Target(to) => self.move_conversation(&record, to, cancel).await,
            ConversationChange::Settings(change) => {
                // A settings change waits while a transition holds the
                // conversation, then takes its turn after the changes and
                // opens that came first.
                let slot = self.conversations().slot(&record.id);
                let _admitted = slot.file_gate().enter(Purpose::Demand).await;
                let _turn = slot.settings.acquire().await;
                self.change_settings(&record.id, change).await.map(|()| None)
            }
            ConversationChange::Record(RecordChange::Leave(device)) => {
                // A leave holds nothing and waits for no work: it ends the
                // conversation's jobs on the device except those of a
                // subagent that works there
                // (`crates/core-device-access/src/transition.rs`).
                let removed = access.leave(&record, device.clone()).await?;
                if removed {
                    self.release_left(&record.id, device);
                }
                Ok(None)
            }
            ConversationChange::Record(RecordChange::Released(true)) => {
                let tree = self.reserve_idle_tree(&record.id)?;
                let _hold = access.hold_for_transition(&record.id, tree).await?;
                if self.control().waiting(&record.id).await? { return Err(ChangeRefusal::TurnInFlight) }
                access.release(&record).await?;
                self.stop_idle(&record.id);
                Ok(None)
            }
            ConversationChange::Record(change) => {
                let prompt = matches!(change, RecordChange::SystemPrompt(_));
                // The commands it names, or the versions of the plugins they
                // come from.
                let renews_commands = matches!(change, RecordChange::Commands(_) | RecordChange::PluginVersions(_));
                let limits_context = matches!(change, RecordChange::ContextLimit(_));
                let offers_changed = if let RecordChange::PluginVersions(versions) = &change {
                    let (owner, previous) = self.store().conversation_plugin_versions(record.id.clone()).await?;
                    // Report where to edit before validating the proposed
                    // versions. The transaction checks ownership again.
                    if owner != record.id { return Err(ChangeRefusal::InheritedSettings(owner)) }
                    self.plugins()
                        .check_versions(versions)
                        .map_err(|error| ChangeRefusal::PluginVersions(error.to_string()))?;
                    previous.keys().chain(versions.keys()).any(|plugin| {
                        previous.get(plugin) != versions.get(plugin) && self.plugins().contributes_offers(plugin)
                    })
                } else { false };
                {
                    // A field update waits while a transition holds the
                    // conversation, and applies as if it arrived afterwards.
                    let _admitted = self
                        .conversations()
                        .slot(&record.id)
                        .file_gate()
                        .enter(Purpose::Demand)
                        .await;
                    if let RecordChange::Reach(device) = &change {
                        if record.target.device == *device {
                            return Err(ChangeRefusal::DeviceIsPrimary);
                        }
                    }
                    access.commit(&record.id, change).await?;
                }
                // The record holds the change, which a tree that opens later
                // reads; a live tree takes it from its agents' next requests.
                let root = root_of(&record.id);
                if limits_context {
                    self.agent().context_limit_changed(&root).await;
                }
                if offers_changed {
                    self.control().offers_changed(Some(std::slice::from_ref(&record.id))).await;
                }
                if prompt || renews_commands {
                    self.adopt_agent_settings(&record.id, renews_commands).await?;
                }
                Ok(None)
            }
        }
    }

    /// Take the snapshot after commit. A lane can follow metadata before
    /// opening its tree, or without ever opening one. Later readers start
    /// with the new settings.
    pub fn settings_readers(&self) -> std::collections::BTreeSet<ConversationId> {
        let mut readers = self.services().sync.followed_conversations(self.user());
        readers.extend(self.agent().opening_roots().iter().map(conversation_of));
        readers.extend(self.agent().live_roots().iter().map(conversation_of));
        readers
    }

    async fn adopt_agent_settings(&self, owner: &ConversationId, commands: bool) -> Result<(), ChangeRefusal> {
        let mut readers = self.settings_readers();
        readers.remove(owner);
        let members = self.store().settings_inheritors(owner.clone(), readers.into_iter().collect()).await?;
        let mut result = Ok(());
        for id in std::iter::once(owner).chain(&members) {
            if let Err(error) = self.agent().adopt_settings(&root_of(id), commands).await {
                tracing::error!(
                    event = "conversation_change.not_adopted", conversation = %id, error,
                    "the live conversation could not load the saved settings"
                );
                result = Err(ChangeRefusal::SettingsRefresh(id.clone()));
            }
            if id != owner { self.mark(Part::Metadata(id.clone())); }
        }
        result
    }

    /// The user's conversation `id` as the index holds it now.
    async fn owned_record(&self, id: &ConversationId) -> Result<ConversationRecord, ChangeRefusal> {
        self.store().conversation(id.clone())
            .await?
            .ok_or(ChangeRefusal::NotFound)
    }

    /// Moves the conversation `record` to `to` at once, the one operation the
    /// page's move and `jush device move` take; none when `to` selects where it
    /// runs already (§ A move). Every move, whatever its outcome, logs one
    /// line.
    async fn move_conversation(
        &self,
        record: &ConversationRecord,
        to: ConversationTarget,
        cancel: &CancellationToken,
    ) -> Result<Option<Switched>, ChangeRefusal> {
        let started = Instant::now();
        let id = uuid::Uuid::new_v4();
        let to_device = to.device.clone();
        let mut steps = MoveSteps::default();
        let moved = self.move_steps(record, to, cancel, &mut steps).await;
        let outcome = match &moved {
            Ok(Some(_)) => "moved",
            Ok(None) => "unchanged",
            Err(_) => "refused",
        };
        let reason = moved.as_ref().err().map(|refusal| refusal.code().0.to_string());
        tracing::info!(
            event = "conversation_move.ended",
            move_id = %id,
            conversation = %record.id,
            from_device_id = %record.target.device,
            device_id = %to_device,
            check_ms = steps.check,
            transfers_ms = steps.transfers,
            commit_ms = steps.commit,
            ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            outcome,
            reason,
            "a conversation move ended"
        );
        moved
    }

    /// The steps of [`move_conversation`](Self::move_conversation), each
    /// timed into `steps`: the check, which `cancel` ends, then the commit,
    /// which it does not.
    async fn move_steps(
        &self,
        record: &ConversationRecord,
        to: ConversationTarget,
        cancel: &CancellationToken,
        steps: &mut MoveSteps,
    ) -> Result<Option<Switched>, ChangeRefusal> {
        let access = self.device_core();
        let slot = self.conversations().slot(&record.id);
        // The starter knows the worktrees the device reported before the
        // move, as a command that adds one and then moves there expects
        // (`crate::worktrees`).
        self.worktrees_heard().await;
        // A destination's directory is stored as typed; its device names it at
        // the first use.
        let step = Instant::now();
        let to = tokio::select! {
            to = access.destination(to) => to,
            () = cancel.cancelled() => Err(ChangeRefusal::Cancelled),
        };
        steps.check = step.elapsed().as_millis() as u64;
        let to = to?;
        if cancel.is_cancelled() {
            return Err(ChangeRefusal::Cancelled);
        }
        // A destination that selects the conversation's own target is no
        // change.
        if self.store().selected(to.clone()).await?.is_ok_and(|to| to == record.target) {
            return Ok(None);
        }
        // Commands still running on an offline device it leaves let go of
        // the conversation (`crates/core-device-access/src/transition.rs`).
        let leaving = self.leaving_offline(record).await?;
        if let Some(device) = &leaving {
            slot.leave_jobs_on(device, Leaving::Following);
        }
        let step = Instant::now();
        let transfers = slot.transfers.close().await;
        steps.transfers = step.elapsed().as_millis() as u64;
        let step = Instant::now();
        let switched = access.switch_target(record, to).await;
        steps.commit = step.elapsed().as_millis() as u64;
        drop(transfers);
        let Some(switched) = switched? else {
            return Ok(None);
        };
        // The plugins know where the conversation works before its pages do,
        // so what they keep by its directory is there when a page reads it.
        let (from, to) = (&switched.switch.from, &switched.switch.to);
        self.plugins()
            .conversation_moved(&record.id, Some((&from.device, &from.path)), (Some(&to.device), &to.path))
            .await;
        if let Some(device) = &leaving {
            self.fail_waiting_for(record, device).await?;
        }
        self.switched(&record.id).await;
        self.refresh_offers(std::slice::from_ref(&record.id)).await;
        let TargetSwitch { from, to } = &switched.switch;
        if from.device != to.device {
            self.release_departed(&record.id, from.device.clone());
        }
        Ok(Some(switched))
    }

    /// Releases `device`, which a move of the conversation `id` left, once
    /// the commands running there ended, as a task of the core; the core's
    /// close ends the wait.
    fn release_departed(&self, id: &ConversationId, device: DeviceId) {
        let core = self.this();
        let id = id.clone();
        self.tasks().spawn_local(async move {
            tokio::select! {
                () = core.device_core().release_departed(&id, &device) => {}
                () = core.closed() => {}
            }
        });
    }

    /// Releases `device`, which a leave of the conversation `id` removed,
    /// once the commands running there and the subagents working there
    /// ended, as a task of the core; the core's close ends the wait.
    fn release_left(&self, id: &ConversationId, device: DeviceId) {
        let core = self.this();
        let id = id.clone();
        self.tasks().spawn_local(async move {
            tokio::select! {
                () = core.device_core().release_left(&id, &device) => {}
                () = core.closed() => {}
            }
        });
    }

    /// What follows a switch the conversation `id` made, under its hold: its
    /// idle watch starts again, since a deadline of the old binding never
    /// releases the new one, and the pages hear that every child works in
    /// the conversation's new directory (`crates/agent-server/src/node/mod.rs`).
    pub(crate) async fn switched(&self, id: &ConversationId) {
        // What it kept of its project's files where it worked is released at
        // once, before anything awaits; its next request keeps where it
        // works now.
        self.project_files().release(id);
        self.shown_searches_moved(id).await;
        self.restart_idle(id);
        self.agent().placement_changed(&root_of(id)).await;
    }

    /// The device a move of `record` leaves while its runner is not connected,
    /// if it does and its commands need no hold to go on there.
    async fn leaving_offline(&self, record: &ConversationRecord) -> Result<Option<DeviceId>, ChangeRefusal> {
        let device = &record.target.device;
        let away = !self.devices().connected(device)
            && !self.starter().keeper().is_some_and(|keeper| keeper.stops_unheld(device))
            && self.store().device(device.clone()).await?.is_some();
        Ok(away.then(|| device.clone()))
    }

    /// Reserves the conversation's live tree while it does nothing by itself: no
    /// action runs or waits, no child is live and no command runs. A
    /// conversation without a live tree runs nothing; one whose tree works
    /// refuses the transition.
    fn reserve_idle_tree(&self, id: &ConversationId) -> Result<Option<Reservation>, ChangeRefusal> {
        if self.control().retain(&root_of(id)) { return Err(ChangeRefusal::TurnInFlight) }
        let Some(tree) = self.agent().tree(&root_of(id)) else {
            return Ok(None);
        };
        // The check and the reservation are one step: no await between them.
        if tree.works() || tree.runs_commands() {
            return Err(ChangeRefusal::TurnInFlight);
        }
        tree.admission()
            .try_reserve()
            .map(Some)
            .ok_or(ChangeRefusal::TurnInFlight)
    }

    /// Fails the jobs that wait for `device`, the offline device the move
    /// of `record` left, with what the agent reads of them: where the
    /// conversation runs now, and that the command did not run
    /// (`crates/core-device-access/src/access.rs`).
    async fn fail_waiting_for(&self, record: &ConversationRecord, device: &DeviceId) -> Result<(), ChangeRefusal> {
        let store = self.store();
        let left = store.device(device.clone())
            .await?
            .map_or_else(|| device.to_string(), |left| left.name);
        let record = store.conversation(record.id.clone())
            .await?
            .ok_or(ChangeRefusal::NotFound)?;
        let target = self.device_core().resolve_target(&record).await?;
        let (_, now) = self.primary_device(&target).await?;
        let reason = format!("This conversation now runs on {now}; this command did not run, since {left} was offline.");
        self.conversations().slot(&record.id).fail_waiting_for(device, &reason);
        Ok(())
    }
}

impl Core {
    /// Applies each field of `patch` to the user's conversation `id` on its
    /// own; a field applied stays applied whatever the others do. None when
    /// the user has no such conversation.
    pub async fn apply_patch(
        &self,
        id: &ConversationId,
        patch: ConversationPatch,
    ) -> Result<Option<ConversationUpdate>, StorageError> {
        let store = self.store();
        let owned = store.conversation(id.clone())
            .await?;
        if owned.is_none() {
            return Ok(None);
        }
        let mut changes: Vec<(Vec<PatchField>, ConversationChange)> = Vec::new();
        // The model settings a patch names are one change, which each of its
        // fields reports.
        let settings_fields: Vec<PatchField> = [
            (patch.model.is_some(), PatchField::Model),
            (patch.thinking_effort.is_some(), PatchField::ThinkingEffort),
            (patch.service_tier_id.is_some(), PatchField::ServiceTierId),
        ]
        .into_iter()
        .filter_map(|(named, field)| named.then_some(field))
        .collect();
        if !settings_fields.is_empty() {
            let change = SettingsChange {
                model: patch.model,
                thinking_effort: patch.thinking_effort,
                service_tier_id: patch.service_tier_id,
            };
            changes.push((settings_fields, ConversationChange::Settings(change)));
        }
        if let Some(profile) = patch.browser_profile {
            changes.push((
                vec![PatchField::BrowserProfile],
                RecordChange::BrowserProfile(profile).into(),
            ));
        }
        if let Some(prompt) = patch.system_prompt {
            changes.push((
                vec![PatchField::SystemPrompt],
                RecordChange::SystemPrompt(prompt).into(),
            ));
        }
        if let Some(commands) = patch.commands {
            changes.push((
                vec![PatchField::Commands],
                RecordChange::Commands(commands).into(),
            ));
        }
        if let Some(versions) = patch.plugin_versions {
            changes.push((
                vec![PatchField::PluginVersions],
                RecordChange::PluginVersions(versions).into(),
            ));
        }
        if let Some(limit) = patch.context_limit {
            changes.push((
                vec![PatchField::ContextLimit],
                RecordChange::ContextLimit(limit).into(),
            ));
        }
        if let Some(target) = patch.target {
            changes.push((vec![PatchField::Target], ConversationChange::Target(target)));
        }
        let mut results = Vec::new();
        for (fields, change) in changes {
            let outcome = self.transition_switching(id, change, &CancellationToken::new()).await;
            for field in fields {
                let result = match &outcome {
                    Ok(_) => FieldResult::Applied { field },
                    Err(refusal) => failed(field, refusal),
                };
                results.push(result);
            }
        }
        let Some(record) = store.conversation(id.clone()).await? else {
            return Ok(None);
        };
        let conversation = self.conversation_summary(record.clone()).await?;
        let metadata = self.conversation_metadata(record).await?;
        Ok(Some(ConversationUpdate {
            conversation,
            metadata,
            results,
        }))
    }
}

fn failed(field: PatchField, refusal: &ChangeRefusal) -> FieldResult {
    if let ChangeRefusal::Storage(error) = refusal {
        tracing::error!(
            event = "conversation_change.failed",
            field = ?field,
            error = error as &dyn std::error::Error,
            "a conversation change failed"
        );
    }
    let (code, http_status) = refusal.code();
    FieldResult::Failed {
        field,
        code,
        message: refusal.to_string(),
        http_status,
    }
}
