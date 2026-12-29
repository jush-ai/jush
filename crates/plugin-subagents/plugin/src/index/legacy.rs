//! Upgrades of a tree kept in one conversation file. Only a database
//! known to predate separate conversations gets import rows. Leave a row
//! until all copies are registered, and the originals removed. After an
//! interrupted cleanup even the source of an empty path can be found by
//! the node that still names it. Never copy that path over a registered one.

use std::collections::HashMap;

use jush_core_store::StorageError;
use jush_core_store::columns::{decode, integer, json, to_json};
use jush_core_store::conversation_index::{ConversationRecord, NewConversation, conversation_by_id, insert_conversation};
use jush_core_store::tree;
use jush_shared_types::{Attribution, BlockId, ModelSelection, NodeId, Timestamp};
use jush_web_api_protocol::conversations::ConversationTarget;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{Index, Outcome, Sharing, delegation, members::subagent_by_id_in};

struct LegacyNode {
    node_id: String,
    child_conv_id: ConversationId,
    number: u64,
    parent_node_id: Option<String>,
    description: String,
    profile: Option<String>,
    instructions: Option<String>,
    round: u64,
    started_at: i64,
    can_spawn: bool,
    closed_phase: Option<String>,
    closed_at: Option<i64>,
    failure: Option<String>,
    delivered: bool,
    forked_from: Option<u64>,
    placement_device: Option<String>,
    placement_directory: Option<String>,
    context_limit: Option<u64>,
    started_by: Option<String>,
    model: Option<String>,
    web_search: bool,
}

/// Derives a deterministic hyphenated UUID `ConversationId` for a legacy child
/// node so repeated runs after a crash address the exact same destination.
fn child_conversation_id(parent_id: &ConversationId, node_id: &str) -> ConversationId {
    let uuid = Uuid::parse_str(node_id).unwrap_or_else(|_| {
        let mut hasher = Sha256::new();
        hasher.update(parent_id.as_str().as_bytes());
        hasher.update(b":");
        hasher.update(node_id.as_bytes());
        let digest = hasher.finalize();
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        // Set RFC 4122 version 4 and variant bits so any UUID parser accepts it.
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Uuid::from_bytes(bytes)
    });
    ConversationId::try_from(uuid.hyphenated().to_string()).expect("hyphenated UUID is a valid ConversationId")
}

impl Index {
    /// Run before recovery, even when the owner is disabled. No report is
    /// delivered and no job can run until the owner is installed again.
    pub async fn import_legacy(&self) -> Result<(), StorageError> {
        let parents = self.0.call(|db, _| {
            let mut query = db.prepare("SELECT i.conversation_id, t.conversation_id IS NOT NULL
                  FROM subagent_imports i LEFT JOIN interrupted_turns t USING (conversation_id)
                 ORDER BY i.conversation_id")?;
            let mut rows = query.query([])?;
            let mut parents = Vec::new();
            while let Some(row) = rows.next()? {
                let id = decode("subagent_imports", "conversation_id", ConversationId::try_from(row.get::<_, String>(0)?))?;
                parents.push((id, row.get::<_, bool>(1)?));
            }
            Ok(parents)
        }).await?;
        for (parent, interrupted) in parents {
            self.import_tree(&parent, interrupted).await?;
            self.0.call(move |db, _| {
                db.execute("DELETE FROM subagent_imports WHERE conversation_id = ?1", [parent.as_str()])?;
                Ok(())
            }).await?;
        }
        Ok(())
    }

    async fn import_tree(&self, root: &ConversationId, interrupted: bool) -> Result<(), StorageError> {
        let stores = self.0.databases();
        let id = root.clone();
        let Some((nodes, next)) = stores.read(root, move |db| {
            let next = db.query_row("SELECT next FROM sequences WHERE name = 'agent'", [], |row| row.get::<_, i64>(0))
                .optional()?.unwrap_or(1);
            Ok((read_legacy_nodes(&id, db)?, next))
        }).await? else { return Ok(()) };
        if nodes.is_empty() && next <= 1 { return Ok(()) }
        let cleanup = !nodes.is_empty();
        let mut copies = Vec::new();
        let mut ids = HashMap::new();
        for node in nodes {
            let child = &node.child_conv_id;
            ids.insert(node.node_id.clone(), child.clone());
            if let Some(registered) = self.member(child.clone()).await? {
                if registered.root_conversation_id.as_ref() != Some(root) || registered.number != node.number {
                    return Err(conflict(child));
                }
                // The index already committed. Don't recopy, reassign
                // jobs, recount usage or produce another report.
                let id = child.clone();
                stores.read(child, move |db| Ok(db.query_row(
                    "SELECT 1 FROM nodes WHERE id = ?1 AND number = 0", [id.as_str()], |_| Ok(()),
                )?)).await?.ok_or_else(|| conflict(child))?;
                continue;
            }
            let keep_commands = node.closed_phase.is_none();
            stores.extract_node(root, node.node_id.clone(), child, keep_commands).await?;
            let since = decode("nodes", "started_at", Timestamp::from_millisecond(node.started_at))?;
            let promoted = decode("nodes", "id", NodeId::try_from(child.as_str()))?;
            let written = node.closed_phase.is_some() && !node.delivered;
            let (text, jobs) = stores.read(child, move |db| {
                let text = if written { tree::legacy_report(db, &promoted, since)? } else { String::new() };
                let jobs = db.prepare("SELECT job_id, command_id FROM running_commands")?
                    .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok((text, jobs))
            }).await?.ok_or_else(|| conflict(child))?;
            copies.push(Copy { node, since, text, jobs });
        }
        let root_id = root.clone();
        self.call(move |db, now, sharing| {
            let tx = db.transaction()?;
            let parent = conversation_by_id(&tx, &root_id)?.ok_or_else(|| conflict(&root_id))?;
            let mut next = next;
            let mut reports = Vec::new();
            for copy in &copies {
                let node = &copy.node;
                let child = &node.child_conv_id;
                let caller = node.parent_node_id.as_deref().and_then(|p| ids.get(p)).unwrap_or(&root_id);
                next = next.max(integer(node.number).saturating_add(1));
                copy.register(&tx, sharing, &parent, caller, interrupted, now)?;
                if (node.closed_phase.is_none() || !node.delivered) && !interrupted_or_working(copy, interrupted) {
                    reports.push(copy);
                }
                remap_values(&tx, &root_id, &node.node_id, child)?;
            }
            // Resolve an edge only after the caller's own round exists.
            for copy in &copies {
                tx.execute(
                    "INSERT INTO subagent_rounds (conversation_id, round, caller_id, caller_round, origin, source)
                     SELECT child.conversation_id, child.round, child.private_parent_id, parent.round, child.private_origin, 'dispatch'
                       FROM subagent_conversations child
                       LEFT JOIN subagent_conversations parent ON parent.conversation_id = child.private_parent_id
                      WHERE child.conversation_id = ?1",
                    [copy.node.child_conv_id.as_str()],
                )?;
            }
            for copy in reports {
                let id = &copy.node.child_conv_id;
                let member = subagent_by_id_in(&tx, id)?.ok_or_else(|| conflict(id))?;
                let content = std::iter::once(copy.text.as_str()).chain(member.error.as_deref())
                    .filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n\n");
                delegation::report_in(&tx, sharing, &member, content, Attribution::default(), now)?;
            }
            tx.execute("INSERT INTO subagent_counters (root_id, next) VALUES (?1, ?2)
                ON CONFLICT(root_id) DO UPDATE SET next = max(next, excluded.next)", params![root_id.as_str(), next])?;
            Ok(tx.commit()?)
        }).await?;
        if cleanup { stores.finish_extraction(root).await?; }
        Ok(())
    }
}

fn conflict(id: &ConversationId) -> StorageError {
    StorageError::Corrupt { table: "subagent_imports", column: "conversation_id", reason: id.to_string() }
}

struct Copy {
    node: LegacyNode,
    since: Timestamp,
    text: String,
    jobs: Vec<(String, String)>,
}

fn interrupted_or_working(copy: &Copy, interrupted: bool) -> bool {
    copy.node.closed_phase.is_none() && (interrupted || !copy.jobs.is_empty())
}

impl Copy {
    fn register(
        &self, tx: &Transaction<'_>, sharing: &dyn Sharing, parent: &ConversationRecord,
        caller: &ConversationId, interrupted: bool, now: Timestamp,
    ) -> Result<(), StorageError> {
        let node = &self.node;
        let child = &node.child_conv_id;
        let target = if let Some(dir) = &node.placement_directory {
            let device = match &node.placement_device {
                Some(id) => decode("nodes", "placement_device", DeviceId::try_from(id.as_str()))?,
                None => sharing.legacy_device(tx)?.unwrap_or_else(|| parent.target.device.clone()),
            };
            ConversationTarget { device, path: Some(dir.clone()) }
        } else { parent.target.clone() };
        let model = node.model.as_deref().map(|value| json::<ModelSelection>("nodes", "model", value)).transpose()?;
        let context_limit = node.context_limit.map(|n| decode("nodes", "context_limit", u32::try_from(n))).transpose()?;
        let settings = if sharing.shared(tx, &parent.id)? {
            jush_core_store::agent_settings::owned_settings(tx, &parent.id)?
        } else { Default::default() };
        let new = NewConversation {
            id: child, target: &target, model: model.as_ref().or(parent.model.as_ref()),
            browser_profile: parent.browser_profile.as_ref(), system_prompt: settings.system_prompt.as_deref(),
            commands: settings.commands.as_deref(), plugin_versions: &settings.plugin_versions,
            context_limit, context_version: 0, at: self.since,
        };
        if insert_conversation(tx, &new)? != 1 { return Err(conflict(child)) }
        let running = interrupted_or_working(self, interrupted);
        let outcome = (!running).then(|| node.closed_phase.as_deref().and_then(Outcome::parse).unwrap_or(Outcome::Aborted));
        let ended_at = outcome.map(|_| node.closed_at.unwrap_or(now.as_millisecond()));
        let error = (outcome == Some(Outcome::Error)).then(|| node.failure.as_deref().unwrap_or("the subagent failed"));
        let site = node.started_by.as_deref().map(|id| decode("nodes", "started_by", BlockId::try_from(id))).transpose()?;
        tx.execute(
            "INSERT INTO subagent_conversations (
                conversation_id, root_conversation_id, private_parent_id, description, number, private_origin,
                forked_from_number, profile, can_spawn, web_search, context_limit, instructions,
                round, started_at, ended_at, outcome, error
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            params![child.as_str(), parent.id.as_str(), caller.as_str(), node.description, integer(node.number),
                site.as_ref().map(BlockId::as_str), node.forked_from.map(integer), node.profile, node.can_spawn,
                node.web_search, context_limit, node.instructions, integer(node.round), node.started_at,
                ended_at, outcome.map(Outcome::as_str), error],
        )?;
        sharing.imported(tx, &parent.id, child, integer(node.number))?;
        if let Some(at) = ended_at {
            tx.execute("UPDATE conversations SET updated_at = ?2 WHERE id = ?1", params![child.as_str(), at])?;
        }
        if running && interrupted {
            tx.execute("INSERT INTO interrupted_turns (conversation_id, root) VALUES (?1, 1)", [child.as_str()])?;
        }
        for (job, command) in &self.jobs {
            // A copied command identifies the job to adopt. It doesn't
            // prove what the job may delegate or which replies it may open.
            if tx.execute("UPDATE running_jobs SET conversation_id = ?1, command_id = coalesce(command_id, ?4)
                WHERE job_id = ?2 AND conversation_id = ?3 AND (command_id IS NULL OR command_id = ?4)",
                params![child.as_str(), job, parent.id.as_str(), command])? != 0 {
                tx.execute("INSERT INTO subagent_jobs (job_id, round, delegation) VALUES (?1, ?2, 'unproven')
                    ON CONFLICT(job_id) DO UPDATE SET round = excluded.round, delegation = 'unproven', reply_generation = NULL",
                    params![job, integer(node.round)])?;
            }
        }
        for table in ["usage_ledger", "usage_costs"] {
            tx.execute(&format!("UPDATE {table} SET conversation_id = ?1, agent = 0 WHERE conversation_id = ?2 AND agent = ?3"),
                params![child.as_str(), parent.id.as_str(), integer(node.number)])?;
        }
        inherit_devices(tx, parent, child, &target.device)?;
        Ok(())
    }
}

fn read_legacy_nodes(parent_id: &ConversationId, conn: &Connection) -> Result<Vec<LegacyNode>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, number, parent_id, description, profile, instructions, round, started_at,
                can_spawn, closed_phase, closed_at, failure, delivered, forked_from,
                placement_device, placement_directory, context_limit, started_by, model, web_search
         FROM nodes
         WHERE number > 0
         ORDER BY number ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let node_id: String = row.get(0)?;
        let number = decode("nodes", "number", u64::try_from(row.get::<_, i64>(1)?))?;
        let child_conv_id = child_conversation_id(parent_id, &node_id);
        out.push(LegacyNode {
            node_id,
            child_conv_id,
            number,
            parent_node_id: row.get(2)?,
            description: row.get(3)?,
            profile: row.get(4)?,
            instructions: row.get(5)?,
            round: decode("nodes", "round", u64::try_from(row.get::<_, i64>(6)?))?,
            started_at: row.get(7)?,
            can_spawn: row.get::<_, i64>(8)? != 0,
            closed_phase: row.get(9)?,
            closed_at: row.get(10)?,
            failure: row.get(11)?,
            delivered: row.get::<_, i64>(12)? != 0,
            forked_from: row
                .get::<_, Option<i64>>(13)?
                .map(|n| decode("nodes", "forked_from", u64::try_from(n)))
                .transpose()?,
            placement_device: row.get(14)?,
            placement_directory: row.get(15)?,
            context_limit: row
                .get::<_, Option<i64>>(16)?
                .map(|n| decode("nodes", "context_limit", u64::try_from(n)))
                .transpose()?,
            started_by: row.get(17)?,
            model: row.get(18)?,
            web_search: row.get::<_, i64>(19)? != 0,
        });
    }
    Ok(out)
}

/// These documents predate separate conversations. Update them in the
/// registration transaction, before the plugins have read their values.
/// An old request with no reply address stays unproven.
fn remap_values(
    tx: &Transaction<'_>, parent: &ConversationId, old: &str, child: &ConversationId,
) -> Result<(), StorageError> {
    let mut query = tx.prepare_cached(
        "SELECT plugin, key, document FROM plugin_values
          WHERE (plugin = 'schedules' AND key GLOB 'schedule.*'
                 AND document ->> '$.conversation' = ?1 AND document ->> '$.agent' = ?2)
             OR (plugin = 'conversations' AND key GLOB 'wake.*' AND
                 ((document ->> '$.recipient' = ?1 AND document ->> '$.agent' = ?2)
                  OR (document ->> '$.sender' = ?1 AND document ->> '$.senderAgent' = ?2)))")?;
    let documents = query.query_map(params![parent.as_str(), old], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    for (plugin, key, raw) in documents {
        let mut value: serde_json::Value = decode("plugin_values", "document", serde_json::from_str(&raw))?;
        let mut new_key = key.clone();
        if plugin == "schedules" {
            value["conversation"] = child.as_str().into();
            value["agent"] = serde_json::Value::Null;
            if let Some(runs) = value["runs"].as_array_mut() {
                for run in runs {
                    if run["agent"] == old { run["agent"] = serde_json::Value::Null; }
                }
            }
        } else {
            if value["recipient"] == parent.as_str() && value["agent"] == old {
                value["recipient"] = child.as_str().into();
                value["agent"] = serde_json::Value::Null;
                let message = value["message"].as_str().ok_or_else(|| conflict(child))?;
                new_key = format!("wake.{child}.{message}");
                if value["notice"]["facts"]["conversation"] == parent.as_str() {
                    value["notice"]["facts"]["conversation"] = child.as_str().into();
                }
            }
            if value["sender"] == parent.as_str() && value["senderAgent"] == old {
                value["sender"] = child.as_str().into();
                value["senderAgent"] = child.as_str().into();
            }
        }
        tx.execute("UPDATE plugin_values SET key = ?3, document = ?4, revision = revision + 1
            WHERE plugin = ?1 AND key = ?2", params![plugin, key, new_key, to_json(&value)])?;
    }
    Ok(())
}

/// Like moving the old node, creating a child on another device keeps
/// the caller's primary device reachable at its original directory.
pub(super) fn inherit_devices(
    tx: &Transaction<'_>, parent: &ConversationRecord, child: &ConversationId, primary: &DeviceId,
) -> Result<(), StorageError> {
    let attached = tx.query_row(
        "SELECT document FROM plugin_values WHERE plugin = 'devices' AND key = ?1",
        [format!("devices.{}", parent.id)], |row| row.get::<_, String>(0),
    ).optional()?;
    let mut devices = Vec::new();
    if &parent.target.device != primary {
        devices.push(serde_json::json!({"device": parent.target.device, "directory": parent.target.path}));
    }
    if let Some(text) = attached {
        let value: serde_json::Value = decode("plugin_values", "document", serde_json::from_str(&text))?;
        let source = value["devices"].as_array().ok_or_else(|| StorageError::Corrupt {
            table: "plugin_values", column: "document", reason: "invalid device list".to_owned(),
        })?;
        devices.extend(source.iter().filter(|item| item["device"] != primary.as_str()
            && item["device"] != parent.target.device.as_str()).cloned());
    }
    if !devices.is_empty() {
        tx.execute("INSERT INTO plugin_values (plugin, key, document, revision, blobs) VALUES ('devices', ?1, ?2, 1, '[]')",
            params![format!("devices.{child}"), to_json(&serde_json::json!({"devices": devices}))])?;
    }
    Ok(())
}
