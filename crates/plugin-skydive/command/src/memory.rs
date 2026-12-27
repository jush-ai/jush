//! What Skydive remembers of a task. The service keeps nothing between two
//! connections: it sends its memory to the client as it works, and the client
//! gives it back on the next connection. Most of it is encrypted by the
//! service, and none of it is read here but what the exchange needs.

use std::{
    io::Write as _,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::service::{PageRequest, event_id};

/// How many items one page holds, as the service's own client pages them.
const PAGE_ITEMS: usize = 200;
/// The most items the service lets a client keep.
const MAX_ITEMS: usize = 10_000;
/// The bytes of one part of a page, which the service's stream format fixes.
const PART_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Memory {
    id: String,
    /// How many connections it had.
    number: u64,
    revision: u64,
    next_task_id: u64,
    last_update_id: Option<String>,
    /// By id, as the service sent them.
    tasks: Map<String, Value>,
    files: Map<String, Value>,
    items: Map<String, Value>,
}

impl Default for Memory {
    fn default() -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            number: 0,
            revision: 0,
            next_task_id: 1,
            last_update_id: None,
            tasks: Map::new(),
            files: Map::new(),
            items: Map::new(),
        }
    }
}

impl Memory {
    /// Whether the service has written to it: it holds back its first page
    /// until then.
    pub fn is_empty(&self) -> bool {
        self.revision == 0
    }

    /// Ends the requests that were under way or waited: whoever stopped the
    /// task says what comes next.
    fn finish(&mut self) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64();
        for task in self.tasks.values_mut() {
            if matches!(task["state"].as_str(), Some("active" | "queued")) {
                task["state"] = json!("done");
                task["changed"] = json!(now);
                task["deactivated"] = json!(now);
            }
        }
    }

    /// Whether what was said as `submission` is among its requests.
    pub fn heard(&self, submission: &str) -> bool {
        self.tasks.values().any(|task| task["submission_id"].as_str() == Some(submission))
    }

    /// The memory as part of the next connection's session.
    pub fn offer(&mut self) -> Value {
        self.number += 1;
        if !self.is_empty() {
            // A new history starts from what this one holds. The service can
            // also resume one with a request under way, but then it neither
            // took a message nor acted in 30 seconds, each time it was tried.
            self.id = Uuid::new_v4().to_string();
            self.finish();
        }
        let history = json!({
            "id": self.id,
            "number": self.number,
            "resume": false,
            "retention_days": 30,
            "remaining_items": MAX_ITEMS.saturating_sub(self.items.len()),
        });
        let mut snapshot = json!({
            "version": 1,
            "revision": self.revision,
            "next_task_id": self.next_task_id,
            "tasks": self.tasks.values().collect::<Vec<_>>(),
            "files": self.files.values().collect::<Vec<_>>(),
            "items": [],
        });
        if let Some(id) = &self.last_update_id {
            snapshot["last_update_id"] = json!(id);
        }
        json!({"history": history, "state_snapshot": snapshot})
    }

    /// Takes the service's `update`, and answers it: without the answer the
    /// service goes no further.
    pub fn update(&mut self, update: &Value) -> Option<Value> {
        let id = update["update_id"].as_str()?;
        for (upserted, deleted, kept) in [
            ("upsert_tasks", "delete_task_ids", &mut self.tasks),
            ("upsert_files", "delete_file_ids", &mut self.files),
            ("upsert_items", "delete_item_ids", &mut self.items),
        ] {
            for id in update[deleted].as_array().into_iter().flatten() {
                kept.remove(&name(id));
            }
            for entry in update[upserted].as_array().into_iter().flatten() {
                kept.insert(name(&entry["id"]), entry.clone());
            }
        }
        if let Some(next) = update["next_task_id"].as_u64() {
            self.next_task_id = self.next_task_id.max(next);
        }
        self.last_update_id = Some(id.to_owned());
        self.revision += 1;
        Some(json!({
            "type": "memory.updated",
            "event_id": event_id(),
            "update_id": id,
            "outcome": "committed",
            "revision": self.revision,
        }))
    }

    /// The page `request` asks for, newest first, as the binary messages of the
    /// service's `gzip-binary-v1`: each part after the revision, the page, the
    /// part and the count of parts.
    pub fn page(&self, request: &PageRequest) -> std::io::Result<Vec<Vec<u8>>> {
        let mut items: Vec<&Value> = self.items.values().collect();
        let created = |item: &Value| item["created"].as_f64().unwrap_or_default();
        items.sort_by(|a, b| created(b).total_cmp(&created(a)));
        let first = usize::try_from(request.page_index).unwrap_or(usize::MAX).saturating_mul(PAGE_ITEMS);
        let shown: Vec<&Value> = items.into_iter().skip(first).take(PAGE_ITEMS).collect();
        let mut packer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        packer.write_all(&serde_json::to_vec(&shown)?)?;
        let packed = packer.finish()?;
        let count = u32::try_from(packed.len().div_ceil(PART_BYTES)).unwrap_or(u32::MAX);
        Ok(packed
            .chunks(PART_BYTES)
            .zip(0u32..)
            .map(|(part, index)| {
                let mut message = Vec::with_capacity(24 + part.len());
                message.extend_from_slice(&request.origin_revision.to_be_bytes());
                message.extend_from_slice(&request.page_index.to_be_bytes());
                message.extend_from_slice(&index.to_be_bytes());
                message.extend_from_slice(&count.to_be_bytes());
                message.extend_from_slice(part);
                message
            })
            .collect())
    }
}

/// An id as the memory keys it: a text's own, or a number's digits.
fn name(id: &Value) -> String {
    id.as_str().map_or_else(|| id.to_string(), str::to_owned)
}
