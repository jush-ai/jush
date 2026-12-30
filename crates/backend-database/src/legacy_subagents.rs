//! Idempotent startup extraction of legacy in-tree subagents (`nodes.number > 0`)
//! into independent subagent conversations.
//!
//! Releases before subagents became first-class conversations stored each
//! subagent as a child row inside its parent conversation's SQLite file. On
//! startup, this module extracts every remaining child node into its own
//! `conversations/<child_id>.sqlite`, registers its `conversations` and
//! `subagent_conversations` rows in `control.sqlite`, remaps its `usage_ledger`
//! and `usage_costs` rows from `(parent_id, agent = N)` to `(child_id, agent = 0)`,
//! and finally deletes the migrated child rows from the parent SQLite file.
//!
//! Each child receives a deterministic `ConversationId` derived from its
//! existing `NodeId`, so a crash at any step retries cleanly without creating
//! duplicates or losing data. When the parent conversation was marked in
//! `interrupted_turns` by a graceful shutdown, open children stay running with
//! their checkpoint inputs, `running_commands`, `running_jobs`, and their own
//! `interrupted_turns` marks so startup restart-resume continues them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use jush_shared_types::{BlockId, ModelSelection, NodeId, Timestamp, WorkflowChoice};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProjectId};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::StorageError;
use super::columns::{decode, to_json, workflow_columns};
use super::control::ControlService;
use super::conversation_index::{TargetColumns, conversation_by_id, inherit_devices};
use super::conversations::ConversationStores;
use super::selection::Selection;
use super::subagent_conversations::{
    SubagentOutcome, subagent_by_id_in,
};
use super::update::Update;
use super::{DatabaseKind, SchemaFit, schema, schema_fit, sqlite, tree};

/// Summary of legacy subagent extraction at backend startup.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ExtractionSummary {
    pub parents_scanned: usize,
    pub parents_migrated: usize,
    pub subagents_extracted: usize,
}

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

/// Extracts all legacy in-tree subagents (`nodes.number > 0`) found in
/// `conversations` into independent conversations in `control` and `conversations`.
///
/// Once every existing conversation database has been scanned without error,
/// sets `server_settings.legacy_subagents_extracted = 1` so subsequent starts
/// do not re-open every conversation database.
pub async fn extract_legacy_subagents(
    control: &ControlService,
    conversations: &ConversationStores,
    update: Option<Arc<Update>>,
) -> Result<ExtractionSummary, StorageError> {
    if control.legacy_subagents_extracted().await? {
        return Ok(ExtractionSummary::default());
    }
    let dir = conversations.directory().to_path_buf();
    let candidates: Vec<(ConversationId, PathBuf, u64)> = tokio::task::spawn_blocking(move || {
        let mut found = Vec::new();
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(found),
            Err(error) => return Err(StorageError::from(error)),
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "sqlite") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(id) = ConversationId::try_from(stem.to_owned()) else {
                continue;
            };
            let size = match std::fs::metadata(&path) {
                Ok(metadata) if metadata.is_file() && metadata.len() > 0 => metadata.len(),
                Ok(_) => continue,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(StorageError::from(error)),
            };
            found.push((id, path, size));
        }
        // Largest first, matching `ConversationStores::prepare` so progress and
        // ETA stabilize quickly on large conversation databases.
        found.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.as_str().cmp(b.0.as_str())));
        Ok::<_, StorageError>(found)
    })
    .await??;

    let mut summary = ExtractionSummary {
        parents_scanned: candidates.len(),
        ..Default::default()
    };
    let mut had_errors = false;

    for (parent_id, parent_path, file_size) in candidates {
        let p_fit = parent_path.clone();
        let fit = match tokio::task::spawn_blocking(move || schema_fit(&p_fit, DatabaseKind::Conversation)).await {
            Ok(Ok(fit)) => fit,
            Ok(Err(error)) => {
                had_errors = true;
                tracing::warn!(
                    event = "legacy_subagents.scan_failed",
                    conversation = %parent_id,
                    %error,
                    "skipping unreadable conversation database during legacy subagent scan"
                );
                continue;
            }
            Err(error) => {
                had_errors = true;
                tracing::warn!(
                    event = "legacy_subagents.scan_failed",
                    conversation = %parent_id,
                    %error,
                    "blocking legacy subagent scan task failed"
                );
                continue;
            }
        };
        if fit == SchemaFit::Other {
            continue;
        }
        let needs_schema = matches!(fit, SchemaFit::Migrates { .. });
        if needs_schema {
            match conversations.bring_current(&parent_id).await {
                Ok(()) => {}
                Err(StorageError::Closed) => return Err(StorageError::Closed),
                Err(error) => {
                    had_errors = true;
                    tracing::warn!(
                        event = "legacy_subagents.schema_failed",
                        conversation = %parent_id,
                        %error,
                        "failed to migrate conversation schema before legacy subagent scan"
                    );
                    if let Some(update) = &update {
                        update.finished(file_size);
                    }
                    continue;
                }
            }
        }
        let p_check = parent_path.clone();
        let has_legacy = match tokio::task::spawn_blocking(move || has_legacy_nodes(&p_check)).await {
            Ok(Ok(flag)) => flag,
            Ok(Err(error)) => {
                had_errors = true;
                tracing::warn!(
                    event = "legacy_subagents.scan_failed",
                    conversation = %parent_id,
                    %error,
                    "skipping unreadable conversation database during legacy subagent scan"
                );
                if needs_schema && let Some(update) = &update {
                    update.finished(file_size);
                }
                continue;
            }
            Err(error) => {
                had_errors = true;
                tracing::warn!(
                    event = "legacy_subagents.scan_failed",
                    conversation = %parent_id,
                    %error,
                    "blocking legacy subagent scan task failed"
                );
                if needs_schema && let Some(update) = &update {
                    update.finished(file_size);
                }
                continue;
            }
        };
        if !has_legacy {
            if needs_schema && let Some(update) = &update {
                update.finished(file_size);
            }
            continue;
        }
        let reported = Arc::new(AtomicU64::new(0));
        match extract_one_parent(
            control,
            conversations,
            &parent_id,
            &parent_path,
            update.clone(),
            file_size,
            reported.clone(),
        )
        .await
        {
            Ok(0) => {}
            Ok(extracted) => {
                summary.parents_migrated += 1;
                summary.subagents_extracted += extracted;
            }
            Err(StorageError::Closed) => return Err(StorageError::Closed),
            Err(error) => {
                had_errors = true;
                tracing::warn!(
                    event = "legacy_subagents.parent_failed",
                    conversation = %parent_id,
                    %error,
                    "failed to extract legacy subagents for conversation; will retry on next start"
                );
            }
        }
        if let Some(update) = &update {
            let already = reported.load(Ordering::Relaxed);
            update.finished(file_size.saturating_sub(already));
        }
    }

    if !had_errors {
        control.set_legacy_subagents_extracted(true).await?;
    }
    Ok(summary)
}

async fn extract_one_parent(
    control: &ControlService,
    conversations: &ConversationStores,
    parent_id: &ConversationId,
    parent_path: &PathBuf,
    update: Option<Arc<Update>>,
    file_size: u64,
    reported: Arc<AtomicU64>,
) -> Result<usize, StorageError> {
    let pid_check = parent_id.clone();
    let Some(parent_interrupted) = control
        .call(move |connection, _| {
            let exists: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM conversations WHERE id = ?1)",
                [pid_check.as_str()],
                |row| row.get(0),
            )?;
            if !exists {
                return Ok(None);
            }
            let interrupted: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM interrupted_turns WHERE conversation_id = ?1)",
                [pid_check.as_str()],
                |row| row.get(0),
            )?;
            Ok(Some(interrupted))
        })
        .await?
    else {
        return Ok(0);
    };
    let pid = parent_id.clone();
    let p = parent_path.clone();
    let nodes = tokio::task::spawn_blocking(move || read_legacy_nodes(&pid, &p)).await??;
    if nodes.is_empty() {
        return Ok(0);
    }

    // 1. Copy each child node's history into its own SQLite file (idempotent),
    // read written texts for any child with an undelivered report, and collect
    // copied running_commands job ids for preserved running children.
    // Tick `update` after each child so large parent databases move the
    // progress bar and ETA smoothly; the final slice is reported when the
    // parent finishes.
    let per_child = file_size / (nodes.len() as u64 + 1);
    let dir = conversations.directory().to_path_buf();
    let p_path = parent_path.clone();
    let copy_specs: Vec<(String, ConversationId, bool, bool, i64)> = nodes
        .iter()
        .map(|n| {
            let needs_written = n.closed_phase.is_some() && !n.delivered;
            let preserve_running = n.closed_phase.is_none() && parent_interrupted;
            (
                n.node_id.clone(),
                n.child_conv_id.clone(),
                needs_written,
                preserve_running,
                n.started_at,
            )
        })
        .collect();
    let (written_by_child, running_jobs_by_child): (
        HashMap<ConversationId, String>,
        HashMap<ConversationId, Vec<String>>,
    ) = tokio::task::spawn_blocking(move || {
        let mut texts = HashMap::new();
        let mut jobs = HashMap::new();
        for (old_node_id, child_id, needs_written, preserve_running, started_at) in copy_specs {
            let dest = dir.join(format!("{}.sqlite", child_id.as_str().to_ascii_lowercase()));
            if !dest.exists() {
                copy_node_to_new_db(&p_path, &old_node_id, &child_id, &dest, preserve_running)?;
            }
            // A previous attempt can have committed the copy before the
            // control transaction. A file alone isn't proof of that copy.
            let conn = Connection::open_with_flags(
                &dest, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            conn.query_row("SELECT 1 FROM nodes WHERE id = ?1 AND number = 0 AND parent_id IS NULL",
                [child_id.as_str()], |_| Ok(()))?;
            if preserve_running {
                let mut stmt = conn.prepare("SELECT job_id FROM running_commands")?;
                let child_jobs: Vec<String> = stmt
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                if !child_jobs.is_empty() {
                    jobs.insert(child_id.clone(), child_jobs);
                }
            }
            if needs_written {
                let since = decode("nodes", "started_at", Timestamp::from_millisecond(started_at))?;
                let child_node = decode("nodes", "id", NodeId::try_from(child_id.as_str().to_owned()))?;
                texts.insert(child_id, tree::legacy_report(&conn, &child_node, since)?);
            }
            if let Some(update) = &update
                && per_child > 0
            {
                update.advance_bytes(per_child);
                reported.fetch_add(per_child, Ordering::Relaxed);
            }
        }
        Ok::<_, StorageError>((texts, jobs))
    })
    .await??;

    // 2. Register conversations, subagent_conversations, remap usage/schedules/wakes/jobs,
    // and enqueue pending completion notices for crash-aborted or undelivered children.
    let pid = parent_id.clone();
    let extracted_count = nodes.len();
    let node_to_conv: HashMap<String, ConversationId> = nodes
        .iter()
        .map(|n| (n.node_id.clone(), n.child_conv_id.clone()))
        .collect();
    let parent_exists = control
        .call(move |connection, now| {
            let tx = connection.transaction()?;
            let Some(parent) = conversation_by_id(&tx, &pid)? else {
                return Ok(false);
            };
            let project_id: Option<ProjectId> = match &parent.target {
                Selection::Project { project_id, .. } => Some(project_id.clone()),
                _ => None,
            };
            let parent_workflow_id: Option<String> = match &parent.workflow {
                WorkflowChoice::Workflow { id, .. } => Some(id.clone()),
                _ => None,
            };
            let (wf_kind, wf_id_col, wf_wt) = workflow_columns(&parent.workflow);

            let mut max_number = 0u64;
            let mut needs_wake: Vec<(ConversationId, String)> = Vec::new();
            for node in &nodes {
                max_number = max_number.max(node.number);
                let already_exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM subagent_conversations WHERE conversation_id = ?1)",
                    [node.child_conv_id.as_str()],
                    |row| row.get(0),
                )?;
                if already_exists {
                    continue;
                }

                let spawner_id = node
                    .parent_node_id
                    .as_deref()
                    .and_then(|p| node_to_conv.get(p).cloned())
                    .unwrap_or_else(|| parent.id.clone());

                let target = resolve_legacy_placement(
                    &tx,
                    &parent.target,
                    node.placement_device.as_deref(),
                    node.placement_directory.as_deref(),
                )?;
                let t_cols = TargetColumns::of(&target);

                let model_json = node
                    .model
                    .as_deref()
                    .and_then(|text| serde_json::from_str::<ModelSelection>(text).ok())
                    .or_else(|| parent.model.clone())
                    .as_ref()
                    .map(to_json);

                let title_origin = if node.description.is_empty() {
                    "placeholder"
                } else {
                    "message"
                };
                let was_running = node.closed_phase.is_none();
                let preserve_running = was_running && parent_interrupted;
                let (ended_at, outcome, error) = if preserve_running {
                    (None, None, None)
                } else {
                    let ended_at = node.closed_at.or_else(|| Some(now.as_millisecond()));
                    let outcome = node
                        .closed_phase
                        .as_deref()
                        .and_then(SubagentOutcome::parse)
                        .unwrap_or(SubagentOutcome::Aborted);
                    let error = if outcome == SubagentOutcome::Error {
                        Some(node.failure.clone().unwrap_or_else(|| "the subagent failed".to_owned()))
                    } else {
                        None
                    };
                    (ended_at, Some(outcome), error)
                };
                let started_by = node
                    .started_by
                    .as_deref()
                    .and_then(|s| BlockId::try_from(s).ok());

                tx.execute(
                    "INSERT OR IGNORE INTO conversations (
                        id, user_id, workspace_id, title, title_origin, archived_at, pinned, sort_order,
                        read_revision, unread_revision, unread_failed,
                        target_kind, target_device_id, target_path, target_project_id,
                        target_worktree_name, target_worktree_path,
                        context_version, model, workflow_kind, workflow_id, workflow_worktree,
                        created_at, updated_at, devices_revision
                     ) VALUES (
                        ?1, ?2, ?3, ?4, ?5, NULL, 0, 0,
                        0, 0, 0,
                        ?6, ?7, ?8, ?9,
                        ?10, ?11,
                        0, ?12, ?13, ?14, ?15,
                        ?16, ?17, 0
                     )",
                    params![
                        node.child_conv_id.as_str(),
                        parent.owner.as_str(),
                        parent.workspace.as_str(),
                        node.description,
                        title_origin,
                        t_cols.kind,
                        t_cols.device,
                        t_cols.path,
                        t_cols.project,
                        t_cols.worktree_name,
                        t_cols.worktree_path,
                        model_json,
                        wf_kind,
                        wf_id_col,
                        wf_wt,
                        node.started_at,
                        ended_at.unwrap_or(node.started_at),
                    ],
                )?;

                tx.execute(
                    "INSERT OR IGNORE INTO subagent_conversations (
                        conversation_id, root_conversation_id, private_parent_id,
                        project_id, workflow_id, number, private_origin, forked_from_number,
                        profile, can_spawn, web_search, context_limit, instructions,
                        home_kind, private_profile, own_model, started_at, ended_at, outcome, error
                     ) VALUES (
                        ?1, ?2, ?3,
                        ?4, ?5, ?6, ?7, ?8,
                        ?9, ?10, ?11, ?12, ?13,
                        'native', ?9, (SELECT model FROM conversations WHERE id = ?1), ?14, ?15, ?16, ?17
                     )",
                    params![
                        node.child_conv_id.as_str(),
                        parent.id.as_str(),
                        spawner_id.as_str(),
                        project_id.as_ref().map(ProjectId::as_str),
                        parent_workflow_id.as_deref(),
                        i64::try_from(node.number).unwrap_or(i64::MAX),
                        started_by.as_ref().map(BlockId::as_str),
                        node.forked_from.and_then(|n| i64::try_from(n).ok()),
                        node.profile.as_deref(),
                        i64::from(node.can_spawn),
                        i64::from(node.web_search),
                        node.context_limit.and_then(|n| i64::try_from(n).ok()),
                        node.instructions.as_deref(),
                        node.started_at,
                        ended_at,
                        outcome.map(SubagentOutcome::as_str),
                        error.as_deref(),
                    ],
                )?;
                tx.execute("UPDATE conversation_roles SET round = ?2, stopped = ?3 WHERE conversation_id = ?1",
                    params![node.child_conv_id.as_str(), i64::try_from(node.round).unwrap_or(1),
                            outcome == Some(SubagentOutcome::Aborted)])?;
                tx.execute("INSERT OR IGNORE INTO pool_enrollments (conversation_id, profile)
                    SELECT sc.conversation_id, sc.private_profile FROM subagent_conversations sc
                      JOIN projects p ON p.id = sc.project_id AND p.pool_workflow_id = sc.workflow_id
                     WHERE sc.conversation_id = ?1", [node.child_conv_id.as_str()])?;
                inherit_devices(&tx, &parent.id, &node.child_conv_id, now)?;

                if preserve_running {
                    tx.execute(
                        "INSERT OR IGNORE INTO interrupted_turns (conversation_id, root) VALUES (?1, 1)",
                        [node.child_conv_id.as_str()],
                    )?;
                    if let Some(child_jobs) = running_jobs_by_child.get(&node.child_conv_id) {
                        for job_id in child_jobs {
                            tx.execute(
                                "UPDATE running_jobs SET conversation_id = ?1,
                                    round = (SELECT round FROM members WHERE conversation_id = ?1)
                                 WHERE job_id = ?2 AND conversation_id = ?3",
                                params![node.child_conv_id.as_str(), job_id, parent.id.as_str()],
                            )?;
                        }
                    }
                }

                // Remap usage_ledger and usage_costs from (parent_id, legacy_number) -> (child_conv_id, 0).
                let legacy_num = i64::try_from(node.number).unwrap_or(i64::MAX);
                tx.execute(
                    "UPDATE usage_ledger SET conversation_id = ?1, agent = 0, home_id = ?2, home_number = ?3,
                        own_lifetime = (SELECT lifetime FROM conversation_roles WHERE conversation_id = ?1),
                        home_lifetime = (SELECT lifetime FROM conversation_roles WHERE conversation_id = ?2)
                     WHERE conversation_id = ?2 AND agent = ?3
                       AND own_lifetime IS (SELECT lifetime FROM conversation_roles WHERE conversation_id = ?2)",
                    params![node.child_conv_id.as_str(), parent.id.as_str(), legacy_num],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO usage_costs
                       SELECT ?1, 0, input_tokens, cache_write_tokens, cache_read_tokens, output_tokens,
                               price_total, price_input, price_cache_write, price_cache_read, price_output, calls, NULL, NULL
                         FROM usage_costs WHERE conversation_id = ?2 AND agent = ?3 AND home_lifetime IS NULL",
                    params![node.child_conv_id.as_str(), parent.id.as_str(), legacy_num],
                )?;
                tx.execute(
                    "UPDATE usage_costs SET home_lifetime = (SELECT lifetime FROM conversation_roles WHERE conversation_id = ?1)
                      WHERE conversation_id = ?1 AND agent = ?2 AND home_lifetime IS NULL",
                    params![parent.id.as_str(), legacy_num],
                )?;

                // Remap schedules, schedule_runs, and pending_wakes referencing the legacy child node.
                tx.execute(
                    "UPDATE schedules SET conversation_id = ?1, agent_id = NULL
                     WHERE conversation_id = ?2 AND agent_id = ?3",
                    params![node.child_conv_id.as_str(), parent.id.as_str(), node.node_id],
                )?;
                tx.execute(
                    "UPDATE schedule_runs SET agent_id = NULL WHERE agent_id = ?1",
                    [node.node_id.as_str()],
                )?;
                tx.execute(
                    "UPDATE OR IGNORE pending_wakes SET recipient_id = ?1, recipient_node = NULL
                     WHERE recipient_id = ?2 AND recipient_node = ?3",
                    params![node.child_conv_id.as_str(), parent.id.as_str(), node.node_id],
                )?;
                tx.execute(
                    "DELETE FROM pending_wakes WHERE recipient_id = ?1 AND recipient_node = ?2",
                    params![parent.id.as_str(), node.node_id],
                )?;
                tx.execute(
                    "UPDATE pending_wakes SET sender_id = ?1, sender_node = ?1
                     WHERE sender_id = ?2 AND sender_node = ?3",
                    params![node.child_conv_id.as_str(), parent.id.as_str(), node.node_id],
                )?;

                // Preserve completion notice for crash-aborted or closed-but-undelivered legacy
                // subagents. Children preserved for restart-resume notify their spawner once they
                // finish or settle.
                if !preserve_running
                    && (was_running || !node.delivered)
                    && outcome.is_some()
                {
                    let written = written_by_child
                        .get(&node.child_conv_id)
                        .cloned()
                        .unwrap_or_default();
                    let content = std::iter::once(written.as_str())
                        .chain(error.as_deref())
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    needs_wake.push((node.child_conv_id.clone(), content));
                }
            }

            // The parent's round is known only after all nodes are inserted.
            for node in &nodes {
                tx.execute(
                    "INSERT OR IGNORE INTO subagent_rounds (conversation_id, round, caller_id, caller_round, origin, source)
                     SELECT child.conversation_id, child.round, child.private_parent_id,
                            (SELECT round FROM members WHERE conversation_id = child.private_parent_id),
                            child.private_origin, 'dispatch'
                       FROM members child
                      WHERE child.conversation_id = ?1",
                    [node.child_conv_id.as_str()],
                )?;
            }
            // Enqueue completion wakes after all child rows are inserted so
            // escalation walks the complete spawner chain cleanly.
            for (child_id, content) in needs_wake {
                if let Some(sub) = subagent_by_id_in(&tx, &child_id)? {
                    super::delegation::report_in(&tx, &sub, content, now)?;
                }
            }

            if max_number > 0 {
                let next_val = i64::try_from(max_number + 1).unwrap_or(i64::MAX);
                tx.execute(
                    "UPDATE conversations SET next_agent_number = MAX(next_agent_number, ?2) WHERE id = ?1",
                    params![parent.id.as_str(), next_val],
                )?;
                if let Some(proj) = &project_id {
                    tx.execute(
                        "UPDATE projects SET next_agent_number = MAX(next_agent_number, ?2) WHERE id = ?1",
                        params![proj.as_str(), next_val],
                    )?;
                }
            }
            tx.commit()?;
            Ok(true)
        })
        .await?;

    if !parent_exists {
        return Ok(0);
    }

    // 3. Remove migrated child nodes from parent SQLite file after control commit.
    conversations
        .db(parent_id)
        .call(delete_legacy_nodes_on)
        .await?;
    Ok(extracted_count)
}

/// Resolves a legacy child's stored `(placement_device, placement_directory)`
/// into the right `Selection`, preserving Cloud targets (managed devices) and
/// parent Project targets when the child ran in the parent's project directory.
fn resolve_legacy_placement(
    tx: &Connection,
    parent_target: &Selection,
    placement_device: Option<&str>,
    placement_directory: Option<&str>,
) -> Result<Selection, StorageError> {
    let Some(dir) = placement_directory else {
        return Ok(parent_target.clone());
    };
    let Some(dev_str) = placement_device else {
        return Ok(Selection::Cloud { path: Some(dir.to_owned()) });
    };
    let Ok(device_id) = DeviceId::try_from(dev_str) else {
        return Ok(parent_target.clone());
    };
    // Preserve parent's Project selection when the child worked in the same project path.
    if let Selection::Project {
        device_id: parent_dev,
        path: parent_path,
        worktree,
        ..
    } = parent_target
    {
        let effective_path = worktree.as_ref().map(|w| w.path.as_str()).unwrap_or(parent_path.as_str());
        if *parent_dev == device_id && effective_path == dir {
            return Ok(parent_target.clone());
        }
    }
    let kind: Option<String> = tx
        .query_row("SELECT kind FROM devices WHERE id = ?1", [device_id.as_str()], |row| row.get(0))
        .optional()?;
    if kind.as_deref() == Some("managed") {
        return Ok(Selection::Cloud { path: Some(dir.to_owned()) });
    }
    Ok(Selection::Directory {
        device_id,
        path: dir.to_owned(),
    })
}

pub(crate) fn has_legacy_nodes(path: &Path) -> Result<bool, StorageError> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    let has_nodes_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'nodes')",
        [],
        |row| row.get(0),
    )?;
    if !has_nodes_table {
        return Ok(false);
    }
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM nodes WHERE number > 0)", [], |row| row.get(0))?)
}

fn read_legacy_nodes(parent_id: &ConversationId, path: &PathBuf) -> Result<Vec<LegacyNode>, StorageError> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    let has_any: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM nodes WHERE number > 0)", [], |row| row.get(0))?;
    if !has_any {
        return Ok(Vec::new());
    }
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

/// Rewrites `agentInputs[*].message.recipientId` in a legacy child's checkpoint
/// JSON from `old_node_id` (32-hex) to its promoted `child_conv_id` (hyphenated),
/// so `AgentSession::restore` accepts pending agent messages on resume.
fn rewrite_checkpoint_state(state_json: &str, old_node_id: &str, new_node_id: &str) -> String {
    if old_node_id == new_node_id {
        return state_json.to_owned();
    }
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(state_json) else {
        return state_json.to_owned();
    };
    let mut changed = false;
    if let Some(inputs) = value.get_mut("agentInputs").and_then(|v| v.as_array_mut()) {
        for input in inputs {
            if let Some(recipient) = input
                .get_mut("message")
                .and_then(|m| m.get_mut("recipientId"))
                && recipient.as_str() == Some(old_node_id)
            {
                *recipient = serde_json::Value::String(new_node_id.to_owned());
                changed = true;
            }
        }
    }
    if changed {
        serde_json::to_string(&value).unwrap_or_else(|_| state_json.to_owned())
    } else {
        state_json.to_owned()
    }
}

/// Remaps any `old_node_id` key in a `running_commands.places` JSON object to
/// `new_node_id`.
fn rewrite_command_places(places_json: &str, old_node_id: &str, new_node_id: &str) -> String {
    if old_node_id == new_node_id {
        return places_json.to_owned();
    }
    let Ok(mut map) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(places_json)
    else {
        return places_json.to_owned();
    };
    if let Some(seen) = map.remove(old_node_id) {
        map.entry(new_node_id.to_owned()).or_insert(seen);
        serde_json::to_string(&map).unwrap_or_else(|_| places_json.to_owned())
    } else {
        places_json.to_owned()
    }
}

fn copy_node_to_new_db(
    parent_path: &PathBuf,
    old_node_id: &str,
    child_conv_id: &ConversationId,
    dest_path: &PathBuf,
    preserve_running: bool,
) -> Result<(), StorageError> {
    let tmp_path = dest_path.with_extension("sqlite.tmp");
    let tmp_wal = PathBuf::from(format!("{}-wal", tmp_path.display()));
    let tmp_shm = PathBuf::from(format!("{}-shm", tmp_path.display()));
    let _ = std::fs::remove_file(&tmp_path);
    let _ = std::fs::remove_file(&tmp_wal);
    let _ = std::fs::remove_file(&tmp_shm);

    {
        let mut conn = Connection::open(&tmp_path)?;
        schema::DatabaseKind::Conversation.schema().prepare_new(&conn)?;
        sqlite::configure(&conn)?;
        schema::DatabaseKind::Conversation
            .schema()
            .apply(&mut conn, &tmp_path, &schema::NoBlobs)?;
        conn.execute(
            "ATTACH DATABASE ?1 AS src",
            [parent_path.to_string_lossy().as_ref()],
        )?;
        let tx = conn.transaction()?;

        let raw_state: String = tx.query_row(
            "SELECT state FROM src.nodes WHERE id = ?1",
            [old_node_id],
            |row| row.get(0),
        )?;
        let state = rewrite_checkpoint_state(&raw_state, old_node_id, child_conv_id.as_str());

        // Copy root node (promoted from child node -> parent_id = NULL, number = 0).
        tx.execute(
            "INSERT INTO main.nodes (
                id, number, parent_id, description, profile, instructions, round, started_at,
                can_spawn, closed_phase, closed_at, failure, delivered, state, output_revision,
                forked_from, placement_device, placement_directory, context_limit, leaf, cut,
                started_by, model, web_search
             )
             SELECT
                ?1, 0, NULL, description, NULL, NULL, 1, started_at,
                0, NULL, NULL, NULL, 0, ?2, output_revision,
                NULL, NULL, NULL, NULL, leaf, cut,
                NULL, NULL, web_search
             FROM src.nodes WHERE id = ?3",
            params![child_conv_id.as_str(), state, old_node_id],
        )?;

        // Copy dictionaries referenced by this node's blocks.
        tx.execute(
            "INSERT OR IGNORE INTO main.dictionaries (id, bytes)
             SELECT d.id, d.bytes FROM src.dictionaries d
             WHERE d.id IN (SELECT DISTINCT dictionary FROM src.blocks WHERE node_id = ?1 AND dictionary IS NOT NULL)",
            [old_node_id],
        )?;

        // Copy contents referenced by this node's blocks.
        tx.execute(
            "INSERT OR IGNORE INTO main.contents (id, hash, bytes)
             SELECT c.id, c.hash, c.bytes FROM src.contents c
             WHERE c.id IN (
               SELECT DISTINCT bc.content FROM src.block_contents bc
               JOIN src.blocks b ON b.record = bc.record
               WHERE b.node_id = ?1
             )",
            [old_node_id],
        )?;

        // Copy blocks preserving record ids so block_contents / block_blobs / block_attachments map 1:1.
        tx.execute(
            "INSERT INTO main.blocks (
                record, node_id, idx, follows, replaces, format, type, id, turn_id, command,
                source, status, forkable, placement, created_at, outside_turn, resumed,
                summary_tokens, dictionary, body, left_running
             )
             SELECT
                record, ?1, idx, follows, replaces, format, type, id, turn_id, command,
                source, status, forkable, placement, created_at, outside_turn, resumed,
                summary_tokens, dictionary, body, left_running
             FROM src.blocks WHERE node_id = ?2",
            params![child_conv_id.as_str(), old_node_id],
        )?;

        tx.execute(
            "INSERT INTO main.block_contents (record, content)
             SELECT bc.record, bc.content FROM src.block_contents bc
             JOIN src.blocks b ON b.record = bc.record
             WHERE b.node_id = ?1",
            [old_node_id],
        )?;

        tx.execute(
            "INSERT INTO main.path_runs (node_id, start, first, length, source)
             SELECT ?1, start, first, length, NULL
             FROM src.path_runs WHERE node_id = ?2",
            params![child_conv_id.as_str(), old_node_id],
        )?;

        tx.execute(
            "INSERT INTO main.block_blobs (node_id, idx, blob)
             SELECT ?1, bb.idx, bb.blob
             FROM src.block_blobs bb
             WHERE bb.node_id = ?2",
            params![child_conv_id.as_str(), old_node_id],
        )?;

        // Copy attachments referenced by this node's blocks or uploaded by this node.
        tx.execute(
            "INSERT OR IGNORE INTO main.attachments (
                number, name, media_type, size, width, height, blob, node_id, source_device, source_path
             )
             SELECT
                a.number, a.name, a.media_type, a.size, a.width, a.height, a.blob,
                CASE WHEN a.node_id IS NOT NULL THEN ?1 ELSE NULL END,
                a.source_device, a.source_path
             FROM src.attachments a
             WHERE a.node_id = ?2
                OR a.number IN (
                  SELECT DISTINCT ba.attachment FROM src.block_attachments ba
                  WHERE ba.node_id = ?2
                )",
            params![child_conv_id.as_str(), old_node_id],
        )?;

        tx.execute(
            "INSERT OR IGNORE INTO main.block_attachments (node_id, idx, attachment)
             SELECT ?1, ba.idx, ba.attachment
             FROM src.block_attachments ba
             WHERE ba.node_id = ?2",
            params![child_conv_id.as_str(), old_node_id],
        )?;

        // Copy ended command outputs referenced by this node's blocks.
        tx.execute(
            "INSERT OR IGNORE INTO main.command_outputs (
                command_id, ended_at, ending, blob, missing_bytes, missing_reason,
                not_stored, title, media, started_at
             )
             SELECT
                co.command_id, co.ended_at, co.ending, co.blob, co.missing_bytes, co.missing_reason,
                co.not_stored, co.title, co.media, co.started_at
             FROM src.command_outputs co
             WHERE co.command_id IN (
               SELECT DISTINCT command FROM src.blocks WHERE node_id = ?1 AND command IS NOT NULL
             )",
            [old_node_id],
        )?;

        // Copy in-flight running commands for preserved running children so
        // startup adoption and restart-resume keep following live device jobs.
        if preserve_running {
            let mut stmt = tx.prepare(
                "SELECT command_id, device_id, job_id, tool_use_id, started_at, places, title,
                        turn_id, script, service
                 FROM src.running_commands
                 WHERE node_id = ?1",
            )?;
            let rows = stmt
                .query_map([old_node_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, Option<String>>(7)?,
                        row.get::<_, String>(8)?,
                        row.get::<_, i64>(9)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            drop(stmt);
            for (
                command_id,
                device_id,
                job_id,
                tool_use_id,
                started_at,
                places,
                title,
                turn_id,
                script,
                service,
            ) in rows
            {
                let remapped_places =
                    rewrite_command_places(&places, old_node_id, child_conv_id.as_str());
                tx.execute(
                    "INSERT OR IGNORE INTO main.running_commands (
                        command_id, node_id, device_id, job_id, tool_use_id, started_at, places,
                        title, turn_id, script, service
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        command_id,
                        child_conv_id.as_str(),
                        device_id,
                        job_id,
                        tool_use_id,
                        started_at,
                        remapped_places,
                        title,
                        turn_id,
                        script,
                        service,
                    ],
                )?;
            }
        }

        // Carry over parent sequences and advance past any copied ids so a
        // reopened or resumed migrated subagent never collides with copied commands or attachments.
        tx.execute(
            "INSERT INTO main.sequences (name, next)
             SELECT name, next FROM src.sequences WHERE 1
             ON CONFLICT (name) DO UPDATE SET next = MAX(sequences.next, excluded.next)",
            [],
        )?;
        let next_att: i64 = tx.query_row(
            "SELECT COALESCE(MAX(number), 0) + 1 FROM main.attachments",
            [],
            |row| row.get(0),
        )?;
        let next_cmd: i64 = tx.query_row(
            "SELECT COALESCE(MAX(n), 0) + 1 FROM (
                SELECT CASE WHEN command_id GLOB '[0-9]*' THEN CAST(command_id AS INTEGER) ELSE 0 END AS n FROM main.command_outputs
                UNION ALL
                SELECT CASE WHEN command_id GLOB '[0-9]*' THEN CAST(command_id AS INTEGER) ELSE 0 END AS n FROM main.running_commands
             )",
            [],
            |row| row.get(0),
        )?;
        for (name, next) in [
            ("command", next_cmd),
            ("agent", 1i64),
            ("tab", 1i64),
            ("attachment", next_att),
            ("device", 1i64),
        ] {
            tx.execute(
                "INSERT INTO main.sequences (name, next) VALUES (?1, ?2)
                 ON CONFLICT (name) DO UPDATE SET next = MAX(next, excluded.next)",
                params![name, next],
            )?;
        }

        tx.commit()?;
        conn.execute("DETACH DATABASE src", [])?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    }

    let _ = std::fs::remove_file(&tmp_wal);
    let _ = std::fs::remove_file(&tmp_shm);
    std::fs::rename(&tmp_path, dest_path)?;
    Ok(())
}

/// How many blocks one transaction of the deletion removes.
///
/// The write-ahead log holds all that a transaction changed until it ends:
/// about 0.2 GB for this many, where a database of several gigabytes deleted
/// in one took as much again. It takes about as long either way.
const BLOCKS_AT_ONCE: i64 = 20_000;

/// How many pages one transaction gives back to the file system, for the same
/// reason.
const PAGES_AT_ONCE: i64 = 25_000;

/// Deletes the child nodes with all their rows and gives the pages back to the
/// file system, in many transactions.
///
/// The nodes' own rows go last. While one is left the next start finds it,
/// finds its conversation made, and goes on with the deletion, so one cut
/// short is finished.
fn delete_legacy_nodes_on(conn: &mut Connection) -> Result<(), StorageError> {
    while delete_legacy_blocks(conn)? {}
    // Make room for the next database before extracting more children.
    while super::sqlite::give_back(conn, PAGES_AT_ONCE)? {}
    // Their path_runs and running_commands go with them.
    conn.execute("DELETE FROM nodes WHERE number > 0", [])?;
    Ok(())
}

/// Deletes the next blocks of the child nodes and the contents only they
/// named; false when none is left.
fn delete_legacy_blocks(conn: &mut Connection) -> Result<bool, StorageError> {
    let tx = conn.transaction()?;
    let records: Vec<i64> = tx
        .prepare_cached(
            "SELECT blocks.record FROM nodes JOIN blocks ON blocks.node_id = nodes.id
             WHERE nodes.number > 0 LIMIT ?1",
        )?
        .query_map([BLOCKS_AT_ONCE], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut named: Vec<i64> = Vec::new();
    {
        let mut contents = tx.prepare_cached("SELECT content FROM block_contents WHERE record = ?1")?;
        let mut delete = tx.prepare_cached("DELETE FROM blocks WHERE record = ?1")?;
        for record in &records {
            for content in contents.query_map([record], |row| row.get(0))? {
                named.push(content?);
            }
            delete.execute([record])?;
        }
    }
    named.sort_unstable();
    named.dedup();
    super::contents::remove_unnamed(&tx, named)?;
    tx.commit()?;
    Ok(!records.is_empty())
}
