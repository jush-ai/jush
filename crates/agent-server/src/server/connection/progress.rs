//! One outbox's command views. HTTP reads and other pages can be ahead
//! or behind. Only the previous view on this follow is a safe base.

use std::collections::HashMap;

use jush_conversation_lane_protocol::{CommandProgress, CommandView, Followed, ServerFrame, ShellStatus};
use jush_shared_types::{CommandId, NodeId};

#[derive(Default)]
pub(super) struct CommandTails {
    live: HashMap<(NodeId, CommandId), Tail>,
}

struct Tail {
    call: String,
    service: bool,
    chars: u64,
    text: String,
}

impl CommandTails {
    /// Whether the page has bases to release once it has read everything
    /// the outbox sent before the unfollow.
    pub(super) fn forget(&mut self, node: &NodeId) -> bool {
        let before = self.live.len();
        self.live.retain(|(owner, _), _| owner != node);
        before != self.live.len()
    }

    pub(super) fn encode(&mut self, frame: &mut ServerFrame) {
        let (node, status) = match &*frame {
            ServerFrame::ShellOutput { node, status } => (node, status.as_ref()),
            ServerFrame::Stale { value: Followed::Transcript { node } } => {
                self.forget(node);
                return;
            }
            ServerFrame::Closed => {
                self.live.clear();
                return;
            }
            _ => return,
        };
        let view = status.command();
        let key = (node.clone(), view.command_id.clone());
        let previous = self.live.remove(&key);
        if matches!(status, ShellStatus::Running { .. }) {
            self.live.insert(key, Tail {
                call: view.tool_use_id.clone(),
                service: view.service,
                chars: view.chars,
                text: view.tail.clone(),
            });
        }
        // A delta inherits the kind from its base, including on exit.
        let Some(previous) = previous.filter(|tail| tail.call == view.tool_use_id && tail.service == view.service) else {
            return;
        };
        let command = previous.progress(view);
        let status = match status {
            ShellStatus::Running { stopping, waiting_for, .. } => ShellStatus::Running {
                command, stopping: *stopping, waiting_for: waiting_for.clone(),
            },
            ShellStatus::Exited { exit_code, .. } => ShellStatus::Exited { command, exit_code: *exit_code },
            ShellStatus::Aborted { .. } => ShellStatus::Aborted { command },
            ShellStatus::Lost { reason, .. } => ShellStatus::Lost { command, reason: reason.clone() },
        };
        *frame = ServerFrame::ShellProgress { node: node.clone(), status: Box::new(status) };
    }
}

impl Tail {
    fn progress(&self, view: &CommandView) -> CommandProgress {
        // Count back by Unicode scalar values, not bytes. The runner can
        // settle with the whole output, so check the overlap even when
        // the two positions suggest there is one.
        let keep = view.chars.checked_sub(self.chars)
            .and_then(|added| usize::try_from(added).ok())
            .and_then(|added| view.tail.char_indices().rev().nth(added))
            .map(|(at, ch)| &view.tail[..at + ch.len_utf8()])
            .filter(|prefix| self.text.ends_with(prefix))
            .unwrap_or_default();
        CommandProgress {
            command_id: view.command_id.clone(),
            chars: view.chars,
            running_ms: view.running_ms,
            keep: keep.encode_utf16().count() as u32,
            append: view.tail[keep.len()..].to_owned(),
        }
    }
}
