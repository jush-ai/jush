//! The private tree a host shows. Every member contributes its own live
//! session, selected path and original ledger, never another conversation's
//! snapshot of them. Reading the list does not open any sessions.

use std::collections::{HashMap, HashSet};

use jush_conversation_lane_protocol::{JobModel, JobPhase};
use jush_core::Core;
use jush_core::starter::HostMetadata;
use jush_core_device_access::root_of;
use jush_core_store::conversation_index::execution_settings;
use jush_core_store::{StorageError, tree};
use jush_shared_types::{BlockId, SessionPhase};
use jush_web_api_protocol::conversations::{ConversationExtensions, SubagentConversationSummary, SubagentIdentity};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};

use crate::Runtime;
use crate::index::{Member, Outcome};
use crate::runs_on::runs_on;

impl Member {
    pub fn phase(&self) -> JobPhase {
        match self.outcome {
            None => JobPhase::Running,
            Some(Outcome::Completed) => JobPhase::Completed,
            Some(Outcome::Aborted) => JobPhase::Aborted,
            Some(Outcome::Error) => JobPhase::Error,
        }
    }

    pub fn identity(&self, spawner: Option<&ConversationId>) -> SubagentIdentity {
        SubagentIdentity {
            number: self.number,
            root_conversation_id: self.root_conversation_id.clone(),
            spawner_conversation_id: spawner.cloned(),
            project_id: None,
            workflow_id: None,
            profile: self.profile.clone(),
            state: self.phase(),
            started_at: self.started_at,
            ended_at: self.ended_at,
            error: self.error.clone(),
        }
    }
}

impl Runtime {
    pub async fn metadata(&self, id: &ConversationId) -> Result<HostMetadata, StorageError> {
        if !self.enabled() { return Ok(Default::default()) }
        let core = self.core.upgrade().ok_or(StorageError::Closed)?;
        let owner = self.index.member(id.clone()).await?;
        let mut result = HostMetadata {
            extensions: ConversationExtensions { subagent: owner.as_ref().map(|m| m.identity(m.private_parent_id.as_ref())), ..Default::default() },
            ledgers: Vec::new(),
        };
        let members = self.descendants(id).await?;
        if members.is_empty() { return Ok(result) }
        let Some(record) = core.store().conversation(id.clone()).await? else { return Ok(result) };
        let costs = core.store().conversation_root_costs(members.iter().map(|m| m.conversation_id.clone()).collect()).await?;
        let rows = core.store().read(move |db, _| {
            let mut rows = Vec::with_capacity(members.len());
            for member in members {
                if let Some((target, model)) = execution_settings(db, &member.conversation_id)? {
                    rows.push((member, target, model));
                }
            }
            Ok(rows)
        }).await?;
        let selections: Vec<_> = rows.iter().filter_map(|(_, _, selection)| selection.clone()).collect();
        let mut models = if selections.is_empty() { Vec::new() } else {
            runs_on(core.services(), core.user(), &selections).await
        }.into_iter();
        let mut devices: HashMap<DeviceId, String> = HashMap::new();
        let mut path = Path::default();
        for (member, _, _) in &rows {
            path.origins.insert(member.conversation_id.clone(), (
                member.private_parent_id.clone().unwrap_or_else(|| id.clone()), member.private_origin.clone(),
            ));
        }
        for (member, target, selection) in rows {
            let child = &member.conversation_id;
            let device = if target.device == record.target.device {
                None
            } else if let Some(name) = devices.get(&target.device) {
                Some(name.clone())
            } else {
                let name = core.device_name(&target.device).await;
                devices.insert(target.device, name.clone());
                Some(name)
            };
            let model = selection.and_then(|_| models.next()).unwrap_or_else(|| JobModel {
                provider_id: String::new(), provider: String::new(), model: String::new(), effort: None, fast: false,
            });
            let on_path = path.contains(&core, child).await?;
            let root = root_of(child);
            let entry = core.agent().tree(&root).and_then(|tree| tree.agents().1.into_iter().find(|entry| entry.id == root));
            let (session_phase, context) = entry.map_or((SessionPhase::Idle, None), |entry| (entry.phase, entry.context));
            result.ledgers.push(child.clone());
            result.extensions.subagents.push(SubagentConversationSummary {
                id: child.clone(),
                number: member.number,
                profile_unavailable: member.is_running() && self.unavailable.borrow().contains(child),
                state: member.phase(),
                spawner_id: member.private_parent_id.unwrap_or_else(|| id.clone()),
                description: member.description,
                profile: member.profile,
                model,
                round: member.round,
                forked_from: member.forked_from_number,
                session_phase,
                started_at: member.started_at,
                ended_at: member.ended_at,
                cwd: target.path,
                device,
                on_path,
                cost: costs.get(child).copied().unwrap_or_default(),
                context,
                workflow_id: None,
            });
        }
        Ok(result)
    }
}

/// A member is on the selected path only when each spawner still holds the
/// original call. A later assignment never changes this chain.
#[derive(Default)]
struct Path {
    origins: HashMap<ConversationId, (ConversationId, Option<BlockId>)>,
    selected: HashMap<(ConversationId, BlockId), bool>,
}

impl Path {
    async fn contains(&mut self, core: &Core, child: &ConversationId) -> Result<bool, StorageError> {
        let mut seen = HashSet::new();
        let mut cursor = child;
        while let Some((parent, origin)) = self.origins.get(cursor) {
            if !seen.insert(cursor) { return Ok(false) }
            if let Some(origin) = origin {
                let key = (parent.clone(), origin.clone());
                let selected = if let Some(held) = self.selected.get(&key) { *held } else {
                    let root = root_of(parent);
                    let held = if let Some(tree) = core.agent().tree(&root) {
                        tree.root().session().holds_call(origin)
                    } else {
                        let block = origin.clone();
                        core.store().databases().read(parent, move |db| tree::holds_block(db, &root, &block)).await?.unwrap_or(true)
                    };
                    self.selected.insert(key, held);
                    held
                };
                if !selected { return Ok(false) }
            }
            cursor = parent;
        }
        Ok(true)
    }
}
