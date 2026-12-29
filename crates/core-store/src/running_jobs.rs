//! The core indexes jobs by device before registering the command in its
//! conversation. Only the index can grant permission to send a start. A
//! result stays discoverable here until its session saves the handoff.

use jush_device_interface::JobDispatch;
use jush_shared_types::CommandId;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use rusqlite::{OptionalExtension, Row, params};

use super::StorageError;
use super::columns::{decode, json, to_json};
use super::store::CoreStore;

/// A job recorded on a device. Older entries do not
/// name the command whose saved output proves the entry stale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedJob {
    pub job: String,
    pub conversation: ConversationId,
    pub device: DeviceId,
    pub command: Option<CommandId>,
    pub dispatch: JobDispatch,
}

pub fn recorded(row: &Row<'_>) -> Result<RecordedJob, StorageError> {
    Ok(RecordedJob {
        job: row.get("job_id")?,
        conversation: decode("running_jobs", "conversation_id", ConversationId::try_from(row.get::<_, String>("conversation_id")?))?,
        device: decode("running_jobs", "device_id", DeviceId::try_from(row.get::<_, String>("device_id")?))?,
        command: row.get::<_, Option<String>>("command_id")?
            .map(|id| decode("running_jobs", "command_id", CommandId::try_from(id))).transpose()?,
        dispatch: json("running_jobs", "dispatch", &row.get::<_, String>("dispatch")?)?,
    })
}

impl CoreStore {
    /// Register once, before creating the command. A retry must never
    /// put a sent job back in the waiting state or change its assignment.
    pub async fn record_running_job(
        &self, job: String, command: CommandId, device: DeviceId,
        conversation: ConversationId, dispatch: JobDispatch,
    ) -> Result<(), StorageError> {
        self.call(move |db, _| {
            db.execute(
                "INSERT INTO running_jobs (job_id, device_id, conversation_id, dispatch, command_id)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![job, device.as_str(), conversation.as_str(), to_json(&dispatch), command.as_str()],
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

    /// The devices whose jobs are recorded running.
    pub async fn devices_with_running_jobs(&self) -> Result<Vec<DeviceId>, StorageError> {
        self.call(move |connection, _| {
            let mut statement = connection.prepare_cached(
                "SELECT DISTINCT device_id FROM running_jobs",
            )?;
            let mut rows = statement.query([])?;
            let mut devices = Vec::new();
            while let Some(row) = rows.next()? {
                devices.push(decode("running_jobs", "device_id", DeviceId::try_from(row.get::<_, String>(0)?))?);
            }
            Ok(devices)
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
