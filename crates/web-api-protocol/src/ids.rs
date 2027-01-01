//! Identifiers of the records the web app names.

pub use jush_shared_types::{ConversationId, NotUuid, ProjectId};
use jush_shared_types::{UUID_PATTERN, uuid};

jush_shared_types::id!(
    /// A user account's id, which the backend assigns: like every identity, a
    /// nonempty string compared exactly.
    UserId
);

jush_shared_types::id!(
    /// A provider entry's id, which the backend assigns.
    ProviderId
);

jush_shared_types::id!(
    /// A subscription account's id within its entry, such as
    /// `cred-3f2a9c01d4e5b6a7`.
    CredentialId
);

jush_shared_types::id!(
    /// One of a user's credentials, which the backend assigns and its
    /// name can change under.
    UserCredentialId
);

jush_shared_types::id!(
    /// One of a user's port forwards (`crates/backend-user-shard/src/shard/port_forwards.rs`), which the
    /// backend assigns and its name can change under.
    PortForwardId
);

jush_shared_types::id!(
    /// A device login in progress, which the backend names when it starts.
    LoginId
);

jush_shared_types::id!(
    /// A proxy subscription accounts' machines may connect through, which the
    /// backend assigns and its name can change under.
    ProxyId
);

/// A device's id, declared where the socket's frames can name it too.
pub use jush_shared_types::DeviceId;

jush_shared_types::id!(
    /// A workspace's id, which the backend assigns.
    WorkspaceId
);

jush_shared_types::id!(
    /// A subagent profile's id, which the backend assigns and the profile's
    /// name can change under.
    ProfileId
);

jush_shared_types::id!(
    /// A share's token: 128 random bits in URL-safe base64, the only key to the
    /// share.
    ShareToken
);

jush_shared_types::id!(
    /// A publication's id, which the backend assigns and its address never
    /// shows.
    PublicationId
);

jush_shared_types::id!(
    /// The key in a publication's address: 128 random bits in URL-safe
    /// base64, the only key to its files.
    PublicationKey
);

jush_shared_types::id!(
    /// An upload's id, which the backend assigns and a frame names the
    /// upload by.
    AttachmentId
);

jush_shared_types::id!(
    /// A message saved for later's id, which the page chooses: a UUID. A save
    /// sent again with the same id and content is the same save.
    SavedMessageId,
    check = uuid,
    error = NotUuid,
    schema = { "type": "string", "pattern": UUID_PATTERN }
);

jush_shared_types::id!(
    /// A Cloud reset's id, which the page chooses: a UUID. A retry with the
    /// same id is the same reset (`crates/backend-cloud/src/reset.rs`).
    OperationId,
    check = uuid,
    error = NotUuid,
    schema = { "type": "string", "pattern": UUID_PATTERN }
);
