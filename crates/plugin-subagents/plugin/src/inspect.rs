//! Read the live session where one exists. Listing never opens a device or
//! reads full histories; only `show` takes a tail for recent tool activity.

use std::collections::HashMap;
use jush_agent_session::Execution;
use jush_core_device_access::root_of;
use jush_shared_types::{Block, ModelSelection, SessionPhase, Timestamp, ToolCallStatus, session_context_window};
use jush_web_api_protocol::ids::ConversationId;

use crate::{AgentListRow, AgentShown, AgentToolSnapshot, Runtime};
use crate::index::{Member, Outcome};
use crate::delegation::text;

/// Maximum blocks tailed for `jush agent show`.
const SHOW_TAIL_BLOCKS: usize = 24;

/// Maximum recent tool calls included in `jush agent show`.
const SHOW_RECENT_TOOLS: usize = 8;

impl Runtime {
    pub(crate) async fn list_subagents(&self, caller: &ConversationId, all: bool) -> Result<Vec<AgentListRow>, String> {
        let core = self.core()?;
        let rows = self.index.visible(caller.clone()).await.map_err(text)?;
        let number_by_id: HashMap<_, _> = rows.iter().map(|m| (m.conversation_id.clone(), m.number)).collect();
        let preferences = core.store().preferences().await.ok();
        let now = self.index.now();
        let mut out = Vec::new();
        for sub in rows.into_iter().filter(|member| all || member.is_running()) {
            let selection = self.record(&sub.conversation_id).await?.model;
            let live_tree = core.agent().tree(&root_of(&sub.conversation_id));
            let status = status_label(&sub, live_tree.as_ref().map(|t| t.root().session().phase()));
            let (model, effort, context_window) =
                runs_on_summary(selection.as_ref(), sub.context_limit, preferences.as_ref());
            let (execution, elapsed_secs_opt, idle_secs_opt) = if sub.is_running() {
                let (exec, last_event) = match &live_tree {
                    Some(tree) => {
                        let exec = match tree.root().session().execution() {
                            Execution::Idle
                                if self.activity.waiting(&sub.conversation_id) =>
                            {
                                Execution::Waiting
                            }
                            other => other,
                        };
                        (exec, tree.last_event_at())
                    }
                    None => (Execution::Waiting, sub.started_at),
                };
                (
                    Some(exec.as_str().to_owned()),
                    Some(elapsed_secs(now, sub.started_at)),
                    Some(elapsed_secs(now, last_event)),
                )
            } else {
                (None, None, None)
            };
            let spawner_number = sub.caller_id().or(sub.private_parent_id.as_ref())
                .map(|id| number_by_id.get(id).copied().unwrap_or(0));
            let profile_unavailable = sub.is_running()
                && self.unavailable.borrow().contains(&sub.conversation_id);
            out.push(AgentListRow {
                number: sub.number,
                conversation_id: sub.conversation_id.to_string(),
                spawner_number,
                status,
                profile: sub.profile,
                profile_unavailable,
                model,
                effort,
                context_window,
                execution,
                elapsed_secs: elapsed_secs_opt,
                idle_secs: idle_secs_opt,
                description: sub.description,
            });
        }
        Ok(out)
    }

    pub(crate) async fn show_subagent(&self, caller: &ConversationId, target: String) -> Result<AgentShown, String> {
        let core = self.core()?;
        let sub = self.target(caller, &target).await?;
        let conv = self.record(&sub.conversation_id).await?;
        let parent = match sub.caller_id().or(sub.private_parent_id.as_ref()) {
            Some(id) => self.index.member(id.clone()).await.map_err(text)?.map_or(0, |m| m.number),
            None => 0,
        };
        let preferences = core.store().preferences().await.ok();
        let (model, effort, context_window) = runs_on_summary(conv.model.as_ref(), sub.context_limit, preferences.as_ref());
        let child_root = root_of(&sub.conversation_id);
        let live_tree = core.agent().tree(&child_root);
        let status = status_label(&sub, live_tree.as_ref().map(|t| t.root().session().phase()));
        let resolved = core.device_core().resolve_target(&conv).await.map_err(text)?;
        let device = if self.record(caller).await?.target.device != resolved.device {
            core.store().device(resolved.device).await.map_err(text)?.map(|device| device.name)
        } else { None };
        let now = self.index.now();
        let is_live = sub.is_running();
        let profile_unavailable =
            is_live && self.unavailable.borrow().contains(&sub.conversation_id);

        let (
            context_used,
            elapsed_secs_opt,
            execution,
            execution_for_secs,
            last_event_at,
            idle_secs,
            activity,
            tools,
        ) = if is_live {
            let (context_used, exec, exec_since, last_event, tail_blocks) = match &live_tree {
                Some(tree) => {
                    let ctx = tree
                        .agents()
                        .1
                        .into_iter()
                        .find(|entry| entry.id == child_root)
                        .and_then(|entry| entry.context.map(|c| c.tokens));
                    let (raw_exec, raw_since) = tree.execution_since();
                    let exec = match raw_exec {
                        Execution::Idle
                            if self.activity.waiting(&sub.conversation_id) =>
                        {
                            Execution::Waiting
                        }
                        other => other,
                    };
                    let blocks = tree.root().session().latest_page(SHOW_TAIL_BLOCKS).blocks;
                    (ctx, exec, raw_since, tree.last_event_at(), blocks)
                }
                None => (
                    None,
                    Execution::Waiting,
                    sub.started_at,
                    sub.started_at,
                    Vec::new(),
                ),
            };
            let mut recent_tools = Vec::new();
            let mut in_flight: Option<(String, Timestamp)> = None;
            for block in &tail_blocks {
                if let Block::ToolCall(call) = block {
                    let title = tool_title(call);
                    let status_str = match call.status {
                        ToolCallStatus::Executing => {
                            in_flight = Some((title.clone(), call.created_at));
                            "executing"
                        }
                        ToolCallStatus::Completed => "completed",
                        ToolCallStatus::Error => "error",
                    };
                    recent_tools.push(AgentToolSnapshot {
                        title,
                        status: status_str.to_owned(),
                        started_at: call.created_at,
                        duration_secs: elapsed_secs(call.ended_at.unwrap_or(now), call.created_at),
                        ended_at: call.ended_at,
                    });
                }
            }
            if recent_tools.len() > SHOW_RECENT_TOOLS {
                let drop_n = recent_tools.len() - SHOW_RECENT_TOOLS;
                recent_tools.drain(..drop_n);
            }
            let (activity_str, effective_since) = match (exec, in_flight) {
                (Execution::ToolExecuting, Some((title, started))) => (title, started),
                (Execution::ProviderStreaming, _) => ("streaming".to_owned(), exec_since),
                (other, _) => (other.as_str().to_owned(), exec_since),
            };
            (
                context_used,
                Some(elapsed_secs(now, sub.started_at)),
                Some(exec.as_str().to_owned()),
                Some(elapsed_secs(now, effective_since)),
                Some(last_event),
                Some(elapsed_secs(now, last_event)),
                Some(activity_str),
                recent_tools,
            )
        } else {
            (None, None, None, None, None, None, None, Vec::new())
        };

        Ok(AgentShown {
            number: sub.number,
            conversation_id: sub.conversation_id.to_string(),
            parent,
            description: sub.description,
            profile: sub.profile,
            profile_unavailable,
            model,
            effort,
            context_window,
            context_used,
            status,
            is_live,
            round: sub.round,
            cwd: resolved.path,
            device,
            started_at: sub.started_at,
            ended_at: sub.ended_at,
            elapsed_secs: elapsed_secs_opt,
            execution,
            execution_for_secs,
            last_event_at,
            idle_secs,
            activity,
            tools,
            failure: sub.error,
        })
    }
}

fn runs_on_summary(
    model: Option<&ModelSelection>,
    own_limit: Option<u32>,
    preferences: Option<&jush_web_api_protocol::settings::Preferences>,
) -> (String, Option<String>, Option<u32>) {
    let Some(selection) = model else {
        return (String::new(), None, None);
    };
    let own = own_limit;
    let pref_limit = preferences.and_then(|prefs| {
        prefs
            .context_limits
            .iter()
            .find(|(provider, _)| provider.as_str() == selection.provider_id)
            .and_then(|(_, models)| models.get(&selection.model.id))
            .copied()
    });
    let window = session_context_window(selection.model.context_window, own, None, pref_limit);
    let context_window = (window > 0).then_some(window);
    let effort = selection.thinking_effort().map(|effort| {
        if effort == jush_shared_types::THINKING_OFF {
            "off".to_owned()
        } else {
            effort.to_owned()
        }
    });
    (selection.model.id.clone(), effort, context_window)
}

fn tool_title(call: &jush_shared_types::ToolCallBlock) -> String {
    serde_json::from_str::<serde_json::Value>(&call.input)
        .ok()
        .and_then(|value| {
            value
                .get("description")
                .and_then(|v| v.as_str())
                .map(jush_shared_types::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| call.tool_name.clone())
}

fn status_label(sub: &Member, live_phase: Option<SessionPhase>) -> String {
    if sub.is_running() {
        match live_phase {
            Some(SessionPhase::Compacting | SessionPhase::CompactingIdle) => "compacting".to_owned(),
            _ => "running".to_owned(),
        }
    } else {
        match sub.outcome {
            Some(Outcome::Completed) | None => "completed".to_owned(),
            Some(Outcome::Aborted) => "aborted".to_owned(),
            Some(Outcome::Error) => "error".to_owned(),
        }
    }
}

fn elapsed_secs(now: Timestamp, then: Timestamp) -> u64 {
    let diff = now.as_millisecond().saturating_sub(then.as_millisecond());
    u64::try_from(diff / 1000).unwrap_or(0)
}
