//! Appended, cache-preserving context source naming the project's other
//! top-level conversations while project worker pool mode is active.
//!
//! Emits `<project_conversations>` once per conversation (and after compaction),
//! then appends `<project_conversations_update>` only when top-level
//! conversations in the project are created, renamed, archived, or deleted—
//! never on turn status changes or pool worker churn.

use std::collections::BTreeMap;
use std::rc::Weak;

use futures_util::future::LocalBoxFuture;
use jush_agent_tools::{ContextAnswer, ContextSource, NodeContext, SeenBlock};
use jush_backend_device_access::conversation_of;
use jush_shared_types::{PROJECT_PEERS_SOURCE, TurnId};

use super::agents::EffectiveWorkflow;
use crate::shard::Shard;

/// Maximum peer conversations included inline per emission so large projects
/// with hundreds of conversations cannot bloat every turn's context; remaining
/// peers remain discoverable through `jush conversation list --project`. The
/// newest ones are shown: by the last activity, a peer that takes a message
/// would push another out of the list, and every turn would tell of it.
const MAX_SHOWN_PEERS: usize = 30;

pub(crate) struct ProjectPeers {
    pub(crate) shard: Weak<Shard>,
}

impl ContextSource for ProjectPeers {
    fn name(&self) -> &str {
        PROJECT_PEERS_SOURCE
    }

    fn context<'a>(
        &'a self,
        node: NodeContext<'a>,
        _: &'a TurnId,
        seen: &'a [SeenBlock<'a>],
    ) -> LocalBoxFuture<'a, Result<Option<ContextAnswer>, String>> {
        Box::pin(async move {
            let Some(shard) = self.shard.upgrade() else {
                return Ok(None);
            };
            let conv_id = conversation_of(node.root);
            let EffectiveWorkflow::ProjectPool { project_id, .. } =
                shard.effective_workflow(&conv_id).await?
            else {
                return Ok(None);
            };
            let mut peers = shard
                .services()
                .control
                .project_top_level_conversations(project_id)
                .await
                .map_err(|error| error.to_string())?;
            peers.retain(|peer| peer.id != conv_id);
            peers.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| a.id.cmp(&b.id)));
            let overflow = peers.len().saturating_sub(MAX_SHOWN_PEERS);
            peers.truncate(MAX_SHOWN_PEERS);

            let current: BTreeMap<String, String> = peers
                .into_iter()
                .map(|peer| {
                    let title = peer
                        .title
                        .as_deref()
                        .unwrap_or("(untitled)")
                        .replace(['\r', '\n'], " ");
                    (peer.id.to_string(), title)
                })
                .collect();

            if seen.is_empty() {
                let mut lines: Vec<String> = current
                    .iter()
                    .map(|(id, title)| format!("- {id}: {title}"))
                    .collect();
                if overflow > 0 {
                    lines.push(format!(
                        "- ... and {overflow} more (run `jush conversation list --project`)"
                    ));
                }
                let body = if lines.is_empty() {
                    "No other top-level conversations in this project yet.".to_owned()
                } else {
                    lines.join("\n")
                };
                let rendered = format!(
                    "<project_conversations>\nPeer top-level conversations in this project (use `jush conversation list --project` for live statuses, `jush conversation send <id>` to message one, and `jush agent list` for the shared worker pool):\n{body}\n</project_conversations>"
                );
                return Ok(Some(ContextAnswer::from(rendered)));
            }

            let previous = reconstruct_peers(seen);
            let mut deltas: Vec<String> = Vec::new();
            for (id, title) in &current {
                match previous.get(id) {
                    None => deltas.push(format!("+ {id}: {title}")),
                    Some(old) if old != title => deltas.push(format!("~ {id}: {title}")),
                    _ => {}
                }
            }
            for id in previous.keys() {
                if !current.contains_key(id) {
                    deltas.push(format!("- {id}"));
                }
            }
            if deltas.is_empty() {
                return Ok(None);
            }
            let rendered = format!(
                "<project_conversations_update>\n{}\n</project_conversations_update>",
                deltas.join("\n")
            );
            Ok(Some(ContextAnswer::from(rendered)))
        })
    }
}

/// Reconstructs the bounded `id -> title` peer map from the initial
/// `<project_conversations>` snapshot and any subsequent delta blocks.
fn reconstruct_peers(seen: &[SeenBlock<'_>]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for block in seen {
        let text = block.text;
        if text.starts_with("<project_conversations>") {
            map.clear();
            for line in text.lines() {
                if let Some(rest) = line.strip_prefix("- ")
                    && let Some((id, title)) = rest.split_once(": ")
                    && !id.starts_with("...")
                {
                    map.insert(id.to_owned(), title.to_owned());
                }
            }
        } else if text.starts_with("<project_conversations_update>") {
            for line in text.lines() {
                if let Some(rest) = line.strip_prefix("+ ")
                    && let Some((id, title)) = rest.split_once(": ")
                {
                    map.insert(id.to_owned(), title.to_owned());
                } else if let Some(rest) = line.strip_prefix("~ ")
                    && let Some((id, title)) = rest.split_once(": ")
                {
                    map.insert(id.to_owned(), title.to_owned());
                } else if let Some(id) = line.strip_prefix("- ") {
                    map.remove(id);
                }
            }
        }
    }
    map
}
