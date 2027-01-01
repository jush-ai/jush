//! The user's publications: files an agent published at an address that stays
//! (`crates/backend-user-shard/src/shard/publications.rs`), as Settings ›
//! Published shows and changes them.

use jush_shared_types::{MAX_SAFE_INTEGER, Nullable, Timestamp};
use garde::Validate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::{ConversationId, PublicationId};

/// A version of a publication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PublicationVersionDto {
    /// Its number, counted from 1.
    pub number: u32,
    pub published_at: Timestamp,
    /// The conversation whose agent published it; null for one the user
    /// restored.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<ConversationId>")]
    pub conversation: Option<ConversationId>,
    /// The version whose files it brought back; null for any other.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(with = "Nullable<u32>")]
    pub restores: Option<u32>,
    pub files: u32,
    /// Its files' bytes together.
    #[schemars(range(max = MAX_SAFE_INTEGER))]
    pub size: u64,
}

/// A publication with its version in use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PublicationDto {
    pub id: PublicationId,
    pub name: String,
    /// Its address: of its one file, or of its directory.
    pub url: String,
    pub current: PublicationVersionDto,
}

/// `GET /publications`: the user's publications, by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PublicationList {
    pub publications: Vec<PublicationDto>,
}

/// The answer of a change: the publication as it stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PublicationAnswer {
    pub publication: PublicationDto,
}

/// `GET /publications/:id/versions`: its versions, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PublicationVersions {
    pub versions: Vec<PublicationVersionDto>,
}

/// `POST /publications/:id/restore`: the version whose files to bring back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct PublicationRestore {
    #[garde(range(min = 1))]
    #[schemars(range(min = 1))]
    pub version: u32,
}
