//! Toggleable capability snapshots and append-only context diffs.
//!
//! Both user-wide (`capabilities`) and node-scoped (`node_capabilities`)
//! context sources feed their active [`CapabilityEntry`] slice into
//! [`diff_capabilities`] so every toggleable capability follows one state
//! machine:
//!
//! - Off at start (or after compaction): emit nothing (0 tokens).
//! - On at start (or after compaction): emit `<capabilities>`.
//! - Changed mid-conversation: append a `<capability_update>` delta at the
//!   tail, preserving the cached prefix.
//! - Unchanged (including off-then-on bounces before the next request): emit
//!   nothing.

use std::collections::BTreeMap;

use jush_shared_types::{BlobHasher, CapabilityRecord, ContextBlockKind};

use crate::{ContextAnswer, SeenBlock};

/// One active toggleable capability as advertised to the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityEntry {
    /// Stable identifier across toggles, such as `"plugin:browser"`,
    /// `"plugin:web"`, or `"subagents"`.
    pub id: String,
    /// Command name shown if later disabled, such as `"jush browser"` or
    /// `"jush agent (subagents)"`.
    pub label: String,
    /// Rendered index line and any capability-specific guidelines.
    pub text: String,
}

/// The stored snapshot record for `entry`: its id, label, and 16-hex SHA-256
/// digest of its rendered text.
pub fn capability_record(entry: &CapabilityEntry) -> CapabilityRecord {
    let mut hasher = BlobHasher::new();
    hasher.update(entry.text.as_bytes());
    let digest = hasher.finish();
    CapabilityRecord {
        id: entry.id.clone(),
        label: entry.label.clone(),
        hash: digest.as_str()[..16].to_owned(),
    }
}

/// Header of the disabled section in capability blocks.
const DISABLED_HEADER: &str =
    "Disabled (no longer available; do not use or call—earlier instructions for these no longer apply):";

/// Compares `current` against the capability blocks still visible in `seen`
/// and returns a `<capabilities>` baseline or incremental `<capability_update>`
/// block to append, or `None` when the model already holds an intact baseline
/// matching `current` (or nothing is active on a fresh window).
///
/// Compaction can retain recent turns that carry a partial
/// `<capability_update>` while summarizing away the earlier `<capabilities>`
/// baseline. When no `<capabilities>` baseline remains visible in `seen`,
/// active capabilities are re-emitted as a complete `<capabilities>` block so
/// unchanged capabilities never vanish from the model's context.
pub fn diff_capabilities(
    current: &[CapabilityEntry],
    seen: &[SeenBlock<'_>],
    kind: ContextBlockKind,
) -> Option<ContextAnswer> {
    let records: Vec<CapabilityRecord> = current.iter().map(capability_record).collect();
    let previous = seen.last().and_then(|block| block.capabilities);
    let baseline_visible = seen.iter().any(|block| {
        block.text.starts_with("<capabilities>\n") || block.text == "<capabilities>"
    });

    let text = if !baseline_visible {
        if current.is_empty() {
            let prev = previous?;
            if prev.is_empty() {
                return None;
            }
            let disabled: Vec<String> =
                prev.iter().map(|old| format!("- {}", old.label)).collect();
            format!(
                "<capability_update>\n{DISABLED_HEADER}\n{}\n</capability_update>",
                disabled.join("\n")
            )
        } else {
            let mut body = Vec::new();
            let mut active = Vec::with_capacity(current.len() + 1);
            active.push(
                "Additional Jush commands available now (`jush <group> --help` for details):",
            );
            for entry in current {
                active.push(entry.text.as_str());
            }
            body.push(active.join("\n"));
            if let Some(prev) = previous {
                let disabled: Vec<String> = prev
                    .iter()
                    .filter(|old| !current.iter().any(|entry| entry.id == old.id))
                    .map(|old| format!("- {}", old.label))
                    .collect();
                if !disabled.is_empty() {
                    body.push(format!("{DISABLED_HEADER}\n{}", disabled.join("\n")));
                }
            }
            format!("<capabilities>\n{}\n</capabilities>", body.join("\n\n"))
        }
    } else {
        let Some(prev) = previous else {
            if current.is_empty() {
                return None;
            }
            let mut lines = Vec::with_capacity(current.len() + 3);
            lines.push("<capabilities>");
            lines.push(
                "Additional Jush commands available now (`jush <group> --help` for details):",
            );
            for entry in current {
                lines.push(entry.text.as_str());
            }
            lines.push("</capabilities>");
            return Some(ContextAnswer {
                text: lines.join("\n"),
                kind,
        facts: None,
                capabilities: Some(records),
            });
        };
        let prev_by_id: BTreeMap<&str, &CapabilityRecord> =
            prev.iter().map(|record| (record.id.as_str(), record)).collect();
        let curr_by_id: BTreeMap<&str, (&CapabilityEntry, &CapabilityRecord)> = current
            .iter()
            .zip(&records)
            .map(|(entry, record)| (entry.id.as_str(), (entry, record)))
            .collect();

        let mut enabled = Vec::new();
        let mut updated = Vec::new();
        for (entry, record) in current.iter().zip(&records) {
            match prev_by_id.get(entry.id.as_str()) {
                None => enabled.push(entry.text.as_str()),
                Some(old) if old.hash != record.hash => updated.push(entry.text.as_str()),
                Some(_) => {}
            }
        }
        let mut disabled = Vec::new();
        for old in prev {
            if !curr_by_id.contains_key(old.id.as_str()) {
                disabled.push(format!("- {}", old.label));
            }
        }
        if enabled.is_empty() && updated.is_empty() && disabled.is_empty() {
            return None;
        }

        let mut sections = Vec::new();
        if !enabled.is_empty() {
            sections.push(format!("Enabled:\n{}", enabled.join("\n")));
        }
        if !updated.is_empty() {
            sections.push(format!("Updated:\n{}", updated.join("\n")));
        }
        if !disabled.is_empty() {
            sections.push(format!("{DISABLED_HEADER}\n{}", disabled.join("\n")));
        }
        format!("<capability_update>\n{}\n</capability_update>", sections.join("\n\n"))
    };

    Some(ContextAnswer {
        text,
        kind,
        facts: None,
        capabilities: Some(records),
    })
}

