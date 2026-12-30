//! The users' subagent settings
//! (`crates/agent-server/src/server/tree/profiles.rs`).
//!
//! The module stores:
//!
//! - each user's Subagents switch and limits, a user with no row having subagents
//!   on at the default limits;
//! - each user's subagent profiles.
//!
//! A write takes values its caller checked; a profile's name is unique among its
//! user's, which the write that sets it checks in its own transaction.

use std::num::NonZeroU32;

use jush_web_api_protocol::conversations::ModelSettings;
use jush_web_api_protocol::ids::{ProfileId, UserId};
use jush_web_api_protocol::subagents::{
    NewProfile, SubagentLimit, SubagentProfile, SubagentSettings, SubagentsPatch,
};
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::StorageError;
use super::columns::{decode, json, to_json};
use super::control::ControlService;

const TABLE: &str = "subagent_profiles";

/// Maximum subagents of a user who never set it
/// (`crates/agent-server/src/server/tree/profiles.rs`); the control schema's
/// migration gives it to a limit stored as Unlimited before the number was
/// kept.
///
/// The default of a setting the user changes, not a fixed limit.
pub(crate) const DEFAULT_MAX_LIVE: NonZeroU32 = NonZeroU32::new(10).expect("10 is not zero");
/// Maximum depth of a user who never set it; the migration gives it as
/// Maximum subagents' default. A setting's default, not a fixed limit.
pub(crate) const DEFAULT_MAX_DEPTH: NonZeroU32 = NonZeroU32::MIN;

/// What changed in the transaction that saved the settings or a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentChange {
    Unchanged,
    Details,
    /// The user switched Subagents, or gained a first enabled profile or
    /// lost the last one while Subagents was on.
    Availability,
}

/// A user's switch and limits, as `user_subagents` holds them.
#[derive(PartialEq, Eq)]
struct Switches {
    enabled: bool,
    max_live: SubagentLimit,
    max_depth: SubagentLimit,
}

impl Default for Switches {
    /// A user with no row: subagents on, at the default limits.
    fn default() -> Self {
        Self {
            enabled: true,
            max_live: SubagentLimit {
                limit: DEFAULT_MAX_LIVE,
                unlimited: false,
            },
            max_depth: SubagentLimit {
                limit: DEFAULT_MAX_DEPTH,
                unlimited: false,
            },
        }
    }
}

const PROFILE_COLUMNS: &str =
    "id, name, description, model, context_limit, instructions, can_spawn, web_search, enabled";

/// Why a profile write was not made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProfileRefusal {
    #[error("No such subagent profile")]
    NotFound,
    #[error("Another of your subagent profiles has that name")]
    Exists,
}

pub(crate) fn settings_in(connection: &Connection, user: &UserId) -> Result<SubagentSettings, StorageError> {
    let switches = stored_switches(connection, user)?.unwrap_or_default();
    let mut statement = connection.prepare_cached(&format!(
        "SELECT {PROFILE_COLUMNS} FROM subagent_profiles WHERE user_id = ?1 ORDER BY name"
    ))?;
    let mut rows = statement.query([user.as_str()])?;
    let mut profiles = Vec::new();
    while let Some(row) = rows.next()? {
        profiles.push(profile_row(row)?);
    }
    Ok(SubagentSettings {
        enabled: switches.enabled,
        max_live: switches.max_live,
        max_depth: switches.max_depth,
        profiles,
    })
}

impl ControlService {
    /// `user`'s subagent settings: the switch, the limits, and the profiles
    /// in name order.
    pub async fn subagent_settings(&self, user: UserId) -> Result<SubagentSettings, StorageError> {
        self.call(move |connection, _| {
            settings_in(connection, &user)
        })
        .await
    }

    /// Sets what `patch` names of `user`'s switch and limits, keeping the
    /// rest; the read and the write are one transaction.
    pub async fn set_subagents(
        &self, user: UserId, patch: SubagentsPatch,
    ) -> Result<SubagentChange, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            let stored = stored_switches(&transaction, &user)?.unwrap_or_default();
            let switches = Switches {
                enabled: patch.enabled.unwrap_or(stored.enabled),
                max_live: patch.max_live.unwrap_or(stored.max_live),
                max_depth: patch.max_depth.unwrap_or(stored.max_depth),
            };
            if switches == stored {
                return Ok(SubagentChange::Unchanged);
            }
            transaction.execute(
                "INSERT INTO user_subagents
                   (user_id, enabled, max_live, max_live_unlimited, max_depth, max_depth_unlimited)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (user_id) DO UPDATE SET enabled = excluded.enabled,
                   max_live = excluded.max_live, max_live_unlimited = excluded.max_live_unlimited,
                   max_depth = excluded.max_depth, max_depth_unlimited = excluded.max_depth_unlimited",
                params![
                    user.as_str(),
                    switches.enabled,
                    switches.max_live.limit.get(),
                    switches.max_live.unlimited,
                    switches.max_depth.limit.get(),
                    switches.max_depth.unlimited,
                ],
            )?;
            transaction.commit()?;
            Ok(if switches.enabled != stored.enabled {
                SubagentChange::Availability
            } else {
                SubagentChange::Details
            })
        })
        .await
    }

    /// Creates `profile` for `user`, enabled or not, and answers it as
    /// stored.
    pub async fn create_profile(
        &self,
        user: UserId,
        profile: NewProfile,
        enabled: bool,
    ) -> Result<Result<(SubagentProfile, SubagentChange), ProfileRefusal>, StorageError> {
        let id = ProfileId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is not empty");
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            if name_taken(&transaction, &user, &profile.name, None)? {
                return Ok(Err(ProfileRefusal::Exists));
            }
            let created = SubagentProfile {
                id,
                name: profile.name,
                description: profile.description,
                model: profile.model,
                context_limit: profile.context_limit,
                instructions: profile.instructions,
                can_spawn: profile.can_spawn,
                web_search: profile.web_search,
                enabled,
            };
            transaction.execute(
                "INSERT INTO subagent_profiles
                   (id, user_id, name, description, model, context_limit, instructions, can_spawn, web_search, enabled)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    created.id.as_str(),
                    user.as_str(),
                    created.name,
                    created.description,
                    created.model.as_ref().map(to_json),
                    created.context_limit,
                    created.instructions,
                    created.can_spawn,
                    created.web_search,
                    created.enabled,
                ],
            )?;
            let change = profile_change(&transaction, &user, &created.id, enabled)?;
            transaction.commit()?;
            Ok(Ok((created, change)))
        })
        .await
    }

    /// Changes `user`'s profile `id` with `change`, which takes the stored
    /// profile and answers it changed, and answers it as stored. The read,
    /// the change, the name's check and the write are one transaction.
    pub async fn patch_profile(
        &self,
        user: UserId,
        id: ProfileId,
        change: impl FnOnce(SubagentProfile) -> SubagentProfile + Send + 'static,
    ) -> Result<Result<(SubagentProfile, SubagentChange), ProfileRefusal>, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            let Some(stored) = stored_profile(&transaction, &user, &id)? else {
                return Ok(Err(ProfileRefusal::NotFound));
            };
            let changed = change(stored.clone());
            if changed == stored {
                return Ok(Ok((stored, SubagentChange::Unchanged)));
            }
            if changed.name != stored.name && name_taken(&transaction, &user, &changed.name, Some(&id))? {
                return Ok(Err(ProfileRefusal::Exists));
            }
            transaction.execute(
                "UPDATE subagent_profiles
                 SET name = ?3, description = ?4, model = ?5, instructions = ?6, can_spawn = ?7,
                     web_search = ?8, enabled = ?9, context_limit = ?10
                 WHERE user_id = ?1 AND id = ?2",
                params![
                    user.as_str(),
                    id.as_str(),
                    changed.name,
                    changed.description,
                    changed.model.as_ref().map(to_json),
                    changed.instructions,
                    changed.can_spawn,
                    changed.web_search,
                    changed.enabled,
                    changed.context_limit,
                ],
            )?;
            let effect = profile_change(&transaction, &user, &id, stored.enabled != changed.enabled)?;
            transaction.commit()?;
            Ok(Ok((changed, effect)))
        })
        .await
    }

    /// Deletes `user`'s profile `id`, if the user has it.
    pub async fn delete_profile(
        &self, user: UserId, id: ProfileId,
    ) -> Result<Result<SubagentChange, ProfileRefusal>, StorageError> {
        self.call(move |connection, _| {
            let transaction = connection.transaction()?;
            let enabled = transaction.query_row(
                "DELETE FROM subagent_profiles WHERE user_id = ?1 AND id = ?2 RETURNING enabled",
                params![user.as_str(), id.as_str()],
                |row| row.get(0),
            ).optional()?;
            let Some(enabled) = enabled else { return Ok(Err(ProfileRefusal::NotFound)) };
            let effect = profile_change(&transaction, &user, &id, enabled)?;
            transaction.commit()?;
            Ok(Ok(effect))
        })
        .await
    }
}

/// Only the first enabled profile and the last one to go can change whether
/// a workflow offers any user profile.
fn profile_change(
    connection: &Connection, user: &UserId, id: &ProfileId, enabled_changed: bool,
) -> Result<SubagentChange, StorageError> {
    if enabled_changed
        && connection.query_row(
            "SELECT NOT EXISTS (SELECT 1 FROM subagent_profiles WHERE user_id = ?1 AND id <> ?2 AND enabled)",
            params![user.as_str(), id.as_str()],
            |row| row.get::<_, bool>(0),
        )?
        && stored_switches(connection, user)?.unwrap_or_default().enabled
    {
        Ok(SubagentChange::Availability)
    } else {
        Ok(SubagentChange::Details)
    }
}

/// `user`'s switch and limits, when the user has a row.
fn stored_switches(connection: &Connection, user: &UserId) -> Result<Option<Switches>, StorageError> {
    let row = connection
        .query_row(
            "SELECT enabled, max_live, max_live_unlimited, max_depth, max_depth_unlimited
             FROM user_subagents WHERE user_id = ?1",
            [user.as_str()],
            |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?), (row.get(3)?, row.get(4)?))),
        )
        .optional()?;
    row.map(|(enabled, max_live, max_depth): (bool, (i64, bool), (i64, bool))| {
        Ok(Switches {
            enabled,
            max_live: limit("max_live", max_live)?,
            max_depth: limit("max_depth", max_depth)?,
        })
    })
    .transpose()
}

/// A stored limit: its whole number from 1, and whether it is lifted.
fn limit(column: &'static str, (value, unlimited): (i64, bool)) -> Result<SubagentLimit, StorageError> {
    let parsed = u32::try_from(value)
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or_else(|| format!("{value} is not a whole number from 1"));
    Ok(SubagentLimit {
        limit: decode("user_subagents", column, parsed)?,
        unlimited,
    })
}

/// `user`'s profile `id`, as stored.
fn stored_profile(
    connection: &Connection,
    user: &UserId,
    id: &ProfileId,
) -> Result<Option<SubagentProfile>, StorageError> {
    let mut statement = connection.prepare_cached(&format!(
        "SELECT {PROFILE_COLUMNS} FROM subagent_profiles WHERE user_id = ?1 AND id = ?2"
    ))?;
    let mut rows = statement.query(params![user.as_str(), id.as_str()])?;
    rows.next()?.map(profile_row).transpose()
}

/// Whether another of `user`'s profiles than `except` has `name`.
fn name_taken(
    connection: &Connection,
    user: &UserId,
    name: &str,
    except: Option<&ProfileId>,
) -> Result<bool, StorageError> {
    let taken = connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM subagent_profiles
                        WHERE user_id = ?1 AND name = ?2 AND id IS NOT ?3)",
        params![user.as_str(), name, except.map(ProfileId::as_str)],
        |row| row.get(0),
    )?;
    Ok(taken)
}

/// A `subagent_profiles` row, read from its columns in `PROFILE_COLUMNS`.
fn profile_row(row: &Row<'_>) -> Result<SubagentProfile, StorageError> {
    let model: Option<String> = row.get("model")?;
    Ok(SubagentProfile {
        id: decode(TABLE, "id", ProfileId::try_from(row.get::<_, String>("id")?))?,
        name: row.get("name")?,
        description: row.get("description")?,
        model: model
            .map(|text| json::<ModelSettings>(TABLE, "model", &text))
            .transpose()?,
        context_limit: row
            .get::<_, Option<i64>>("context_limit")?
            .map(|tokens| decode(TABLE, "context_limit", u32::try_from(tokens)))
            .transpose()?,
        instructions: row.get("instructions")?,
        can_spawn: row.get("can_spawn")?,
        web_search: row.get("web_search")?,
        enabled: row.get("enabled")?,
    })
}
