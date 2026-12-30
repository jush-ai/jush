//! The records of commands that run.
//!
//! - The `running_jobs` index by device owns dispatch. A start requires
//!   both the command and the one transition from waiting to sent.
//! - The conversation owns the command, from its `running_commands`
//!   insert until the transaction that replaces it with `command_outputs`.
//!   Keep the index until a checkpoint records the tool result and
//!   consumes any report that can wake the node.
//!
//! A backend that starts again reads them to take the commands up when their
//! runners connect (`crates/runner-client/src/device_jobs.rs`).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use jush_agent_store::CommandScope;
use jush_device_interface::{JobDispatch, Seen};
use jush_shared_types::{Block, BlockId, CommandEnd, CommandId, NodeId, ShellToolView, ShellViewStatus, Timestamp, ToolView, TurnId};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, UserId};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::StorageError;
use super::columns::{decode, instant, integer, json, to_json};
use super::command_outputs::{self, CommandOutput};
use super::control::ControlService;
use super::delegation::RoundId;
use super::records::{self, Codec, Stored};

/// A command that runs, as its conversation records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningCommand {
    pub command: CommandId,
    /// The node that ran it.
    pub node: NodeId,
    pub device: DeviceId,
    /// Its job's id on that device.
    pub job: String,
    /// The `shell` call that started it.
    pub tool_use_id: String,
    /// The turn that call belongs to; none for a command recorded before
    /// records kept it.
    pub turn: Option<TurnId>,
    /// That call's title, which the command's reports name and the pages'
    /// view of it carries.
    pub title: String,
    /// That call's script, which the pages' view of the command
    /// carries.
    pub script: String,
    /// Whether the command is currently a service
    /// (`crates/agent-session/src/reports.rs`).
    pub service: bool,
    pub started: Timestamp,
    /// How far each node that looked at it has seen its output, which a
    /// look or a report moves.
    pub places: BTreeMap<NodeId, Seen>,
}

const COLUMNS: &str =
    "command_id, node_id, device_id, job_id, tool_use_id, started_at, places, title, service, turn_id, script";

/// How far one node has seen a running command's output, as the `places`
/// column stores it (command places format 1): any count of bytes is one.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredPlace {
    stdout: u64,
    stderr: u64,
}

/// The `places` column: each node's place, by the node.
#[derive(Serialize, Deserialize, garde::Validate)]
#[serde(transparent)]
struct StoredPlaces(#[garde(skip)] BTreeMap<NodeId, StoredPlace>);

impl StoredPlaces {
    fn of(places: &BTreeMap<NodeId, Seen>) -> Self {
        Self(
            places
                .iter()
                .map(|(node, seen)| {
                    let place = StoredPlace {
                        stdout: seen.stdout,
                        stderr: seen.stderr,
                    };
                    (node.clone(), place)
                })
                .collect(),
        )
    }

    fn places(self) -> BTreeMap<NodeId, Seen> {
        self.0
            .into_iter()
            .map(|(node, place)| {
                let seen = Seen {
                    stdout: place.stdout,
                    stderr: place.stderr,
                };
                (node, seen)
            })
            .collect()
    }
}

/// The command and the call that owns it must survive together. In
/// particular, the command can finish before the next session save.
pub fn record(connection: &mut Connection, running: &RunningCommand, block: &BlockId) -> Result<(), StorageError> {
    let transaction = connection.transaction()?;
    transaction
        .prepare_cached(&format!(
            "INSERT INTO running_commands ({COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)"
        ))?
        .execute(params![
            running.command.as_str(),
            running.node.as_str(),
            running.device.as_str(),
            running.job,
            running.tool_use_id,
            running.started.as_millisecond(),
            to_json(&StoredPlaces::of(&running.places)),
            running.title,
            running.service,
            running.turn.as_ref().map(TurnId::as_str),
            running.script,
        ])?;
    let node = running.node.as_str();
    let (idx, stored) = transaction.query_row(
        "SELECT idx, format, dictionary, body FROM blocks
         WHERE node_id = ?1 AND id = ?2 AND status = 'executing' AND command IS NULL",
        params![node, block.as_str()], |row| Ok((row.get(0)?, Stored::of(row, 1)?)),
    )?;
    let codec = Codec::new(&transaction);
    let mut saved = codec.block("blocks", &stored)?;
    let Block::ToolCall(call) = &mut saved else {
        return Err(StorageError::Corrupt {
            table: "blocks", column: "status", reason: format!("executing block {block} is not a tool call"),
        });
    };
    call.view = Some(ToolView::Shell(ShellToolView::named(running.command.clone(), ShellViewStatus::Running)));
    records::update(&transaction, &codec, node, idx, &saved)?;
    transaction.commit()?;
    Ok(())
}

/// Records that `node` has seen `command`'s output as far as `seen`, in
/// one transaction; nothing for a command that does not run.
pub fn set_place(
    connection: &mut Connection,
    command: &CommandId,
    node: &NodeId,
    seen: Seen,
) -> Result<(), StorageError> {
    let transaction = connection.transaction()?;
    let stored: Option<String> = transaction
        .prepare_cached("SELECT places FROM running_commands WHERE command_id = ?1")?
        .query_row([command.as_str()], |row| row.get(0))
        .optional()?;
    let Some(stored) = stored else {
        return Ok(());
    };
    let mut places = json::<StoredPlaces>("running_commands", "places", &stored)?.places();
    places.insert(node.clone(), seen);
    transaction
        .prepare_cached("UPDATE running_commands SET places = ?2 WHERE command_id = ?1")?
        .execute(params![command.as_str(), to_json(&StoredPlaces::of(&places))])?;
    transaction.commit()?;
    Ok(())
}

/// How far `node` has seen `command`'s output, as its record keeps it;
/// none when the node has not looked, or the command does not run.
pub fn place(connection: &Connection, command: &CommandId, node: &NodeId) -> Result<Option<Seen>, StorageError> {
    let stored: Option<String> = connection
        .prepare_cached("SELECT places FROM running_commands WHERE command_id = ?1")?
        .query_row([command.as_str()], |row| row.get(0))
        .optional()?;
    let Some(stored) = stored else {
        return Ok(None);
    };
    Ok(json::<StoredPlaces>("running_commands", "places", &stored)?
        .places()
        .remove(node))
}

/// Replace the running command with its result and return its index key.
pub fn end(connection: &mut Connection, mut output: CommandOutput) -> Result<Option<String>, StorageError> {
    let transaction = connection.transaction()?;
    let running: Option<(String, i64)> = transaction
        .prepare_cached("DELETE FROM running_commands WHERE command_id = ?1 RETURNING job_id, started_at")?
        .query_row([output.command.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let job = match running {
        Some((job, started)) => {
            output.started = Some(decode("running_commands", "started_at", Timestamp::from_millisecond(started))?);
            Some(job)
        }
        None => None,
    };
    command_outputs::insert_in(&transaction, &[output])?;
    transaction.commit()?;
    Ok(job)
}

/// A scheduled save can replace the watch with a report before the
/// session writes it into a turn. Reports that wait for the user's next
/// turn don't need to reopen the conversation.
pub fn pending_handoff(db: &Connection, command: &CommandId) -> Result<bool, StorageError> {
    Ok(db.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM blocks JOIN nodes ON blocks.node_id = nodes.id
                       WHERE command = ?1 AND status = 'executing' AND closed_phase IS NULL)
             OR EXISTS(SELECT 1 FROM nodes WHERE closed_phase IS NULL AND (
                 EXISTS(SELECT 1 FROM json_each(nodes.state, '$.watches') WHERE json_extract(value, '$.commandId') = ?1)
              OR EXISTS(SELECT 1 FROM json_each(nodes.state, '$.reports') WHERE json_extract(value, '$.commandId') = ?1)))",
    )?.query_row([command.as_str()], |row| row.get(0))?)
}

/// The commands `node` ran that run, oldest first.
pub fn of_node(connection: &Connection, node: &NodeId) -> Result<Vec<RunningCommand>, StorageError> {
    let mut statement = connection.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM running_commands WHERE node_id = ?1 ORDER BY started_at, command_id"
    ))?;
    let mut rows = statement.query([node.as_str()])?;
    let mut running = Vec::new();
    while let Some(row) = rows.next()? {
        running.push(decode_row(row)?);
    }
    Ok(running)
}

/// How a command stands now, as its conversation's records say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// It runs, since then.
    Running { started: Timestamp },
    /// It ended so, then; its start when its row keeps it, which a row
    /// written before rows kept it does not.
    Ended { end: CommandEnd, started: Option<Timestamp>, ended: Timestamp },
    /// The conversation holds no record of it.
    Unknown,
}

/// How each of `commands` stands now: by its `command_outputs` row once it
/// ended, else by its record as running.
pub fn standings(connection: &Connection, commands: &[CommandId]) -> Result<Vec<(CommandId, Standing)>, StorageError> {
    let mut ended = connection
        .prepare_cached("SELECT started_at, ended_at, ending FROM command_outputs WHERE command_id = ?1")?;
    let mut running = connection.prepare_cached("SELECT started_at FROM running_commands WHERE command_id = ?1")?;
    let mut standings = Vec::new();
    for command in commands {
        let row = ended
            .query_row([command.as_str()], |row| {
                Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, i64>(1)?, row.get::<_, Option<String>>(2)?))
            })
            .optional()?;
        let standing = match row {
            Some((started, ended, ending)) => Standing::Ended {
                end: match ending {
                    Some(text) => json("command_outputs", "ending", &text)?,
                    None => CommandEnd::Unrecorded,
                },
                started: started
                    .map(|millis| decode("command_outputs", "started_at", Timestamp::from_millisecond(millis)))
                    .transpose()?,
                ended: decode("command_outputs", "ended_at", Timestamp::from_millisecond(ended))?,
            },
            None => match running.query_row([command.as_str()], |row| row.get::<_, i64>(0)).optional()? {
                Some(millis) => Standing::Running {
                    started: decode("running_commands", "started_at", Timestamp::from_millisecond(millis))?,
                },
                None => Standing::Unknown,
            },
        };
        standings.push((command.clone(), standing));
    }
    Ok(standings)
}

/// Every node that ran a command that runs.
pub fn nodes(connection: &Connection) -> Result<BTreeSet<NodeId>, StorageError> {
    let mut statement = connection.prepare_cached("SELECT DISTINCT node_id FROM running_commands")?;
    let mut rows = statement.query([])?;
    let mut nodes = BTreeSet::new();
    while let Some(row) = rows.next()? {
        nodes.insert(decode("running_commands", "node_id", NodeId::try_from(row.get::<_, String>(0)?))?);
    }
    Ok(nodes)
}

fn decode_row(row: &Row<'_>) -> Result<RunningCommand, StorageError> {
    let table = "running_commands";
    Ok(RunningCommand {
        command: decode(table, "command_id", CommandId::try_from(row.get::<_, String>(0)?))?,
        node: decode(table, "node_id", NodeId::try_from(row.get::<_, String>(1)?))?,
        device: decode(table, "device_id", DeviceId::try_from(row.get::<_, String>(2)?))?,
        job: row.get(3)?,
        tool_use_id: row.get(4)?,
        title: row.get(7)?,
        script: row.get(10)?,
        service: row.get(8)?,
        turn: row
            .get::<_, Option<String>>(9)?
            .map(|turn| decode(table, "turn_id", TurnId::try_from(turn)))
            .transpose()?,
        started: instant(row, table, "started_at")?,
        places: json::<StoredPlaces>(table, "places", &row.get::<_, String>(6)?)?.places(),
    })
}

/// A job the control database records on a device. Older entries don't
/// name the command whose saved output proves the entry stale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedJob {
    pub job: String,
    pub conversation: ConversationId,
    pub device: DeviceId,
    pub command: Option<CommandId>,
    pub dispatch: JobDispatch,
}

fn recorded(row: &Row<'_>) -> Result<RecordedJob, StorageError> {
    Ok(RecordedJob {
        job: row.get("job_id")?,
        conversation: decode("running_jobs", "conversation_id", ConversationId::try_from(row.get::<_, String>("conversation_id")?))?,
        device: decode("running_jobs", "device_id", DeviceId::try_from(row.get::<_, String>("device_id")?))?,
        command: row.get::<_, Option<String>>("command_id")?
            .map(|id| decode("running_jobs", "command_id", CommandId::try_from(id))).transpose()?,
        dispatch: json("running_jobs", "dispatch", &row.get::<_, String>("dispatch")?)?,
    })
}

/// Read with the path. A watch from an older assignment must not make
/// the checkpoint of the current one look busy.
#[derive(Default)]
pub struct CommandEvidence {
    previous: HashSet<String>,
    pub busy: bool,
    pub recorded: HashSet<String>,
    pub finished: HashSet<CommandId>,
}

impl CommandEvidence {
    pub(crate) fn belongs(&self, command: &CommandId) -> bool {
        !self.previous.contains(command.as_str())
    }
}

pub fn command_evidence(
    db: &Connection, scope: Option<&CommandScope>, indexed: &[CommandId],
) -> Result<CommandEvidence, StorageError> {
    let mut busy = false;
    let mut recorded = HashSet::new();
    let mut previous: HashSet<_> = scope.into_iter().flat_map(CommandScope::previous)
        .map(ToString::to_string).collect();
    let mut query = db.prepare_cached("SELECT job_id, service, command_id, started_at FROM running_commands")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let job: String = row.get(0)?;
        let started = decode("running_commands", "started_at", Timestamp::from_millisecond(row.get(3)?))?;
        if scope.is_some_and(|scope| !scope.includes(&job, started)) {
            previous.insert(row.get::<_, String>(2)?);
        } else {
            recorded.insert(job);
            busy |= !row.get::<_, bool>(1)?;
        }
    }
    let mut finished = HashSet::new();
    let mut output = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM command_outputs WHERE command_id = ?1)")?;
    for id in indexed {
        if output.query_row([id.as_str()], |row| row.get::<_, bool>(0))? {
            finished.insert(id.clone());
        }
    }
    Ok(CommandEvidence { previous, busy, recorded, finished })
}

impl ControlService {
    /// Read the index before the commands. A keeper writes in that order
    /// on start, and removes the command before the index entry on exit.
    pub async fn round_jobs(
        &self, id: RoundId, since: Timestamp,
    ) -> Result<(CommandScope, Vec<RecordedJob>), StorageError> {
        self.call(move |db, _| {
            let mut query = db.prepare_cached(
                "SELECT *, round IS ?2 AS belongs FROM running_jobs WHERE conversation_id = ?1")?;
            let mut rows = query.query(params![id.conversation.as_str(), integer(id.round)])?;
            let mut scope = CommandScope { since, jobs: Default::default() };
            let mut current = Vec::new();
            while let Some(row) = rows.next()? {
                let belongs = row.get("belongs")?;
                let job = recorded(row)?;
                scope.jobs.insert(job.job.clone(), (belongs, job.command.clone()));
                if belongs { current.push(job); }
            }
            Ok((scope, current))
        }).await
    }

    /// Register once, before creating the command. A retry must never
    /// put a sent job back in the waiting state or change its assignment.
    pub async fn record_running_job(
        &self, job: String, command: CommandId, device: DeviceId,
        conversation: ConversationId, dispatch: JobDispatch, shell_turn: Option<TurnId>,
    ) -> Result<(), StorageError> {
        self.call(move |db, _| {
            db.execute(
                "INSERT INTO running_jobs (job_id, device_id, conversation_id, dispatch, round, command_id, reply_generation, shell_turn)
                 SELECT ?1, ?2, ?3, ?4, CASE WHEN sc.started_at IS NOT NULL AND sc.ended_at IS NULL THEN cr.round END,
                        ?5, cr.reply_generation, ?6 FROM conversation_roles cr
                   LEFT JOIN subagent_conversations sc ON sc.conversation_id = cr.conversation_id
                  WHERE cr.conversation_id = ?3",
                params![job, device.as_str(), conversation.as_str(), to_json(&dispatch), command.as_str(), shell_turn.as_ref().map(TurnId::as_str)],
            )?;
            Ok(())
        }).await
    }

    /// Only the job's own command can recover its permission to start.
    pub async fn job_dispatch(
        &self, job: String, command: CommandId, device: DeviceId, conversation: ConversationId,
    ) -> Result<Option<JobDispatch>, StorageError> {
        self.call(move |db, _| {
            let dispatch = db.query_row(
                "SELECT dispatch FROM running_jobs WHERE job_id = ?1 AND device_id = ?2
                 AND conversation_id = ?3 AND (command_id = ?4 OR command_id IS NULL)",
                params![job, device.as_str(), conversation.as_str(), command.as_str()],
                |row| row.get::<_, String>(0),
            ).optional()?;
            dispatch.map(|text| json("running_jobs", "dispatch", &text)).transpose()
        }).await
    }

    /// A positive answer is the only permission to send a start.
    pub async fn dispatch_job(&self, job: String) -> Result<bool, StorageError> {
        self.call(move |db, _| {
            Ok(db.execute(
                "UPDATE running_jobs SET dispatch = ?2 WHERE job_id = ?1
                 AND json_extract(dispatch, '$.kind') = 'waiting'",
                params![job, to_json(&JobDispatch::Sent)],
            )? == 1)
        }).await
    }

    /// Stop competes with dispatch in the same database. Only a job
    /// whose permission was consumed can need a signal on the device.
    pub async fn stop_job(&self, job: String) -> Result<(), StorageError> {
        self.call(move |db, _| {
            db.execute(
                "UPDATE running_jobs SET dispatch = CASE json_extract(dispatch, '$.kind')
                   WHEN 'waiting' THEN ?2 WHEN 'sent' THEN ?3 END
                 WHERE job_id = ?1 AND json_extract(dispatch, '$.kind') IN ('waiting', 'sent')",
                params![job, to_json(&JobDispatch::Cancelled), to_json(&JobDispatch::Stopping)],
            )?;
            Ok(())
        }).await
    }

    /// Forgets the job `job`, whose command ended.
    pub async fn end_running_job(&self, job: String) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute("DELETE FROM running_jobs WHERE job_id = ?1", [job])?;
            Ok(())
        })
        .await
    }

    /// The Clouds whose jobs are recorded running, each with its owner.
    pub async fn clouds_with_running_jobs(&self) -> Result<Vec<(DeviceId, UserId)>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare_cached(
                "SELECT DISTINCT devices.id, devices.user_id FROM running_jobs
                 JOIN devices ON devices.id = running_jobs.device_id
                 WHERE devices.kind = 'managed'",
            )?;
            let mut rows = statement.query([])?;
            let mut clouds = Vec::new();
            while let Some(row) = rows.next()? {
                let device = decode("devices", "id", DeviceId::try_from(row.get::<_, String>(0)?))?;
                let user = decode("devices", "user_id", UserId::try_from(row.get::<_, String>(1)?))?;
                clouds.push((device, user));
            }
            Ok(clouds)
        })
        .await
    }

    /// The jobs on `device`, including those waiting to start.
    pub async fn running_jobs(
        &self,
        device: DeviceId,
    ) -> Result<Vec<RecordedJob>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare_cached(
                "SELECT * FROM running_jobs WHERE device_id = ?1",
            )?;
            let mut rows = statement.query([device.as_str()])?;
            let mut jobs = Vec::new();
            while let Some(row) = rows.next()? {
                jobs.push(recorded(row)?);
            }
            Ok(jobs)
        })
        .await
    }
}
