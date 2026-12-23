//! The server's parts of the product state and of a page's synchronization
//! channel, beside the core's (`crates/core-api/src/state.rs`): the user's
//! list of conversations with its projects and workspaces, the user's devices
//! and port forwards, the page's preferences, the signed-in user, the
//! passkeys, the sessions, the accounts, the Cloud and its isolation, the
//! machines of the user's subscription accounts, the server's updates, and
//! the installers' runner release.
//!
//! An account still to choose its password sees its account alone, until it
//! is chosen; an account made an administrator starts to see the accounts
//! and the server's updates.

use std::time::Instant;

use jush_backend_accounts::passkeys::{passkey_list, relying_party_id};
use jush_backend_cloud::user_core::CloudOfCore;
use jush_backend_database::accounts::TokenHash;
use jush_backend_runners::install::install_commands;
use jush_core::Core;
use jush_core_api::caller::CallerPage;
use jush_core_api::state::{StateError, is_core_part, millis, shared_state, timed};
use jush_core_store::StorageError;
use jush_core_sync::{Part, etag_of};
use jush_web_api_protocol::auth::{Role, UserDto};
use jush_web_api_protocol::ids::ConversationId;
use jush_web_api_protocol::port_forwards::PortForwardList;
use jush_web_api_protocol::proxies::{AccountMachineDto, Through};
use jush_web_api_protocol::sessions::SessionId;
use jush_web_api_protocol::state::{ProductState, SyncEvent};
use jush_web_api_protocol::users::Users;
use futures_util::future::LocalBoxFuture;

use crate::devices::listed_devices;
use crate::list::starting::starting_choices_by_place;
use crate::list::{ConversationList, listed_conversation, listed_conversations};
use crate::page_notifications::OpenPage;
use crate::page_preferences::page_preferences;
use crate::port_forwards::port_forwards;
use crate::server_starter::{ServerCore, ServerSide};

/// The product state `user`'s page reads, on the user's core: the core's,
/// with the server's parts.
pub async fn product_state(core: &Core, user: UserDto) -> Result<ProductState, StateError> {
    let services = core.server_services();
    // It names its version before the rest is read.
    let shared = shared_state(core).await?;
    let started = Instant::now();
    let (mut preferences_ms, mut list_ms, mut conversations_ms, mut cloud_ms, mut release_ms) = (0, 0, 0, 0, 0);
    let list = ConversationList::of(core).store();
    let preferences = timed(&mut preferences_ms, page_preferences(core.store(), list)).await?;
    let (workspaces, projects) = timed(&mut list_ms, async {
        Ok::<_, StorageError>((list.workspaces().await?, list.projects().await?))
    })
    .await?;
    let devices = listed_devices(core).await?;
    let conversations = timed(&mut conversations_ms, listed_conversations(core, None)).await?;
    let cloud = timed(&mut cloud_ms, core.cloud_core().cloud_status()).await?;
    let runner_release = match timed(&mut release_ms, services.runner_releases.current()).await {
        Ok(release) => release.map(|release| release.release),
        Err(error) => {
            // The installers and the runners' updates report the deployment's
            // broken record; the pages show the runners' releases as unknown
            // meanwhile.
            tracing::warn!(event = "runner_release.read_failed", %error, "the current runner release cannot be read");
            None
        }
    };
    tracing::info!(
        event = "state.server_parts_read",
        ms = millis(started),
        preferences_ms,
        list_ms,
        conversations_ms,
        conversations = conversations.len(),
        cloud_ms,
        runner_release_ms = release_ms,
        "the server's parts of the product state were read"
    );
    let public_url = services
        .public_url
        .get()
        .expect("the backend listens before it serves a request")
        .url();
    let server_upgrade = if user.role == Role::User { None } else { services.upgrades.snapshot() };
    Ok(ProductState {
        starting_choices: starting_choices_by_place(&preferences.web, &projects),
        shared,
        preferences,
        devices,
        workspaces: workspaces.into_iter().map(|workspace| workspace.dto()).collect(),
        projects: projects.into_iter().map(|project| project.dto()).collect(),
        conversations,
        user,
        public_url: public_url.as_str().to_owned(),
        install_commands: install_commands(public_url),
        runner_release,
        cloud,
        account_machines: account_machines(core),
        passkey_rp_id: relying_party_id(public_url).map(str::to_owned),
        web_build: services.web_build.clone(),
        mail: services.email.delivers(),
        server_upgrade,
    })
}

/// A page of a signed-in session, as its synchronization channel serves it
/// on the user's core.
pub struct SessionPage {
    /// The session's user as the page last learned it.
    user: UserDto,
    /// The session's token, which tells this session from the user's
    /// others in the sessions' list.
    token: TokenHash,
    /// What the page shows and when it was used, for the session's
    /// notifications.
    open: OpenPage,
}

impl SessionPage {
    /// The page of the session `session`, whose token is `token`, of `user`,
    /// on `core`.
    pub fn new(core: &Core, session: SessionId, token: TokenHash, user: UserDto) -> Self {
        Self {
            user,
            token,
            open: ServerSide::of(core).pages.page(session),
        }
    }
}

impl CallerPage for SessionPage {
    fn only(&self) -> Option<Part> {
        // An account still to choose its password sees the account alone,
        // until it is chosen, on this page or another.
        self.user.chooses_password.then_some(Part::User)
    }

    /// The core knows a conversation without its row in the list, which the
    /// page shows it by, a device without the server's row of it, the
    /// preferences without the web app's own, and of the port forwards those
    /// that run.
    fn reads(&self, part: &Part) -> bool {
        matches!(part, Part::Conversation(_) | Part::Devices | Part::Preferences | Part::PortForwards) || !is_core_part(part)
    }

    fn read<'a>(&'a self, core: &'a Core, part: &'a Part) -> LocalBoxFuture<'a, Result<Option<SyncEvent>, StateError>> {
        Box::pin(read_server_part(core, part, &self.user, &self.token))
    }

    fn sent(&mut self, event: &SyncEvent) -> Vec<Part> {
        let SyncEvent::User { user } = event else {
            return Vec::new();
        };
        // An account made an administrator starts to see the accounts and the
        // server's updates.
        let promoted = self.user.role == Role::User && user.role != Role::User;
        self.user = user.clone();
        if promoted { vec![Part::Users, Part::ServerUpgrade] } else { Vec::new() }
    }

    fn show(&self, conversation: Option<ConversationId>, front: bool) {
        self.open.show(conversation, front);
    }

    fn used(&self) {
        self.open.used();
    }
}

/// The machines of the user's accounts that have one of their own.
fn account_machines(core: &Core) -> Vec<AccountMachineDto> {
    let mut machines = core.server_services().cloud.machines_of(core.user());
    machines.sort_by(|one, other| one.device.cmp(&other.device));
    machines
        .into_iter()
        .map(|machine| AccountMachineDto {
            id: machine.device,
            through: machine.proxy.map_or(Through::Server, |id| Through::Proxy { id }),
        })
        .collect()
}

/// The server's part `part` as the message that carries it, read now for
/// `user`, the core's user, and the page of the session `reader`; none when
/// the page is sent nothing of it.
async fn read_server_part(
    core: &Core,
    part: &Part,
    user: &UserDto,
    reader: &TokenHash,
) -> Result<Option<SyncEvent>, StateError> {
    let services = core.server_services();
    let control = &services.control;
    let list = ConversationList::of(core).store();
    let event = match part {
        Part::Conversation(id) => match listed_conversation(core, id).await? {
            Some(conversation) => SyncEvent::ListedConversation {
                conversation: Box::new(conversation),
            },
            None => SyncEvent::ConversationDeleted { id: id.clone() },
        },
        Part::Devices => SyncEvent::ListedDevices {
            devices: listed_devices(core).await?,
        },
        Part::Preferences => SyncEvent::PagePreferences {
            preferences: page_preferences(core.store(), list).await?,
        },
        Part::PortForwards => {
            let list = PortForwardList { forwards: port_forwards(core).await? };
            SyncEvent::PortForwards {
                etag: etag_of(&list),
                port_forwards: list.forwards,
            }
        }
        Part::ConversationOrder => SyncEvent::ConversationOrder {
            ids: list.conversation_order().await?,
        },
        Part::Workspaces => SyncEvent::Workspaces {
            workspaces: list.workspaces().await?.into_iter().map(|workspace| workspace.dto()).collect(),
        },
        Part::Projects => SyncEvent::Projects {
            projects: list.projects().await?.into_iter().map(|project| project.dto()).collect(),
        },
        Part::StartingChoices => SyncEvent::StartingChoices {
            starting_choices: starting_choices_by_place(&list.preferences().await?, &list.projects().await?),
        },
        Part::User => {
            let Some(account) = control.account(core.user().clone()).await? else {
                return Ok(None);
            };
            SyncEvent::User { user: account.user }
        }
        Part::Passkeys => {
            let list = passkey_list(control, core.user()).await?;
            SyncEvent::Passkeys {
                etag: etag_of(&list),
                passkeys: list.passkeys,
                user_handle: list.user_handle,
            }
        }
        // The sessions' route sends no tag.
        Part::Sessions => SyncEvent::Sessions {
            sessions: services.sessions.list(core.user(), reader).await?.sessions,
            etag: String::new(),
        },
        Part::Users => {
            // A user's channel never carries the accounts.
            if user.role == Role::User {
                return Ok(None);
            }
            let list = Users {
                users: control.users().await?,
                cloud_storage_limits: jush_backend_cloud::isolation::storage_limits(control, &services.cloud).await?,
            };
            SyncEvent::Users {
                etag: etag_of(&list),
                users: list.users,
                cloud_storage_limits: list.cloud_storage_limits,
            }
        }
        Part::CloudIsolation => {
            // Only the master chooses the isolation.
            if user.role != Role::Master {
                return Ok(None);
            }
            SyncEvent::CloudIsolation {
                isolation: jush_backend_cloud::isolation::setting(control, &services.cloud).await?,
                etag: String::new(),
            }
        }
        Part::ServerUpgrade => {
            // A user's channel never carries the server's updates.
            if user.role == Role::User {
                return Ok(None);
            }
            let Some(upgrade) = services.upgrades.snapshot() else {
                return Ok(None);
            };
            SyncEvent::ServerUpgrade { upgrade }
        }
        Part::Update => SyncEvent::Update {
            state: services.upgrades.update_state(),
        },
        Part::Cloud => SyncEvent::Cloud {
            cloud: core.cloud_core().cloud_status().await.map_err(StorageError::from)?,
        },
        Part::AccountMachines => SyncEvent::AccountMachines {
            account_machines: account_machines(core),
        },
        // The core reads its own parts.
        _ => return Ok(None),
    };
    Ok(Some(event))
}
