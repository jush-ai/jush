//! The Rust types the web app receives or sends, which the emitter starts
//! from, the output each belongs to, and what the web app does with each. Every type they refer to is
//! emitted with them.

use jush_conversation_lane_protocol as frames;
use jush_live_view_protocol as live;
use jush_shared_types as core;
use jush_runner_protocol::direct;
use jush_web_api_protocol as api;
use schemars::{JsonSchema, Schema, SchemaGenerator};

/// What the web app does with a type, which decides whether its schema is a
/// tolerant or a strict object. Each end judges what it receives.
///
/// - The backend refuses unknown fields of a type it receives, also of one both
///   ends receive, because its check guards its state: model settings arrive in
///   a preferences patch and leave in every conversation list, and a model
///   selection travels in every block and is read back from the conversation
///   database.
/// - The web app's schema of every type it receives is tolerant, so a page left
///   open across a deploy that adds a field keeps working.
/// - A strict object is written only for a type the web app never receives,
///   such as a client frame, and generation refuses one whose Rust type accepts
///   unknown fields.
///
/// A tolerant schema may also accept more than the Rust type holds, since the
/// backend never sends the difference (a failure map's keys may be empty where
/// a block id cannot).
///
/// Where the web app sends a value, its schema refuses whatever the backend
/// refuses:
///
/// - A name the backend trims is trimmed before its length is checked.
/// - An endpoint must be an `http` or `https` URL.
/// - An email address passes only in the form the backend checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// The web app receives it, in a frame, a response or a table.
    Receives,
    /// Only the web app sends it; the backend or a native program receives
    /// it.
    Sends,
}

/// A type the emitter starts from.
pub struct Root {
    pub direction: Direction,
    /// Adds the type's schema, and those it refers to, to the generator and
    /// answers the reference to it.
    pub register: fn(&mut SchemaGenerator) -> Schema,
}

fn receives<T: JsonSchema>() -> Root {
    Root {
        direction: Direction::Receives,
        register: SchemaGenerator::subschema_for::<T>,
    }
}

fn sends<T: JsonSchema>() -> Root {
    Root {
        direction: Direction::Sends,
        register: SchemaGenerator::subschema_for::<T>,
    }
}

/// `@jush-agent/protocol`: core's types, the conversation lane's frames,
/// the live view's own messages and a program's plugins' contract. Core's
/// types are listed whether or not a frame refers to them, so that they are
/// declared here and `web` imports them.
pub fn protocol() -> Vec<Root> {
    vec![
        // The page connection's own messages, and a lane's open and refusal
        // (`packages/web-ui/src/transport/page-connection.ts`).
        sends::<api::connection::PageConnectionMessage>(),
        receives::<api::connection::BackendConnectionMessage>(),
        sends::<api::connection::LaneTarget>(),
        receives::<api::connection::LaneRefusal>(),
        receives::<frames::ServerFrame>(),
        sends::<frames::ClientFrame>(),
        // Every user stream takes it, over the relay and the direct channel
        // alike (`packages/web-ui/src/plugins/streams.ts`).
        sends::<direct::StreamWatched>(),
        // The speed of the root's last turn, which the conversation's
        // metadata carries and web-ui's reading of the chips row shows
        // (`packages/web-ui/src/agent/request-output.ts`).
        receives::<frames::TurnSpeed>(),
        receives::<core::Block>(),
        // The versions of a page's blocks, which the client's reads of a
        // transcript carry into what the page holds
        // (`packages/conversation-client/src/transcript.ts`).
        receives::<frames::BlockVersions>(),
        receives::<core::ProviderModelList>(),
        receives::<core::AuthState>(),
        receives::<core::RuntimeState>(),
        receives::<core::AccountInfo>(),
        receives::<core::LoginPending>(),
        receives::<core::LoginStage>(),
        receives::<core::DownloadProgress>(),
        receives::<core::QuotaSnapshot>(),
        receives::<core::WireApi>(),
        receives::<core::PreviewType>(),
        receives::<core::ContextLimitStep>(),
        sends::<api::attachments::BlobPreview>(),
        receives::<api::attachments::AudioWaveform>(),
        // The live view's own messages, which every source's protocol
        // carries (`crates/plugin-mobile/page/src/index.ts`).
        sends::<live::LiveHello>(),
        sends::<live::ViewerInput>(),
        sends::<live::LiveKeyframe>(),
        sends::<live::LiveRelease>(),
        receives::<live::LiveHeartbeat>(),
        receives::<live::LiveNotice>(),
        receives::<live::LiveInputs>(),
        receives::<live::LiveActivity>(),
        // A program's plugins: the manifests it declares and the messages of
        // their lanes (`crates/plugin-interface/src/wire.rs`).
        sends::<jush_plugin_interface::Manifest>(),
        receives::<jush_plugin_interface::wire::HostMessage>(),
        sends::<jush_plugin_interface::wire::PluginMessage>(),
    ]
}

/// `@jush-agent/protocol`'s `web-api.ts`: every REST request and response
/// body, which the web app and a program's SDK send and read.
pub fn web() -> Vec<Root> {
    use api::{
        attachments, auth, cloud, command_history, conversations, devices, diagnostics, drafts, error, files, listed, port_forwards,
        work,
        passkeys,
        plugins, providers, push, saved, search, server_upgrade, sessions, storage, settings, shares, side_questions, sidebar, small_requests, state, subagents, usage, users, projects, web_preferences, workspaces,
    };
    vec![
        receives::<error::ErrorBody>(),
        receives::<auth::Identity>(),
        receives::<auth::SetupStatus>(),
        sends::<auth::SetupRequest>(),
        sends::<auth::Credentials>(),
        sends::<auth::NicknamePatch>(),
        sends::<auth::PasswordChange>(),
        sends::<auth::EmailChangeStart>(),
        receives::<auth::EmailChangeStarted>(),
        sends::<auth::EmailChangeConfirm>(),
        receives::<passkeys::PasskeyList>(),
        receives::<passkeys::PasskeyAnswer>(),
        receives::<passkeys::SignInChallenge>(),
        receives::<passkeys::CreationChallenge>(),
        sends::<passkeys::PasskeySignIn>(),
        sends::<passkeys::NewPasskey>(),
        sends::<passkeys::PasskeyPatch>(),
        receives::<sessions::SessionList>(),
        receives::<sessions::HandoffCode>(),
        receives::<sessions::HandoffAnswer>(),
        sends::<sessions::VerifyPassword>(),
        sends::<sessions::HandoffRequest>(),
        sends::<sessions::HandoffSpend>(),
        receives::<state::CoreState>(),
        receives::<state::ProductState>(),
        receives::<state::UpdateState>(),
        receives::<server_upgrade::ServerUpgrade>(),
        receives::<server_upgrade::WorkingAgents>(),
        sends::<server_upgrade::SetUpgradeChannel>(),
        sends::<server_upgrade::SetPrepareAhead>(),
        sends::<server_upgrade::RunUpgrade>(),
        receives::<storage::Storage>(),
        sends::<storage::StorageRules>(),
        sends::<storage::LogRetention>(),
        sends::<storage::StorageAction>(),
        receives::<storage::DeviceStorageReport>(),
        receives::<state::SyncEvent>(),
        sends::<state::PageMessage>(),
        receives::<settings::Settings>(),
        receives::<settings::UserPreferences>(),
        sends::<settings::PreferencesPatch>(),
        receives::<web_preferences::UserPagePreferences>(),
        sends::<web_preferences::PagePreferencesPatch>(),
        receives::<settings::CloudNetwork>(),
        sends::<settings::SetCloudNetwork>(),
        receives::<settings::CloudIsolation>(),
        sends::<settings::SetCloudIsolation>(),
        receives::<settings::SubscriptionMachinesSetting>(),
        sends::<settings::SetSubscriptionMachines>(),
        receives::<api::proxies::Proxies>(),
        receives::<api::proxies::ProxyChoices>(),
        receives::<api::proxies::ProxyAnswer>(),
        sends::<api::proxies::ProxyPatch>(),
        receives::<api::proxies::ProxyTested>(),
        sends::<api::proxies::SetAccountThrough>(),
        sends::<api::proxies::ServerSubscriptionLogin>(),
        sends::<api::proxies::ServerAccountLogin>(),
        sends::<plugins::PluginSwitch>(),
        sends::<plugins::ReplyBlocksRead>(),
        sends::<plugins::SourceBlockRead>(),
        receives::<push::PushKey>(),
        sends::<push::PushSubscriptionBody>(),
        receives::<push::PushMessage>(),
        receives::<port_forwards::PortForwardList>(),
        receives::<port_forwards::PortForwardAnswer>(),
        sends::<port_forwards::PortForwardPatch>(),
        sends::<port_forwards::PortForwards>(),
        receives::<subagents::SubagentSettings>(),
        sends::<subagents::SubagentsPatch>(),
        sends::<subagents::NewProfile>(),
        sends::<subagents::ProfilePatch>(),
        receives::<subagents::ProfileAnswer>(),
        receives::<plugins::PluginStateAnswer>(),
        receives::<plugins::ReplyBlocksAnswer>(),
        receives::<plugins::SourceBlockAnswer>(),
        sends::<providers::CreateProvider>(),
        sends::<providers::ProviderPatch>(),
        receives::<providers::ProviderAnswer>(),
        receives::<providers::Providers>(),
        receives::<providers::ProviderDetails>(),
        sends::<providers::QuotaRequest>(),
        receives::<providers::QuotaAnswer>(),
        receives::<providers::ShareKeys>(),
        receives::<providers::NewShareKey>(),
        sends::<providers::TestRequest>(),
        receives::<providers::TestResult>(),
        receives::<providers::VendorCatalog>(),
        receives::<providers::Accounts>(),
        sends::<providers::ActivateAccount>(),
        sends::<providers::AccountOrder>(),
        sends::<providers::ProviderOrder>(),
        receives::<providers::ActiveAccount>(),
        receives::<providers::RemovedAccount>(),
        sends::<providers::SubscriptionLogin>(),
        sends::<providers::AccountLogin>(),
        sends::<providers::InstallCli>(),
        receives::<providers::LoginStarted>(),
        receives::<providers::LoginAnswer>(),
        receives::<providers::CodeTaken>(),
        sends::<providers::LoginCode>(),
        receives::<providers::ModelSearchResults>(),
        receives::<providers::ProviderCli>(),
        receives::<devices::ListedDevices>(),
        sends::<devices::Claim>(),
        receives::<devices::ListedDeviceAnswer>(),
        sends::<devices::ChangeDevice>(),
        receives::<devices::Devices>(),
        receives::<devices::DeviceAnswer>(),
        sends::<devices::UpdateDevice>(),
        receives::<devices::DeviceTokenAnswer>(),
        sends::<devices::AnnounceDevice>(),
        receives::<devices::DeviceCall>(),
        sends::<devices::DeviceCallAnswer>(),
        receives::<devices::DeviceElevation>(),
        sends::<devices::DeviceExec>(),
        receives::<devices::DeviceExecResult>(),
        sends::<diagnostics::PageLog>(),
        receives::<cloud::CloudStatus>(),
        sends::<cloud::CloudReset>(),
        receives::<cloud::CloudResetAnswer>(),
        sends::<conversations::CreateConversation>(),
        receives::<conversations::CreatedConversation>(),
        receives::<conversations::Conversations>(),
        receives::<search::SearchResults>(),
        receives::<search::MessageResults>(),
        receives::<search::HistoryHits>(),
        receives::<conversations::TranscriptPage>(),
        receives::<conversations::WholeBlock>(),
        receives::<conversations::TurnState>(),
        receives::<conversations::ConversationDetail>(),
        sends::<conversations::CostWindow>(),
        receives::<conversations::RecentCost>(),
        receives::<conversations::ConversationFrame>(),
        receives::<conversations::CommandOrigin>(),
        receives::<conversations::EndedOutput>(),
        sends::<conversations::ConversationPatch>(),
        receives::<conversations::ConversationUpdate>(),
        sends::<conversations::ForkRequest>(),
        receives::<conversations::ForkAnswer>(),
        sends::<small_requests::SmallAsk>(),
        receives::<small_requests::SmallAnswer>(),
        sends::<listed::CreateListedConversation>(),
        receives::<listed::CreatedListedConversation>(),
        receives::<listed::ListedConversations>(),
        sends::<listed::ReadRequest>(),
        receives::<listed::ListedDetail>(),
        sends::<listed::ListedPatch>(),
        receives::<listed::ListedUpdate>(),
        sends::<listed::ListedBatch>(),
        receives::<listed::ListedBatchAnswer>(),
        receives::<listed::ListedFork>(),
        sends::<listed::SuggestedReplyUsed>(),
        sends::<conversations::SubagentMessage>(),
        receives::<conversations::SubagentMessageAnswer>(),
        sends::<side_questions::AskRequest>(),
        sends::<side_questions::SideFollowUp>(),
        sends::<side_questions::SideQuestionPatch>(),
        receives::<side_questions::SideQuestionAnswer>(),
        sends::<shares::ShareTarget>(),
        receives::<shares::ShareAnswer>(),
        receives::<shares::SharedConversation>(),
        receives::<shares::SharedTranscriptPage>(),
        receives::<attachments::AttachmentAnswer>(),
        receives::<attachments::AttachmentCheckAnswer>(),
        receives::<attachments::AttachmentUploadAnswer>(),
        receives::<attachments::ConversationAttachment>(),
        receives::<files::Directory>(),
        receives::<files::DeviceDrives>(),
        sends::<files::DirectoryLists>(),
        receives::<files::ListedDirectories>(),
        sends::<files::SearchRequest>(),
        receives::<files::SearchLine>(),
        sends::<files::CreateDirectory>(),
        sends::<files::HtmlRequest>(),
        receives::<files::HtmlUrl>(),
        sends::<files::CreateDeviceDirectory>(),
        receives::<files::CreatedDirectory>(),
        receives::<files::FileText>(),
        receives::<files::FileWatchMessage>(),
        sends::<files::FileWatchRequest>(),
        // The debug lane's messages (`packages/web/src/debug/page-debugging.ts`).
        receives::<api::debug::DebugToPage>(),
        sends::<api::debug::DebugFromPage>(),
        sends::<files::ConversationWatchRequest>(),
        receives::<files::WorkingTreeChanges>(),
        receives::<files::ChangeSides>(),
        receives::<files::GitBranches>(),
        sends::<files::RepositoriesRequest>(),
        receives::<files::GitRepositories>(),
        receives::<files::GitLog>(),
        receives::<files::GitCommit>(),
        receives::<usage::UsageTotals>(),
        receives::<usage::UsageReport>(),
        receives::<usage::UsageBuckets>(),
        receives::<usage::UsageCalls>(),
        receives::<command_history::CommandHistory>(),
        sends::<usage::UsageBucketSize>(),
        sends::<usage::UsageDimension>(),
        receives::<users::Users>(),
        sends::<users::CreateUser>(),
        receives::<users::CreatedUser>(),
        sends::<users::UserChange>(),
        receives::<users::NewFirstPassword>(),
        receives::<projects::Projects>(),
        sends::<projects::CreateProject>(),
        sends::<projects::ChangeProject>(),
        sends::<projects::SavedScopeSwitch>(),
        sends::<jush_plugin_workflows::protocol::SetProjectPool>(),
        receives::<projects::PoolHistory>(),
        receives::<projects::PoolStopAllAnswer>(),
        receives::<projects::ProjectAnswer>(),
        receives::<workspaces::Workspaces>(),
        sends::<workspaces::CreateWorkspace>(),
        sends::<workspaces::ChangeWorkspace>(),
        sends::<workspaces::WorkspaceOrder>(),
        sends::<workspaces::WorkspaceMove>(),
        receives::<workspaces::WorkspaceAnswer>(),
        sends::<sidebar::SidebarReorder>(),
        sends::<work::WorkChanges>(),
        receives::<work::WorkAnswer>(),
        sends::<drafts::DraftSave>(),
        receives::<drafts::DraftAnswer>(),
        receives::<drafts::DraftWritten>(),
        sends::<saved::SavedFromDraft>(),
        receives::<saved::FromDraftAnswer>(),
        sends::<saved::SavedSave>(),
        sends::<saved::SavedWrite>(),
        receives::<saved::SavedAnswer>(),
        receives::<saved::SavedRemoved>(),
        sends::<devices::DirectRequest>(),
        receives::<devices::DirectMessage>(),
        sends::<direct::ChannelHeader>(),
        sends::<direct::WriteEnd>(),
        receives::<direct::ChannelRefusal>(),
        receives::<direct::Opened>(),
        receives::<direct::ReadOpened>(),
        receives::<direct::TextOpened>(),
        receives::<direct::VideoOpened>(),
        receives::<direct::Listed>(),
        receives::<direct::DrivesListed>(),
        // A program's process
        // (`crates/core-api/src/process/mod.rs`).
        sends::<api::cores::AddBuiltInPlugin>(),
        sends::<api::cores::OpenCore>(),
        receives::<api::cores::OpenedCore>(),
        sends::<api::cores::ProgramAddresses>(),
        sends::<api::cores::ProgramDevices>(),
        sends::<api::cores::CompleteSignIn>(),
        receives::<api::cores::SignInAnswer>(),
    ]
}
