//! The records of commands that run.
//!
//! - The conversation's `running_commands` row of each, written when its job
//!   starts, or as not yet sent while its start waits for its device, and deleted in
//!   the transaction that writes its `command_outputs` row.
//! - The control database's `running_jobs` index of their jobs by device, written
//!   before each job starts and deleted with its command's end.
//!
//! A backend that starts again reads them to take the commands up when their
//! runners connect (`crates/runner-client/src/device_jobs.rs`).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use jush_agent_store::CommandScope;
use jush_device_interface::{Seen, UnsentStart};
use jush_shared_types::{CommandEnd, CommandId, NodeId, Timestamp, TurnId};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, UserId};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::StorageError;
use super::columns::{decode, instant, integer, json, to_json};
use super::command_outputs::{self, CommandOutput};
use super::control::ControlService;
use super::delegation::RoundId;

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
    /// Whether its call started it as a service
    /// (`crates/agent-session/src/reports.rs`).
    pub service: bool,
    pub started: Timestamp,
    /// How far each node that looked at it has seen its output, which a
    /// look or a report moves.
    pub places: BTreeMap<NodeId, Seen>,
    /// What it starts once its device is back, while its start waits for it
    /// and was never sent (`crates/backend-device-access/src/access.rs`).
    pub unsent: Option<UnsentStart>,
}

const COLUMNS: &str =
    "command_id, node_id, device_id, job_id, tool_use_id, started_at, places, title, service, turn_id, unsent, script";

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

/// Records `running`. A command recorded already keeps its row, except
/// that one recorded as not yet sent becomes one recorded as `running`
/// says, sent once its job starts.
pub fn record(connection: &Connection, running: &RunningCommand) -> Result<(), StorageError> {
    connection
        .prepare_cached(&format!(
            "INSERT INTO running_commands ({COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT (command_id) DO UPDATE SET unsent = excluded.unsent"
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
            running.unsent.as_ref().map(to_json),
            running.script,
        ])?;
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

/// Records the command's end, `output`, in place of its record as running,
/// whose start it keeps, in one transaction; answers the job it ran as,
/// when it was recorded running.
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
        script: row.get(11)?,
        service: row.get(8)?,
        turn: row
            .get::<_, Option<String>>(9)?
            .map(|turn| decode(table, "turn_id", TurnId::try_from(turn)))
            .transpose()?,
        started: instant(row, table, "started_at")?,
        places: json::<StoredPlaces>(table, "places", &row.get::<_, String>(6)?)?.places(),
        unsent: row
            .get::<_, Option<String>>(10)?
            .map(|unsent| json::<UnsentStart>(table, "unsent", &unsent))
            .transpose()?,
    })
}

/// A job the control database records running on a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedJob {
    pub job: String,
    /// The conversation whose command it is.
    pub conversation: ConversationId,
    /// Whether its start was sent; one not sent waits for its device.
    pub sent: bool,
}

/// A job in this assignment that might have lost its command record.
pub struct IndexedJob {
    pub job: String,
    pub device: DeviceId,
    pub command: Option<CommandId>,
    pub sent: bool,
}

/// Read with the path. A watch from an older assignment must not make
/// the checkpoint of the current one look busy.
#[derive(Default)]
pub struct RoundCommands {
    previous: HashSet<String>,
    pub busy: bool,
    pub recorded: HashSet<String>,
    pub finished: HashSet<CommandId>,
}

impl RoundCommands {
    pub(crate) fn belongs(&self, command: &CommandId) -> bool {
        !self.previous.contains(command.as_str())
    }
}

pub fn round_commands(
    db: &Connection, scope: &CommandScope, indexed: &[CommandId],
) -> Result<RoundCommands, StorageError> {
    let mut busy = false;
    let mut recorded = HashSet::new();
    let mut previous = HashSet::new();
    let mut query = db.prepare_cached("SELECT job_id, service, command_id, started_at FROM running_commands")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let job: String = row.get(0)?;
        let started = decode("running_commands", "started_at", Timestamp::from_millisecond(row.get(3)?))?;
        if !scope.includes(&job, started) {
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
    Ok(RoundCommands { previous, busy, recorded, finished })
}

impl ControlService {
    /// Read the index before the commands. A keeper writes in that order
    /// on start, and removes the command before the index entry on exit.
    pub async fn round_jobs(
        &self, id: RoundId, since: Timestamp,
    ) -> Result<(CommandScope, Vec<IndexedJob>), StorageError> {
        self.call(move |db, _| {
            let mut query = db.prepare_cached(
                "SELECT job_id, device_id, command_id, sent, round IS ?2 FROM running_jobs WHERE conversation_id = ?1")?;
            let mut rows = query.query(params![id.conversation.as_str(), integer(id.round)])?;
            let mut scope = CommandScope { since, jobs: Default::default() };
            let mut current = Vec::new();
            while let Some(row) = rows.next()? {
                let job = row.get::<_, String>(0)?;
                let belongs = row.get(4)?;
                scope.jobs.insert(job.clone(), belongs);
                if belongs {
                    current.push(IndexedJob {
                        job,
                        device: decode("running_jobs", "device_id", DeviceId::try_from(row.get::<_, String>(1)?))?,
                        command: row.get::<_, Option<String>>(2)?
                            .map(|id| decode("running_jobs", "command_id", CommandId::try_from(id))).transpose()?,
                        sent: row.get(3)?,
                    });
                }
            }
            Ok((scope, current))
        }).await
    }

    /// Records that the job `job` of a command of `conversation` runs on
    /// `device`, before it starts, or, while it is not `sent`, that it waits
    /// to start there (`crates/backend-device-access/src/access.rs`).
    pub async fn record_running_job(
        &self,
        job: String,
        command: CommandId,
        device: DeviceId,
        conversation: ConversationId,
        sent: bool,
    ) -> Result<(), StorageError> {
        self.call(move |connection, _| {
            connection.execute(
                "INSERT INTO running_jobs (job_id, device_id, conversation_id, sent, round, command_id)
                 VALUES (?1, ?2, ?3, ?4, (SELECT round FROM subagent_conversations
                                          WHERE conversation_id = ?3 AND ended_at IS NULL), ?5)
                 ON CONFLICT (job_id) DO UPDATE SET sent = excluded.sent, command_id = excluded.command_id",
                params![job, device.as_str(), conversation.as_str(), sent, command.as_str()],
            )?;
            Ok(())
        })
        .await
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

    /// The jobs recorded running on `device`, each with its conversation
    /// and whether it was sent; one that was not waits to start there.
    pub async fn running_jobs(
        &self,
        device: DeviceId,
    ) -> Result<Vec<RecordedJob>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare_cached(
                "SELECT job_id, conversation_id, sent FROM running_jobs WHERE device_id = ?1",
            )?;
            let mut rows = statement.query([device.as_str()])?;
            let mut jobs = Vec::new();
            while let Some(row) = rows.next()? {
                let conversation = decode(
                    "running_jobs",
                    "conversation_id",
                    ConversationId::try_from(row.get::<_, String>(1)?),
                )?;
                jobs.push(RecordedJob {
                    job: row.get(0)?,
                    conversation,
                    sent: row.get(2)?,
                });
            }
            Ok(jobs)
        })
        .await
    }
}
