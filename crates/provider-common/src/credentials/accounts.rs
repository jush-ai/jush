//! The account operations of a subscription family
//! (`crates/backend-providers/src/vault/entries.rs`).
//!
//! They list, select and log in the accounts of the provider's entry; the vault
//! removes them. One implementation, [`Accounts`], serves every family over its
//! credential pool. A family supplies only what differs, its [`AccountKit`]:
//! how it logs in, and how an account names itself.

use std::future::Future;
use std::sync::Arc;

use jush_shared_types::{AccountInfo, Clock, DownloadProgress, LoginPending, LoginStage};
use futures_util::future::BoxFuture;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{
    Secret,
    credentials::{AccountMachineRef, AccountMeta, CredentialPool, PoolError, credential_id_for, find_by_identity},
};

pub trait SubscriptionAccounts: Send + Sync {
    fn capability(&self) -> AccountsCapability;

    /// The entry's accounts, ordered by id.
    fn list(&self) -> BoxFuture<'_, Result<Vec<AccountInfo>, AccountsError>>;

    /// The account the entry infers with, when one is selected.
    fn active(&self) -> BoxFuture<'_, Result<Option<String>, AccountsError>>;

    fn set_active<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), AccountsError>>;

    /// Runs the family's login and stores the account.
    ///
    /// The login reports what the user must do to `io.pending`, takes the codes
    /// the user pastes from `io.codes`, and once `io.stop` fires ends with
    /// [`LoginError::Stopped`] as soon as it has released what it holds.
    /// Dropping the future cancels it as well. A login that does not complete
    /// stores nothing.
    fn login<'a>(&'a self, io: LoginIo<'a>) -> BoxFuture<'a, Result<AccountInfo, LoginError>>;

    /// Deletes what the family keeps of the account `id` outside its record,
    /// before the vault removes the record.
    ///
    /// An example is Claude Code's directory of the account on its machine
    /// (`crates/provider-claude-code/src/account.rs`). Most families keep
    /// nothing.
    fn forget<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), AccountsError>>;
}

/// How a family adds an account.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AccountsCapability {
    /// The family's login at the vendor's page; none for a family whose
    /// provider cannot log in, such as one built without the machine its
    /// login runs on. A family that also takes a refresh token says so in
    /// its descriptor (`crates/provider-registry/src/families.rs`), and
    /// logs in with one only when it has this login too.
    pub login: Option<LoginKind>,
}

/// What the user does in a family's login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginKind {
    /// A device login: the user confirms a one-time code at the vendor's page
    /// on any device.
    Device,
    /// The user signs in at the vendor's page on any device and pastes the
    /// code the page shows back into Jush, which hands it to the login.
    PastedCode,
    /// The user pastes a refresh token another app of the vendor's holds,
    /// which Jush hands to the login as it hands a code.
    RefreshToken,
}

/// What a login works with: the way it signs in, where it reports what the
/// user must do, the codes the user pastes, and when to stop.
pub struct LoginIo<'a> {
    /// The way the user chose: the family's login, or
    /// [`LoginKind::RefreshToken`].
    pub kind: LoginKind,
    pub pending: &'a (dyn Fn(LoginPending) + Send + Sync),
    /// What the login waits for before it has anything to show, for a family
    /// whose login prepares in steps the user should see.
    ///
    /// An example is a Claude sign-in waiting for the Subscriptions machine
    /// (`crates/provider-claude-code/src/account.rs`). A login is `preparing`
    /// until it reports another stage, and `waiting_for_user` once it reports
    /// `pending`. A family whose login prepares in one step reports none.
    pub stage: &'a (dyn Fn(LoginStage) + Send + Sync),
    /// How far a download the login's stage waits for came, such as a
    /// Claude sign-in's CLI while it is `installing`.
    pub download: &'a (dyn Fn(DownloadProgress) + Send + Sync),
    /// The codes the user pastes, in order, or the refresh token; a login
    /// that takes none leaves them.
    pub codes: mpsc::UnboundedReceiver<Secret>,
    /// Fires when the login is cancelled or its time is up.
    pub stop: CancellationToken,
    /// Where a sign-in of a family whose CLI runs on the server's machines
    /// runs; other families leave it.
    pub place: LoginPlace,
}

/// Where a sign-in of a family whose CLI runs on the server's machines runs:
/// for the user who owns the entry, which a machine of the account's own
/// belongs to, and through a proxy or from the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginPlace {
    pub owner: String,
    /// The proxy's id; none from the server.
    pub proxy: Option<String>,
}

impl LoginIo<'_> {
    /// Runs `login` until it ends or the login is stopped, for a login that
    /// holds nothing that needs releasing, such as one that only polls the
    /// vendor.
    pub async fn until_stopped<T>(
        stop: &CancellationToken,
        login: impl Future<Output = Result<T, LoginError>>,
    ) -> Result<T, LoginError> {
        stop.run_until_cancelled(login)
            .await
            .unwrap_or(Err(LoginError::Stopped))
    }
}

/// Why an account operation failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AccountsError {
    #[error("no account {0}")]
    NotFound(String),
    /// The account store failed.
    #[error("{0}")]
    Store(String),
    /// What the family keeps of an account outside its record could not be
    /// reached, such as the machine its sign-in is on.
    #[error("{0}")]
    Unavailable(String),
}

impl From<PoolError> for AccountsError {
    fn from(error: PoolError) -> Self {
        match error {
            PoolError::NotFound(id) => Self::NotFound(id),
            PoolError::Store(message) => Self::Store(message),
        }
    }
}

/// Why a login ended without an account.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LoginError {
    /// The family has no login.
    #[error("this provider has no login")]
    Unsupported,
    /// The vendor does not offer the login, such as Codex answering 404.
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    Failed(String),
    /// The login was stopped, and has released what it held.
    #[error("the login was stopped")]
    Stopped,
}

/// How an account names itself: what the user knows it by, and what tells
/// it apart from the entry's other accounts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountLabel {
    pub label: String,
    pub detail: Option<String>,
    /// Derived from the account itself, so that logging in again with the
    /// same account replaces its record.
    pub identity_key: Option<String>,
}

/// An account a family made: its secret document and how it names itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAccount {
    /// The secret document, in the family's own format; none for a family
    /// whose sign-in is kept elsewhere, such as Claude Code's CLI.
    pub secret: Option<String>,
    pub label: AccountLabel,
    /// The machine of its own the account signed in on; none for one on the
    /// Subscriptions machine, and for one whose secret is this.
    pub machine: Option<AccountMachineRef>,
}

/// What a family adds to the account operations.
pub trait AccountKit: Send + Sync + 'static {
    fn capability(&self) -> AccountsCapability;

    /// Runs the family's login with `io`, by the rules of
    /// [`SubscriptionAccounts::login`]. `None` when the family has no login.
    fn login<'a>(
        &'a self,
        io: LoginIo<'a>,
    ) -> Option<BoxFuture<'a, Result<NewAccount, LoginError>>>;

    /// What [`SubscriptionAccounts::forget`] deletes; nothing by default.
    fn forget<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), AccountsError>> {
        let _ = id;
        Box::pin(std::future::ready(Ok(())))
    }
}

/// The account operations of one entry's pool, with a family's kit.
pub struct Accounts<K> {
    pool: Arc<dyn CredentialPool>,
    kit: K,
    clock: Arc<dyn Clock>,
}

impl<K: AccountKit> Accounts<K> {
    pub fn new(pool: Arc<dyn CredentialPool>, kit: K, clock: Arc<dyn Clock>) -> Self {
        Self { pool, kit, clock }
    }

    /// Stores the account a login made, which signed in the way `kind` says.
    ///
    /// An account with the same identity key is replaced, keeping its id. A new
    /// one gets an id derived from its identity, and the first account of an
    /// entry without an active one becomes its active account.
    async fn import(&self, account: NewAccount, kind: LoginKind) -> Result<AccountInfo, LoginError> {
        let stored = |error: PoolError| LoginError::Failed(AccountsError::from(error).to_string());
        let NewAccount { secret, label, machine } = account;
        let existing = match &label.identity_key {
            Some(key) => find_by_identity(&*self.pool, key).await.map_err(stored)?,
            None => None,
        };
        let id = match existing {
            Some(existing) => existing.id,
            None => credential_id_for(label.identity_key.as_deref(), &label.label),
        };
        let meta = AccountMeta {
            id: id.clone(),
            label: label.label,
            detail: label.detail,
            updated_at: self.clock.now(),
            source: match kind {
                LoginKind::PastedCode => "login:code",
                LoginKind::Device => "login:device",
                LoginKind::RefreshToken => "login:refresh_token",
            }
            .to_owned(),
            identity_key: label.identity_key,
            signed_out: false,
            machine,
        };
        let info = meta.info();
        self.pool.write(meta, secret).await.map_err(stored)?;
        if self.pool.active().await.map_err(stored)?.is_none() {
            self.pool.set_active(&id).await.map_err(stored)?;
        }
        Ok(info)
    }
}

impl<K: AccountKit> SubscriptionAccounts for Accounts<K> {
    fn capability(&self) -> AccountsCapability {
        self.kit.capability()
    }

    fn list(&self) -> BoxFuture<'_, Result<Vec<AccountInfo>, AccountsError>> {
        Box::pin(async {
            let accounts = self.pool.list().await?;
            Ok(accounts.iter().map(AccountMeta::info).collect())
        })
    }

    fn active(&self) -> BoxFuture<'_, Result<Option<String>, AccountsError>> {
        Box::pin(async { Ok(self.pool.active().await?) })
    }

    fn set_active<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), AccountsError>> {
        Box::pin(async move { Ok(self.pool.set_active(id).await?) })
    }

    fn login<'a>(&'a self, io: LoginIo<'a>) -> BoxFuture<'a, Result<AccountInfo, LoginError>> {
        Box::pin(async move {
            let kind = io.kind;
            let Some(login) = self.kit.login(io) else {
                return Err(LoginError::Unsupported);
            };
            let account = login.await?;
            self.import(account, kind).await
        })
    }

    fn forget<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), AccountsError>> {
        self.kit.forget(id)
    }
}
