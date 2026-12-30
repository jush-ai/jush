//! Versioned addresses cross the command and control database boundary.
//! The spelling of an ID is not its identity. Normalize only that portion;
//! a nonce or a revision must match byte for byte.

use std::fmt;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{ConversationId, ProjectId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentRoleKind { Conversation, Subagent, PoolWorker }

impl AgentRoleKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::Subagent => "subagent",
            Self::PoolWorker => "pool_worker",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentMoved {
    #[garde(skip)]
    pub conversation_id: ConversationId,
    #[garde(skip)]
    pub kind: AgentRoleKind,
    #[garde(skip)]
    pub move_ref: String,
    #[garde(skip)]
    pub changed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct MoveRef {
    pub id: ConversationId,
    pub lifetime: String,
    pub revision: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PoolRef {
    pub project: ProjectId,
    pub activation: String,
}

#[derive(Debug, Clone, Serialize)]
pub enum MoveTo {
    Independent,
    Parent { parent: Option<MoveRef>, profile: Option<String> },
    Pool { pool: PoolRef, profile: String },
}

fn nonce(text: &str) -> bool {
    // The database issues 16 random bytes as lowercase hex.
    text.len() == 32 && text.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl FromStr for MoveRef {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let bad = "copy moveRef from conversation list or agent list --all";
        let (id, stamp) = value.rsplit_once('@').ok_or(bad)?;
        let (lifetime, version) = stamp.strip_prefix('r').and_then(|s| s.split_once('.')).ok_or(bad)?;
        let revision: u64 = version.parse().map_err(|_| bad)?;
        if !nonce(lifetime) || revision == 0 || revision.to_string() != version { return Err(bad) }
        let id = ConversationId::try_from(id.to_ascii_lowercase()).map_err(|_| bad)?;
        Ok(Self { id, lifetime: lifetime.to_owned(), revision })
    }
}

impl fmt::Display for MoveRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@r{}.{}", self.id, self.lifetime, self.revision)
    }
}

impl FromStr for PoolRef {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let bad = "copy poolRef from conversation projects";
        let (id, stamp) = value.rsplit_once('@').ok_or(bad)?;
        let activation = stamp.strip_prefix('a').filter(|s| nonce(s)).ok_or(bad)?;
        if id.chars().any(char::is_whitespace) { return Err(bad) }
        let project = ProjectId::try_from(id.to_ascii_lowercase()).map_err(|_| bad)?;
        Ok(Self { project, activation: activation.to_owned() })
    }
}

impl fmt::Display for PoolRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@a{}", self.project, self.activation)
    }
}
