//! The live half of a dispatch. Prepare outside the writer, then commit
//! the member, its first question and the invoking job's receipt together.
//! A canceled shell must not detach a commit from its session handoff.

use std::any::Any;
use std::rc::Rc;

use futures_util::future::LocalBoxFuture;
use jush_core::control::NativeTools;
use jush_core_device_access::{conversation_of, root_of};
use jush_core_store::conversation_index::{ConversationChange, ConversationRecord, ConversationStart};
use jush_plugin_interface::delivered;
use jush_device_interface::{CommandList, Device as _, FileKind};
use jush_shared_types::{BlockId, NodeId, Sender};
use jush_web_api_protocol::conversations::ConversationTarget;
use jush_web_api_protocol::ids::ConversationId;
use tokio_util::sync::CancellationToken;

use crate::commands::{self, SubagentCapability};
use crate::delegation::{Destination, text};
use crate::index::{Access, Member, Membership, NewMember, Operation, SetupUpdate};
use crate::{AgentCall, AgentCommands, AgentListRow, AgentSent, AgentShown, AgentStarted, ConversationProfiles,
    Runtime, Setup, SetupFor, SubagentSource, resolve_setup};

fn setup_update(profile: Option<&str>, setup: &Setup) -> SetupUpdate {
    SetupUpdate {
        profile: profile.map(str::to_owned),
        can_spawn: setup.child.can_spawn_subagents,
        web_search: setup.child.web_search,
        context_limit: setup.child.context_limit,
        instructions: setup.child.instructions.clone(),
        model: Some(setup.child.model.clone()),
    }
}

/// Maximum characters taken from the initial prompt when no `--description` is given.
const DESCRIPTION_CHARS: usize = 80;

const ROOT_CWD_REFUSAL: &str = "The main agent works in the conversation's directory; move the conversation with `jush device move` to work elsewhere.";

impl Runtime {
    fn this(&self) -> Result<Rc<Self>, String> {
        let control: Rc<dyn Any> = self.core()?.control().clone();
        control.downcast().map_err(|_| "the subagents plugin is not installed".to_owned())
    }

    pub(crate) async fn native_tools(
        &self, root: &NodeId, side: bool, named: Option<&CommandList>,
    ) -> Result<NativeTools, String> {
        if !self.enabled() { return Ok(NativeTools::default()) }
        let id = conversation_of(root);
        let member = self.index.member(id.clone()).await.map_err(text)?;
        let Some(access) = self.index.access(id.clone()).await.map_err(text)? else { return Ok(NativeTools::default()) };
        let shared = matches!(access.membership, Membership::Shared(_));
        let owner = profile_owner(&id, member.as_ref(), &access);
        let spawning = match self.conversation_profiles(&root_of(owner)).await? {
            ConversationProfiles::Off => false,
            ConversationProfiles::Settings => self.index.subagent_settings().await.map_err(text)?.enabled,
            ConversationProfiles::Offered(_) | ConversationProfiles::Unavailable { .. } => true,
        };
        let existing = !shared && (side || !spawning) && !self.index.visible(id).await.map_err(text)?.is_empty();
        let capability = SubagentCapability::for_node(
            side, member.is_some(), member.is_none_or(|m| m.can_spawn), spawning, existing, shared,
        );
        let mut entry = capability.entry();
        if let Some(list) = named && !list.names(&["agent".to_owned()]) {
            // An allowlist can expose individual leaves, not their siblings.
            let names: Vec<_> = ["spawn", "send", "list", "show", "abort", "cwd", "profiles"]
                .into_iter().filter(|leaf| list.names(&["agent".to_owned(), (*leaf).to_owned()])).collect();
            if names.is_empty() { entry = None }
            else if let Some(entry) = &mut entry { entry.text = format!("- jush agent: {}.", names.join(", ")); }
        }
        let owner: Rc<dyn AgentCommands> = self.this()?;
        let weak = Rc::downgrade(&owner);
        Ok(NativeTools {
            revision: capability.revision(), entry, numbered_history: true,
            install: Some(Box::new(move |set| commands::install(set, weak, capability))),
        })
    }
}

impl AgentCommands for Runtime {
    fn dispatch_site(&self, root: &NodeId, call: &str) -> Result<Option<BlockId>, String> {
        let core = self.core()?;
        Ok(core.agent().tree(root).and_then(|tree| tree.root().session().call_block(call)))
    }

    fn spawn<'a>(
        &'a self,
        caller: &'a NodeId,
        call: AgentCall,
        prompt: String,
        profile: Option<String>,
        description: Option<String>,
        cwd: Option<String>,
    ) -> LocalBoxFuture<'a, Result<AgentStarted, String>> {
        Box::pin(async move {
            let caller = conversation_of(caller);
            let owner = self.this()?;
            self.delegation()?.run(async move {
                owner.spawn_subagent(&caller, call, prompt, profile, description, cwd).await
            }).await
        })
    }

    fn send<'a>(
        &'a self,
        caller: &'a NodeId,
        call: AgentCall,
        target: String,
        message: String,
        profile: Option<String>,
    ) -> LocalBoxFuture<'a, Result<AgentSent, String>> {
        Box::pin(async move {
            let caller = conversation_of(caller);
            let owner = self.this()?;
            self.delegation()?.run(async move {
                owner.send_subagent(&caller, call, target, message, profile).await
            }).await
        })
    }

    fn list<'a>(
        &'a self,
        caller: &'a NodeId,
        all: bool,
    ) -> LocalBoxFuture<'a, Result<Vec<AgentListRow>, String>> {
        Box::pin(async move {
            self.list_subagents(&conversation_of(caller), all).await
        })
    }

    fn show<'a>(
        &'a self,
        caller: &'a NodeId,
        target: String,
    ) -> LocalBoxFuture<'a, Result<AgentShown, String>> {
        Box::pin(async move {
            self.show_subagent(&conversation_of(caller), target).await
        })
    }

    fn abort<'a>(
        &'a self,
        caller: &'a NodeId,
        call: AgentCall,
        target: String,
    ) -> LocalBoxFuture<'a, Result<u64, String>> {
        Box::pin(async move {
            let caller = conversation_of(caller);
            let owner = self.this()?;
            self.delegation()?.run(async move {
                owner.abort_subagent_by_caller(&caller, call, target).await
            }).await
        })
    }

    fn cwd<'a>(
        &'a self,
        caller: &'a NodeId,
        dir: Option<String>,
    ) -> LocalBoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            self.subagent_cwd(&conversation_of(caller), dir).await
        })
    }
}

fn profile_owner<'a>(caller: &'a ConversationId, member: Option<&'a Member>, access: &Access) -> &'a ConversationId {
    match access.membership {
        Membership::Shared(_) => caller,
        Membership::Private => member.and_then(|m| m.root_conversation_id.as_ref()).unwrap_or(caller),
    }
}

impl Runtime {
    pub(crate) async fn record(&self, id: &ConversationId) -> Result<ConversationRecord, String> {
        self.core()?.store().conversation(id.clone()).await.map_err(text)?.ok_or_else(|| "the conversation no longer exists".to_owned())
    }

    async fn access(&self, id: &ConversationId) -> Result<Access, String> {
        self.index.access(id.clone()).await.map_err(text)?.ok_or_else(|| "the conversation is no longer available".to_owned())
    }

    async fn setup_from(
        &self, record: &ConversationRecord, parent: Option<&Member>, access: &Access, profile: Option<&str>, purpose: SetupFor,
    ) -> Result<Setup, String> {
        let id = &record.id;
        let model = self.core()?.agent().tree(&root_of(id)).map(|tree| tree.root().session().latest_model())
            .or_else(|| record.model.clone()).ok_or("could not determine the calling conversation's model")?;
        let owner = profile_owner(id, parent, access);
        resolve_setup(
            self, &root_of(owner), model, record.context_limit,
            parent.and_then(|p| p.instructions.clone()), parent.is_none_or(|p| p.web_search), profile, purpose,
        ).await
    }

    /// Re-read the offer, not the event that triggered this pass. A later
    /// change waits for this pass so a slow read cannot undo the newer one.
    pub(crate) async fn refresh_profiles(&self, roots: Option<&[ConversationId]>) {
        if !self.enabled() { return }
        let _order = self.refreshing.lock().await;
        let live = match self.index.live().await {
            Ok(live) => live,
            Err(error) => {
                tracing::warn!(event = "subagent.profiles_unread", %error);
                return;
            }
        };
        let parents = |m: &Member| m.caller_id().or(m.private_parent_id.as_ref()).cloned();
        let mut pending: std::collections::HashMap<_, _> = live.into_iter()
            .filter(|m| roots.is_none_or(|ids| ids.contains(&m.conversation_id)
                || m.root_conversation_id.as_ref().is_some_and(|id| ids.contains(id))
                || m.caller_id().is_some_and(|id| ids.contains(id))))
            .map(|m| (m.conversation_id.clone(), m)).collect();
        // A child that inherits its instructions reads the parent's new
        // setup. Historical links through earlier assignments can cycle.
        while let Some(id) = pending.keys().next().cloned() {
            let mut next = id;
            let mut seen = std::collections::HashSet::new();
            while let Some(parent) = parents(&pending[&next]) {
                if !pending.contains_key(&parent) || !seen.insert(parent.clone()) { break }
                next = parent;
            }
            let member = pending.remove(&next).expect("an outstanding profile");
            if let Err(error) = self.refresh_profile(member).await {
                tracing::warn!(event = "subagent.profile_refresh_failed", subagent = %next, %error);
            }
        }
    }

    async fn refresh_profile(&self, member: Member) -> Result<(), String> {
        let id = &member.conversation_id;
        let access = self.access(id).await?;
        let record = self.record(id).await?;
        let parent = member.caller_id().or(member.private_parent_id.as_ref()).or(member.root_conversation_id.as_ref());
        let (base, settings) = match parent {
            Some(parent) => (self.record(parent).await?, self.index.member(parent.clone()).await.map_err(text)?),
            None => (record.clone(), None),
        };
        let setup = self.setup_from(&base, settings.as_ref(), &access, member.profile.as_deref(), SetupFor::Reopen).await;
        let update = setup.as_ref().ok().and_then(|setup| {
            let child = &setup.child;
            (member.can_spawn != child.can_spawn_subagents || member.web_search != child.web_search
                || member.context_limit != child.context_limit || member.instructions != child.instructions
                || record.model.as_ref() != Some(&child.model))
                .then(|| setup_update(member.profile.as_deref(), setup))
        });
        let available = setup.is_ok();
        if update.is_none() && self.unavailable.borrow().contains(id) != available { return Ok(()) }
        self.delegation()?.refresh_setup(member, access, available, update).await
    }

    async fn spawn_subagent(
        &self, caller: &ConversationId, call: AgentCall, prompt: String, profile: Option<String>,
        description: Option<String>, cwd: Option<String>,
    ) -> Result<AgentStarted, String> {
        let delegation = self.delegation()?;
        let command = delegation.command(caller, &call).await?;
        if let Some(previous) = &command.previous {
            if previous.operation != Operation::Spawn { return Err("the invocation belongs to another operation".to_owned()) }
            return Ok(AgentStarted { number: previous.number, conversation_id: previous.target.to_string() });
        }
        let record = self.record(caller).await?;
        let access = self.access(caller).await?;
        let parent = self.index.member(caller.clone()).await.map_err(text)?;
        if parent.as_ref().is_some_and(|m| !m.can_spawn) {
            return Err("this subagent profile does not allow spawning subagents".to_owned());
        }
        let from = delegation.dispatching(caller, parent.as_ref(), call).await?;
        let setup = self.setup_from(&record, parent.as_ref(), &access, profile.as_deref(), SetupFor::Spawn).await?;
        let target = self.child_target(&record, cwd.as_deref()).await?;
        let description = description.as_deref().map(str::trim).filter(|s| !s.is_empty())
            .map(str::to_owned).unwrap_or_else(|| first_line_preview(&prompt));
        let id = ConversationId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty");
        let settings = match access.membership {
            Membership::Private => Default::default(),
            Membership::Shared(_) => self.core()?.store().agent_settings(caller.clone()).await.map_err(text)?,
        };
        let start = ConversationStart {
            target, model: Some(setup.child.model), context_limit: setup.child.context_limit,
            browser_profile: record.browser_profile, commands: settings.commands, system_prompt: settings.system_prompt,
            plugin_versions: settings.plugin_versions,
        };
        let member = delegation.spawn(NewMember {
            id, start, description, profile, offered: setup.offered, forked_from_number: None,
            dispatch: command.dispatch(from, access, prompt), can_spawn: setup.child.can_spawn_subagents,
            instructions: setup.child.instructions, web_search: setup.child.web_search,
        }).await?;
        tracing::info!(event = "subagent.spawned", spawner = %caller, subagent = %member.conversation_id, number = member.number);
        Ok(AgentStarted { number: member.number, conversation_id: member.conversation_id.to_string() })
    }

    async fn send_subagent(
        &self,
        caller: &ConversationId,
        call: AgentCall,
        target: String,
        message: String,
        profile: Option<String>,
    ) -> Result<AgentSent, String> {
        let delegation = self.delegation()?;
        let command = delegation.command(caller, &call).await?;
        if let Some(previous) = &command.previous && previous.operation != Operation::Appending {
            return Ok(AgentSent {
                number: previous.number,
                reopened: previous.operation == Operation::Reopen,
                stdout: format!("Message already sent to agent #{}.\n", previous.number),
            });
        }
        let caller_record = self.record(caller).await?;
        let caller_sub = self.index.member(caller.clone()).await.map_err(text)?;
        let from = delegation.dispatching(caller, caller_sub.as_ref(), call).await?;
        let access = self.access(caller).await?;
        let (number, description, round) = match &caller_sub {
            Some(sub) => (sub.number, sub.description.clone(), sub.round),
            None => (0, "root session".to_owned(), 1),
        };
        let sender = Sender {
            id: root_of(caller),
            number,
            description,
            round,
        };

        // `jush agent send parent "<message>"` (or `0` from a subagent/worker)
        if target.trim().eq_ignore_ascii_case("parent") || (target.trim() == "0" && caller_sub.is_some()) {
            let Some(sub) = caller_sub else {
                return Err("only a subagent can send to parent".to_owned());
            };
            if profile.is_some() {
                return Err("--profile can only be used when reopening an ended child".to_owned());
            }
            let parent = sub.caller.as_ref()
                .ok_or_else(|| "this assignment has no parent conversation".to_owned())?;
            let append = delegation.parent(parent).await?;
            let parent_number = append.number();
            let receipt = append.send(&command, sender, &message, from).await?;
            let stdout = match receipt.waits_until {
                Some(until) => format!("{}\n", delivered("parent", until)),
                None => "Message sent to parent.\n".to_owned(),
            };
            return Ok(AgentSent {
                number: parent_number,
                reopened: false,
                stdout,
            });
        }

        let target_sub = self.target(caller, &target).await?;
        let number = target_sub.number;
        let child_id = target_sub.conversation_id.clone();
        if child_id == *caller {
            return Err("cannot send a message to yourself".to_owned());
        }

        let reopen = match delegation.destination(&command, &target_sub, caller, access.clone()).await? {
            Destination::Reopen(reopen) => reopen,
            Destination::Append(append) => {
                if profile.is_some() {
                    return Err(format!(
                        "subagent #{number} is currently running; wait for it to finish before switching its profile"
                    ));
                }
                let receipt = append.send(&command, sender, &message, from).await?;
                return Ok(AgentSent {
                    number,
                    reopened: false,
                    stdout: match receipt.waits_until {
                        Some(until) => format!("{}\n", delivered(&format!("subagent #{number}"), until)),
                        None => format!("Message sent to subagent #{number}.\n"),
                    },
                });
            }
        };
        let current_sub = reopen.previous();
        let requested_profile = profile
            .as_deref()
            .or(current_sub.profile.as_deref());
        let setup = self.setup_from(&caller_record, caller_sub.as_ref(), &access, requested_profile, SetupFor::Reopen).await?;
        let update = setup_update(requested_profile, &setup);
        let reopened = reopen.dispatch(&command, from, message, update).await?;
        tracing::info!(
            event = "subagent.reopened",
            spawner = %caller,
            subagent = %child_id,
            number,
            round = reopened.round,
            "reopened a finished subagent conversation"
        );
        Ok(AgentSent {
            number,
            reopened: true,
            stdout: format!("Reopened subagent #{number} (round {}).\n", reopened.round),
        })
    }

    async fn abort_subagent_by_caller(&self, caller: &ConversationId, call: AgentCall, target: String) -> Result<u64, String> {
        let delegation = self.delegation()?;
        let command = delegation.command(caller, &call).await?;
        if let Some(previous) = &command.previous {
            if previous.operation != Operation::Abort { return Err("the invocation belongs to another operation".to_owned()) }
            return Ok(previous.number);
        }
        let caller_sub = self.index.member(caller.clone()).await.map_err(text)?;
        let from = delegation.dispatching(caller, caller_sub.as_ref(), call).await?;
        let scope = self.access(caller).await?.membership;
        let sub = self.target(caller, &target).await?;
        if sub.conversation_id == *caller { return Err("cannot abort yourself".to_owned()) }
        if !sub.is_running() || !scope.may_direct(&sub, caller) {
            return Err("not one of your running children".to_owned());
        }
        delegation.abort(&command, scope, from, sub.id()).await
    }

    pub(crate) async fn target(&self, caller: &ConversationId, name: &str) -> Result<Member, String> {
        let shared = matches!(self.access(caller).await?.membership, Membership::Shared(_));
        let members = self.index.visible(caller.clone()).await.map_err(text)?;
        let number = parse_agent_number(name);
        if !shared && number.is_err() { return Err(number.unwrap_err()) }
        members.into_iter().find(|m| number.as_ref().is_ok_and(|n| *n == m.number)
            || shared && name.trim() == m.conversation_id.as_str()).ok_or_else(|| format!("no such subagent: {name}"))
    }

    async fn child_target(&self, record: &ConversationRecord, dir: Option<&str>) -> Result<ConversationTarget, String> {
        let Some(dir) = dir.map(str::trim).filter(|dir| !dir.is_empty()) else { return Ok(record.target.clone()) };
        let core = self.core()?;
        let base = core.device_core().resolve_target(record).await.map_err(text)?;
        let cancel = CancellationToken::new();
        let path = core.device_core().with_device(&record.id, Some(&base.device), &cancel, async |device| {
            let path = device.device.identity().paths.resolve(&base.path, dir);
            match device.device.fs().stat(&path).await {
                Ok(stat) if stat.kind == FileKind::Directory => Ok(path),
                Ok(_) => Err(format!("{path}: not a directory")),
                Err(error) if error.code() == Some("ENOENT") => Err(format!("{path}: no such directory on this agent's device")),
                Err(error) => Err(format!("{path}: {error}")),
            }
        }).await.map_err(text)??;
        Ok(ConversationTarget { device: base.device, path: Some(path) })
    }

    async fn subagent_cwd(&self, caller: &ConversationId, dir: Option<String>) -> Result<String, String> {
        let core = self.core()?;
        let mut record = self.record(caller).await?;
        if let Some(dir) = dir {
            if self.index.member(caller.clone()).await.map_err(text)?.is_none() { return Err(ROOT_CWD_REFUSAL.to_owned()) }
            let target = self.child_target(&record, Some(&dir)).await?;
            core.transition(caller, ConversationChange::Target(target)).await.map_err(text)?;
            record = self.record(caller).await?;
        }
        Ok(core.device_core().resolve_target(&record).await.map_err(text)?.path)
    }
}

fn parse_agent_number(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim().trim_start_matches('#');
    let number: u64 = trimmed
        .parse()
        .map_err(|_| format!("{raw}: expected a subagent number"))?;
    if number == 0 {
        return Err("subagent numbers start at 1".to_owned());
    }
    Ok(number)
}

fn first_line_preview(prompt: &str) -> String {
    let line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Subagent");
    line.chars().take(DESCRIPTION_CHARS).collect()
}
