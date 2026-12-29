//! The user's subagent settings: the Subagents switch, the limits and the
//! profiles.
//!
//! They are written here for the settings page and for `jush agent profiles`
//! alike, after the same checks:
//!
//! - A profile's name and texts follow the accounts service's rules.
//! - Its model is checked against its entry's catalog as a conversation's model
//!   settings are, and stored with its effort explicit.
//!
//! Each change reaches the user's pages as the `subagents` part, and the next
//! spawn of every conversation reads it, since a spawn reads the settings each
//! time. A change of a profile also reaches live subagent conversations
//! (`crates/backend-user-shard/src/conversation/agents.rs`).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use jush_backend_accounts::subagents::{self, ContextRefusal, ProfileTextError};
use jush_backend_database::StorageError;
use jush_backend_database::subagents::{ProfileRefusal as Stored, SubagentChange};
use jush_backend_device_access::transition::ChangeRefusal;
use jush_backend_page_sync::Part;
use jush_web_api_protocol::conversations::ModelSettings;
use jush_web_api_protocol::ids::{ConversationId, ProfileId};
use jush_web_api_protocol::subagents::{NewProfile, ProfilePatch, SubagentProfile, SubagentsPatch};
use tokio::sync::Notify;

use super::Shard;

/// A save asks for fresh reads, not a replay of its values. Only a read
/// that starts after the save can satisfy it. An active family reads its
/// workflow independently of other families, which may be on slow devices.
#[derive(Default)]
pub(super) struct ProfileUpdates(RefCell<HashMap<Refresh, Pass>>);

#[derive(Clone, PartialEq, Eq, Hash)]
enum Refresh {
    Commands,
    RetryCommands,
    LiveRoots,
    Family(ConversationId),
}

enum Pass {
    Queued(Rc<Notify>),
    Reading(Rc<Notify>),
}

impl Pass {
    fn done(&self) -> Rc<Notify> {
        match self {
            Self::Queued(done) | Self::Reading(done) => done.clone(),
        }
    }
}

/// Why a profile was not written.
#[derive(Debug, thiserror::Error)]
pub enum ProfileRefusal {
    /// A name or a text breaks its rule.
    #[error(transparent)]
    Text(#[from] ProfileTextError),
    /// The Context needs a model of the profile's own, or one its model
    /// offers.
    #[error(transparent)]
    Context(#[from] ContextRefusal),
    #[error(transparent)]
    Stored(#[from] Stored),
    /// The model is outside the user's scope, unlisted, or does not offer
    /// the effort or the tier.
    #[error(transparent)]
    Model(ChangeRefusal),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

impl Shard {
    /// Sets what `patch` names of the user's Subagents switch and limits.
    pub async fn patch_subagents(&self, patch: SubagentsPatch) -> Result<(), StorageError> {
        let switch = patch.enabled.is_some();
        let change = self.services().control.set_subagents(self.user().clone(), patch).await?;
        if switch && let Some(done) = self.refresh_commands(change) {
            done.notified().await;
        }
        if change != SubagentChange::Unchanged {
            self.mark_subagents();
        }
        Ok(())
    }

    /// Creates the user's profile `profile`, enabled or not.
    pub async fn create_profile(
        &self,
        mut profile: NewProfile,
        enabled: bool,
    ) -> Result<SubagentProfile, ProfileRefusal> {
        subagents::check_new(&profile)?;
        let checked = match &profile.model {
            Some(model) => Some(self.profile_model(model).await?),
            None => None,
        };
        subagents::check_context(
            checked.as_ref().map(|(model, window)| (model.model_id.as_str(), *window)),
            profile.context_limit,
        )?;
        profile.model = checked.map(|(model, _)| model);
        let (created, change) = self
            .services()
            .control
            .create_profile(self.user().clone(), profile, enabled)
            .await??;
        self.profiles_changed(change);
        Ok(created)
    }

    /// Applies `patch` to the user's profile `id`. Turning it on or off
    /// checks nothing else, so an unavailable profile can be disabled and
    /// enabled as it is.
    pub async fn patch_profile(
        &self,
        id: ProfileId,
        mut patch: ProfilePatch,
    ) -> Result<SubagentProfile, ProfileRefusal> {
        subagents::check_patch(&patch)?;
        // The model the profile has after the patch, with its window: the
        // patch's, or the stored one's when the patch names a Context alone.
        let model = match &patch.model {
            Some(Some(model)) => Some(self.profile_model(model).await?),
            Some(None) => None,
            None => match patch.context_limit {
                Some(Some(_)) => match self.stored_profile(&id).await?.model {
                    Some(stored) => Some(self.profile_model(&stored).await?),
                    None => None,
                },
                _ => None,
            },
        };
        if let Some(chosen) = patch.context_limit {
            subagents::check_context(
                model.as_ref().map(|(model, window)| (model.model_id.as_str(), *window)),
                chosen,
            )?;
        }
        let window = model.as_ref().map(|(_, window)| *window);
        if let Some(Some(_)) = patch.model {
            patch.model = Some(model.map(|(model, _)| model));
        }
        let (profile, change) = self
            .services()
            .control
            .patch_profile(self.user().clone(), id, move |stored| {
                subagents::merge(stored, patch, window)
            })
            .await??;
        self.profiles_changed(change);
        Ok(profile)
    }

    /// Deletes the user's profile `id`.
    pub async fn delete_profile(&self, id: ProfileId) -> Result<(), ProfileRefusal> {
        let change = self.services().control.delete_profile(self.user().clone(), id).await??;
        self.profiles_changed(change);
        Ok(())
    }

    /// `model` as a profile stores it, checked against the entry's catalog,
    /// with the model's first effort when it names none, and the model's
    /// context window, which a profile's Context is checked against.
    pub(crate) async fn profile_model(
        &self,
        model: &ModelSettings,
    ) -> Result<(ModelSettings, u32), ProfileRefusal> {
        let selection = self
            .chosen_selection(model)
            .await
            .map_err(ProfileRefusal::Model)?;
        let settings = ModelSettings {
            provider_id: model.provider_id.clone(),
            model_id: selection.model.id.clone(),
            thinking_effort: selection.thinking_effort().map(str::to_owned),
            service_tier_id: selection.service_tier_id.clone(),
        };
        Ok((settings, selection.model.context_window))
    }

    /// The user's profile `id` as stored.
    async fn stored_profile(&self, id: &ProfileId) -> Result<SubagentProfile, ProfileRefusal> {
        let settings = self
            .services()
            .control
            .subagent_settings(self.user().clone())
            .await?;
        settings
            .profiles
            .into_iter()
            .find(|profile| profile.id == *id)
            .ok_or(Stored::NotFound.into())
    }

    fn mark_subagents(&self) {
        self.services().sync.mark(self.user(), Part::Subagents);
    }

    fn profiles_changed(&self, change: SubagentChange) {
        if change != SubagentChange::Unchanged {
            self.mark_subagents();
        }
        // The command set depends on whether spawning is possible, not on
        // individual names or models. A live member that takes a different
        // setup refreshes its own commands with that setup.
        self.refresh_commands(change);
        // Even a repeat save can retry a failed setup write or pick up a
        // workflow file that changed on the device.
        self.request_refresh(Refresh::LiveRoots);
    }

    /// Even a repeat of a committed switch waits for its command update.
    /// With no update pending, only a failed read or install needs a retry.
    fn refresh_commands(&self, change: SubagentChange) -> Option<Rc<Notify>> {
        if change == SubagentChange::Availability {
            return Some(self.request_refresh(Refresh::Commands));
        }
        if let Some(pass) = self.profile_updates.0.borrow().get(&Refresh::Commands) {
            return Some(pass.done());
        }
        self.agent().commands_need_retry().then(|| self.request_refresh(Refresh::RetryCommands))
    }

    pub(crate) async fn refresh_live_subagent_profiles(&self, root: &ConversationId) {
        self.request_refresh(Refresh::Family(root.clone())).notified().await;
    }

    /// The caller can wait for this pass on the shard before yielding. A
    /// later save queues at most one further pass, never a competing read.
    fn request_refresh(&self, key: Refresh) -> Rc<Notify> {
        let mut updates = self.profile_updates.0.borrow_mut();
        if let Some(Pass::Queued(done)) = updates.get(&key) {
            return done.clone();
        }
        let done = Rc::new(Notify::new());
        if updates.insert(key.clone(), Pass::Queued(done.clone())).is_none() {
            let shard = self.this();
            self.tasks().spawn_local(async move { shard.run_refresh(key).await });
        }
        done
    }

    async fn run_refresh(&self, key: Refresh) {
        loop {
            let done = {
                let mut updates = self.profile_updates.0.borrow_mut();
                let pass = updates.get_mut(&key).expect("queued a read");
                let done = pass.done();
                *pass = Pass::Reading(done.clone());
                done
            };
            let result = match &key {
                Refresh::Commands => self.agent().adopt_toolset().await,
                Refresh::RetryCommands => self.agent().retry_commands().await,
                Refresh::LiveRoots => Ok(self.refresh_live_roots().await),
                Refresh::Family(root) => Ok(self.read_live_subagent_profiles(root).await),
            };
            if let Err(error) = result {
                tracing::error!(
                    event = "subagent_commands.switch_failed",
                    %error,
                    "the open conversations could not update their subagent commands"
                );
            }
            done.notify_waiters();
            let mut updates = self.profile_updates.0.borrow_mut();
            if matches!(updates.get(&key), Some(Pass::Reading(_))) {
                updates.remove(&key);
                return;
            }
        }
    }

    async fn refresh_live_roots(&self) {
        let Ok(live) = self.services().control.live_subagents_for_user(self.user().clone()).await else {
            return;
        };
        // A pool worker can outlive its original root. It then follows its
        // own workflow, just as it does on a change of the workflow file.
        let roots: HashSet<_> = live.into_iter()
            .map(|sub| sub.root_conversation_id.unwrap_or(sub.conversation_id))
            .collect();
        for root in roots {
            self.request_refresh(Refresh::Family(root));
            tokio::task::yield_now().await;
        }
    }
}
