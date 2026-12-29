//! Pool conversations see an initial list after opening or compaction.
//! Only a change of membership or title appends to the cached context.

use std::collections::BTreeMap;

use crate::protocol::ProjectPeers;

pub(super) fn context(peers: ProjectPeers, seen: &[String]) -> Option<String> {
    let current: BTreeMap<_, _> = peers.titles.into_iter().map(|(id, title)| {
        (id.to_string(), title.as_deref().unwrap_or("(untitled)").replace(['\r', '\n'], " "))
    }).collect();
    if seen.is_empty() {
        let mut lines: Vec<_> = current.iter().map(|(id, title)| format!("- {id}: {title}")).collect();
        if peers.more > 0 {
            lines.push(format!("- ... and {} more (run `jush conversation list --project`)", peers.more));
        } else if lines.is_empty() {
            lines.push("No other top-level conversations in this project yet.".to_owned());
        }
        return Some(format!(
            "<project_conversations>\nPeer top-level conversations in this project (use `jush conversation list --project` for live statuses, `jush conversation send <id>` to message one, and `jush agent list` for the shared worker pool):\n{}\n</project_conversations>",
            lines.join("\n"),
        ));
    }
    let previous = previous(seen);
    let mut changes = Vec::new();
    for (id, title) in &current {
        match previous.get(id.as_str()) {
            None => changes.push(format!("+ {id}: {title}")),
            Some(old) if *old != title => changes.push(format!("~ {id}: {title}")),
            _ => {}
        }
    }
    for id in previous.keys() {
        if !current.contains_key(*id) { changes.push(format!("- {id}")); }
    }
    (!changes.is_empty()).then(|| format!(
        "<project_conversations_update>\n{}\n</project_conversations_update>", changes.join("\n"),
    ))
}

// The transcript, including blocks written before the plugin took over,
// is the record of which list this branch already saw.
fn previous(seen: &[String]) -> BTreeMap<&str, &str> {
    let mut map = BTreeMap::new();
    for block in seen {
        let initial = block.starts_with("<project_conversations>");
        if initial { map.clear(); }
        for line in block.lines() {
            if let Some(id) = line.strip_prefix("- ") && !initial {
                map.remove(id);
            } else if let Some(item) = line.strip_prefix("- ").or_else(|| line.strip_prefix("+ ")).or_else(|| line.strip_prefix("~ "))
                && let Some((id, title)) = item.split_once(": ") && !id.starts_with("...")
            {
                map.insert(id, title);
            }
        }
    }
    map
}
