//! The user's publications: files at an address on Jush's own host that stays
//! while the files behind it change.
//!
//! The address, `/p/<name>-<key>/<path>`, is the only key to them, as a
//! share's link is to the share. `crates/backend-http/src/publications.rs`
//! serves it. An agent publishes and restores (`publication_commands.rs`); the
//! user restores too, makes the key anew and deletes, in Settings › Published.
//!
//! A version another replaced is kept for [`KEPT_FOR_MS`], since a schedule may
//! publish every few minutes for years. It goes as the next one is published
//! or the user's blobs are collected, which removes the files only it had.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jush_backend_database::StorageError;
use jush_backend_database::publications::{
    NewVersion, PublicationRecord, PublicationVersion, Published, PublishedFile,
};
use jush_backend_page_sync::Part;
use jush_shared_types::Timestamp;
use jush_web_api_protocol::ids::{ConversationId, PublicationId, PublicationKey};
use jush_web_api_protocol::publications::{PublicationDto, PublicationVersionDto};
use rand::TryRngCore as _;
use rand::rngs::OsRng;

use super::Shard;
use crate::services::Services;

/// How long a version stays once another replaced it, 30 days in
/// milliseconds: long enough to bring back what was there last week, and an
/// end to what a schedule piles up.
const KEPT_FOR_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// The file a directory's address leads to.
pub const INDEX: &str = "index.html";

/// Why a change of a publication was refused.
#[derive(Debug, thiserror::Error)]
pub enum PublicationError {
    #[error("No such publication")]
    NotFound,
    #[error("It has no version {0}")]
    NoVersion(u32),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// A new publication's key, or a reset one's: 128 random bits from the
/// operating system's generator, in URL-safe base64.
fn new_key() -> PublicationKey {
    let mut bits = [0_u8; 16];
    OsRng
        .try_fill_bytes(&mut bits)
        .expect("the operating system's random generator works");
    PublicationKey::try_from(URL_SAFE_NO_PAD.encode(bits)).expect("16 bytes encode to a nonempty key")
}

/// The characters of a key in an address.
pub const KEY_CHARS: usize = 22;

/// The path a publication's address leads to without one: its `index.html`,
/// or its only file. None for any other, which lists nothing.
pub fn entry(files: &[PublishedFile]) -> Option<&str> {
    match files {
        [only] => Some(&only.path),
        files => files.iter().map(|file| file.path.as_str()).find(|path| *path == INDEX),
    }
}

/// The address of `publication`: its one file's, or its directory's.
pub fn address(services: &Services, publication: &PublicationRecord) -> String {
    let mut url = services
        .public_url
        .get()
        .expect("the backend listens before it publishes")
        .url()
        .clone();
    let directory = format!("{}-{}", publication.name, publication.key);
    let last = match publication.current.files.as_slice() {
        [only] if only.path != INDEX => only.path.as_str(),
        _ => "",
    };
    if let Ok(mut path) = url.path_segments_mut() {
        path.pop_if_empty().extend(["p", &directory]).extend(last.split('/'));
    }
    url.into()
}

pub(crate) fn version_dto(version: &PublicationVersion) -> PublicationVersionDto {
    PublicationVersionDto {
        number: version.number,
        published_at: version.published_at,
        conversation: version.conversation.clone(),
        restores: version.restores,
        files: u32::try_from(version.files.len()).unwrap_or(u32::MAX),
        size: version.files.iter().map(|file| file.size).sum(),
    }
}

impl Shard {
    fn publication_dto(&self, publication: &PublicationRecord) -> PublicationDto {
        PublicationDto {
            id: publication.id.clone(),
            name: publication.name.clone(),
            url: address(self.services(), publication),
            current: version_dto(&publication.current),
        }
    }

    /// The user's publications, by name.
    pub async fn publication_list(&self) -> Result<Vec<PublicationDto>, StorageError> {
        let found = self.services().control.publications(self.user().clone()).await?;
        Ok(found.iter().map(|publication| self.publication_dto(publication)).collect())
    }

    /// The versions of publication `id`, newest first.
    pub async fn publication_versions(&self, id: PublicationId) -> Result<Vec<PublicationVersionDto>, PublicationError> {
        let versions = self.services().control.publication_versions(self.user().clone(), id).await?;
        if versions.is_empty() {
            return Err(PublicationError::NotFound);
        }
        Ok(versions.iter().map(version_dto).collect())
    }

    /// Publishes `files` as `name`, by the agent of `conversation` or the
    /// user, and tells the user's pages.
    pub(crate) async fn publish(
        &self,
        name: String,
        files: Vec<PublishedFile>,
        conversation: ConversationId,
    ) -> Result<Published, StorageError> {
        let now = self.services().clock.now();
        let fresh = (
            PublicationId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is a nonempty id"),
            new_key(),
        );
        let version = NewVersion { published_at: now, conversation: Some(conversation), files };
        let control = &self.services().control;
        let published = control.publish(self.user().clone(), name, fresh, version).await?;
        if matches!(published, Published::New { .. }) {
            self.version_published(now).await;
        }
        Ok(published)
    }

    /// Tells the user's pages of a new version, and removes the ones kept long
    /// enough. The version is there by now, so a removal that fails is left to
    /// the next one.
    async fn version_published(&self, now: Timestamp) {
        self.mark(Part::Publications);
        match self.drop_replaced_publications(now).await {
            Ok(0) => {}
            Ok(_) => self.collect_blobs(),
            Err(error) => {
                tracing::warn!(event = "publications.drop_failed", user = %self.user(), %error, "the replaced versions stay until the next one is published");
            }
        }
    }

    /// Removes the versions replaced more than [`KEPT_FOR_MS`] before `now`, and
    /// answers how many went.
    pub(crate) async fn drop_replaced_publications(&self, now: Timestamp) -> Result<usize, StorageError> {
        let Ok(cutoff) = Timestamp::from_millisecond(now.as_millisecond() - KEPT_FOR_MS) else {
            return Ok(0);
        };
        self.services().control.remove_replaced_versions(self.user().clone(), cutoff).await
    }

    /// Publishes the files of version `number` of publication `id` again, as
    /// its next version, by the agent of `conversation` or the user.
    pub(crate) async fn restore_version(
        &self,
        id: PublicationId,
        number: u32,
        conversation: Option<ConversationId>,
    ) -> Result<Published, PublicationError> {
        let now = self.services().clock.now();
        let control = &self.services().control;
        let restored = control.restore_version(self.user().clone(), id, number, now, conversation).await?;
        let restored = restored.ok_or(PublicationError::NoVersion(number))?;
        self.version_published(now).await;
        Ok(restored)
    }

    async fn publication_of(&self, id: &PublicationId) -> Result<PublicationRecord, PublicationError> {
        let found = self.services().control.publications(self.user().clone()).await?;
        found.into_iter().find(|publication| publication.id == *id).ok_or(PublicationError::NotFound)
    }

    /// Restores version `number` of publication `id` for the user.
    pub async fn restore_publication(&self, id: PublicationId, number: u32) -> Result<PublicationDto, PublicationError> {
        let (Published::New { publication, .. } | Published::Unchanged(publication)) =
            self.restore_version(id, number, None).await?;
        Ok(self.publication_dto(&publication))
    }

    /// Gives publication `id` a new address; its old one leads nowhere.
    pub async fn reset_publication(&self, id: PublicationId) -> Result<PublicationDto, PublicationError> {
        let control = &self.services().control;
        if !control.reset_publication_key(self.user().clone(), id.clone(), new_key()).await? {
            return Err(PublicationError::NotFound);
        }
        self.mark(Part::Publications);
        Ok(self.publication_dto(&self.publication_of(&id).await?))
    }

    /// Deletes publication `id` with its versions.
    pub async fn remove_publication(&self, id: PublicationId) -> Result<(), PublicationError> {
        if !self.services().control.remove_publication(self.user().clone(), id).await? {
            return Err(PublicationError::NotFound);
        }
        self.mark(Part::Publications);
        self.collect_blobs();
        Ok(())
    }
}
