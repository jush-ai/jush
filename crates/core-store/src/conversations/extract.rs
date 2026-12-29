//! Promoting a node of an older tree to a conversation. Prepare the file
//! before publishing its ID in the index. Remove the original nodes only
//! after the index has committed. The caller runs this before any session,
//! device or background task can use the files.

use std::path::{Path, PathBuf};

use jush_web_api_protocol::ids::ConversationId;
use rusqlite::{Connection, OpenFlags, params};

use super::{ConversationStores, DatabaseFile, holding};
use crate::{StorageError, contents, schema, sqlite};

impl ConversationStores {
    pub async fn extract_node(
        &self, from: &ConversationId, node: String, to: &ConversationId, keep_commands: bool,
    ) -> Result<(), StorageError> {
        let source = DatabaseFile::of(from).path(self.directory());
        let file = DatabaseFile::of(to);
        let dest = file.path(self.directory());
        let to = to.clone();
        let turn = self.0.opening.acquire(file).await;
        holding(turn, move || {
            if !dest.try_exists()? {
                copy_node_to_new_db(&source, &node, &to, &dest, keep_commands)?;
            }
            // A crash after the rename and before registration leaves a
            // complete file. Its name alone isn't proof it was our copy.
            let copy = Connection::open_with_flags(&dest, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
            let original = Connection::open_with_flags(&source, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
            let (started, revision): (i64, i64) = original.query_row(
                "SELECT started_at, output_revision FROM nodes WHERE id = ?1 AND number > 0", [&node],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            copy.query_row(
                "SELECT 1 FROM nodes WHERE id = ?1 AND number = 0 AND parent_id IS NULL
                   AND started_at = ?2 AND output_revision = ?3", params![to.as_str(), started, revision], |_| Ok(()),
            )?;
            Ok(())
        }).await.map(|_| ())
    }

    /// All numbered children have been copied and registered. A side
    /// question has no number and stays with its root.
    pub async fn finish_extraction(&self, from: &ConversationId) -> Result<(), StorageError> {
        self.db(from).call(delete_legacy_nodes_on).await
    }
}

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
    parent_path: &Path,
    old_node_id: &str,
    child_conv_id: &ConversationId,
    dest_path: &Path,
    preserve_running: bool,
) -> Result<(), StorageError> {
    let tmp_path = dest_path.with_extension("sqlite.tmp");
    let tmp_wal = PathBuf::from(format!("{}-wal", tmp_path.display()));
    let tmp_shm = PathBuf::from(format!("{}-shm", tmp_path.display()));
    for path in [&tmp_path, &tmp_wal, &tmp_shm] {
        if path.try_exists()? { std::fs::remove_file(path)?; }
    }

    {
        let mut conn = Connection::open(&tmp_path)?;
        schema::CONVERSATION.prepare_new(&conn)?;
        sqlite::configure(&conn)?;
        schema::CONVERSATION.apply(&mut conn, &tmp_path, &schema::NoBlobs)?;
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

        tx.execute(
            "INSERT INTO main.schedule_withdrawals (node_id, input_id)
             SELECT ?1, input_id FROM src.schedule_withdrawals WHERE node_id = ?2",
            params![child_conv_id.as_str(), old_node_id],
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
                not_stored, title, media, started_at, labels, assignment_id
             )
             SELECT
                co.command_id, co.ended_at, co.ending, co.blob, co.missing_bytes, co.missing_reason,
                co.not_stored, co.title, co.media, co.started_at, co.labels, co.assignment_id
             FROM src.command_outputs co
             WHERE co.command_id IN (
               SELECT DISTINCT command FROM src.blocks WHERE node_id = ?1 AND command IS NOT NULL
             )",
            [old_node_id],
        )?;

        // Copy in-flight running commands for preserved running children so
        // startup adoption and restart-resume keep following live device jobs.
        if preserve_running {
            tx.execute(
                "INSERT INTO main.running_commands (
                    command_id, node_id, device_id, job_id, tool_use_id, started_at, places,
                    title, turn_id, script, service, labels, assignment_id
                 ) SELECT command_id, ?1, device_id, job_id, tool_use_id, started_at, places,
                          title, turn_id, script, service, labels, assignment_id
                     FROM src.running_commands WHERE node_id = ?2",
                params![child_conv_id.as_str(), old_node_id],
            )?;
            if old_node_id != child_conv_id.as_str() {
                let places = tx.prepare("SELECT command_id, places FROM main.running_commands")?
                    .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for (id, old) in places {
                    let new = rewrite_command_places(&old, old_node_id, child_conv_id.as_str());
                    tx.execute("UPDATE main.running_commands SET places = ?1 WHERE command_id = ?2", params![new, id])?;
                }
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
        let busy: bool = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
        if busy { return Err(std::io::Error::other("the extracted database is still in use").into()) }
    }

    std::fs::rename(&tmp_path, dest_path)?;
    #[cfg(unix)]
    if let Some(dir) = dest_path.parent() { std::fs::File::open(dir)?.sync_all()?; }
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
    // Left to the first content removed later, the pages would all go back in
    // that one transaction, while the conversation is in use.
    while contents::give_back(conn, PAGES_AT_ONCE)? {}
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
    contents::delete_unnamed(&tx, named)?;
    tx.commit()?;
    Ok(!records.is_empty())
}
