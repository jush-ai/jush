//! The backend's rules for the calls a runner connection relays.
//!
//! # Who may call
//!
//! A call runs only for a live job on the connection whose command context names
//! the conversation of the device that started it, and it reaches that job's agent
//! node's commands.
//!
//! - A resident's conversation numbers come only from a conversation of
//!   the user that reaches the device
//!   (`crates/command-protocol/src/numbers.rs`).
//! - A direct stream counts as the activity of such a conversation only.
//! - A resident's message reaches its plugin only about such a conversation
//!   (`crates/command-protocol/src/messages.rs`).
//!
//! # Registering a job
//!
//! The backend registers a job before sending it. Its live record binds the
//! device, the shell, the invoking device, the command context's conversation and
//! the agent node. These stay fixed for the job even when another shell starts or
//! another conversation uses the same device: node `a1`'s job on the primary
//! laptop and its job on attached `ci` each call back for `a1`, each with its
//! own invoking device.
//!
//! # Callbacks
//!
//! A callback supplies only its job reference. The backend checks the
//! authenticated device connection and the live job record, gives the handler the
//! command context from that record and validates the arguments.
//!
//! - An unknown, completed or disconnected job cannot invoke a callback.
//! - A device token never authorizes another user's jobs.
//! - A job that runs on another device carries its originating job's context, and
//!   its pipes stay bound to the participating device endpoints.
//!
//! A command an agent's job runs is asked about before it starts, when a plugin
//! of the program decides on commands: an `rpc` command between the check of its
//! arguments and its handler, and a native one, which runs on the device, as its
//! runner asks (`crates/plugin-interface/src/request.rs`, `BeforeCommand`).
//!
//! The callback is authorized here, where the backend holds the device's runner
//! connection, in the owner's core, rather than delegated to the generic device
//! adapter, which knows no user policy.

use std::rc::{Rc, Weak};

use bytes::Bytes;
use jush_core_store::sequences;
use jush_core_device_access::device_commands::reachable;
use jush_core_device_access::root_of;
use jush_plugin_host::Lost;
use jush_runner_client::{CommandCatalog, DirectAdmission, ForwardEvent, DeviceLog, JobOrigin, LinkPolicy, PackageEvent};
use jush_runner_protocol::wire::LinkedWorktree;
use jush_core_devices::device_key::conversation_of;
use jush_command_protocol::ResidentSequence;
use jush_device_interface::{RpcError, RpcInvocation, RpcPort};
use jush_shared_gates::{GateLease, Purpose};
use jush_shared_types::{BlobRef, Sequence};
use jush_web_api_protocol::devices::DeviceKind;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use futures_util::future::LocalBoxFuture;
use serde_json::{Map, Value};

use super::Core;

/// The rules of one device's connection, in its user's core.
pub(crate) struct CorePolicy {
    /// Weak: the core owns the connection this policy serves.
    core: Weak<Core>,
    device: DeviceId,
}

impl CorePolicy {
    pub fn new(core: &Rc<Core>, device: DeviceId) -> Self {
        Self {
            core: Rc::downgrade(core),
            device,
        }
    }

    fn core(&self) -> Result<Rc<Core>, String> {
        self.core
            .upgrade()
            .ok_or_else(|| "backend shutting down".to_owned())
    }
}

/// Whether an RPC command reads or mutates the conversation's live agent
/// tree, so a call from a change watch restores an idle tree on demand.
fn needs_live_tree(path: &[String]) -> bool {
    matches!(path.first().map(String::as_str), Some(jush_device_interface::JUSH_ROOT))
        && matches!(path.get(1).map(String::as_str), Some("agent" | "shell"))
}

/// A demand lease of the conversation's stream gate, which holds it active
/// as a watched stream does, with its idle watch started, as a device
/// admission starts it (`crates/core/src/lifecycle/mod.rs`).
async fn watches(core: &Core, conversation: &ConversationId) -> GateLease {
    let lease = core
        .conversations()
        .slot(conversation)
        .streams
        .enter(Purpose::Demand)
        .await;
    core.track_idle(conversation);
    lease
}

impl LinkPolicy for CorePolicy {
    fn programs(&self) -> Option<CommandCatalog> {
        let core = self.core.upgrade()?;
        Some(core.catalog().clone())
    }

    fn device_log(&self) -> Option<Rc<dyn DeviceLog>> {
        self.core.upgrade()?.starter().device_log(&self.device)
    }

    fn admit_call<'a>(&'a self, job: &'a JobOrigin) -> LocalBoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let conversation = match conversation_of(&job.device) {
                Some(conversation) if conversation == job.context.conversation => conversation,
                Some(_) => return Err("rpc job belongs to another conversation".into()),
                None => return Err("rpc requires a live job dispatched to this device".into()),
            };
            // Work a command left running on a device that is no longer the
            // conversation's, such as one started there with `&` or `nohup`,
            // goes on as after an ssh session ends, but its calls are
            // refused. A conversation that cannot be read is refused by what
            // the call then needs.
            let core = self.core()?;
            let Ok(conversation) = ConversationId::try_from(conversation) else {
                return Ok(());
            };
            let plugin_command = job.caller.as_ref().is_some_and(|caller| {
                caller.turn.is_none()
                    && core.plugin_command_on(&conversation, &self.device, &caller.node, &caller.tool_use_id)
            });
            if !plugin_command
                && let Ok(devices) = core.device_core().conversation_devices(&conversation).await
                && !devices.iter().any(|each| each.device == self.device)
            {
                return Err("this device is no longer one of the conversation's".into());
            }
            Ok(())
        })
    }

    fn checks_commands(&self) -> bool {
        self.core.upgrade().is_some_and(|core| core.plugins().decides_commands())
    }

    fn check_command(
        &self,
        job: Rc<JobOrigin>,
        command: String,
        args: Map<String, Value>,
    ) -> LocalBoxFuture<'static, Result<(), String>> {
        let core = self.core();
        Box::pin(async move { core?.before_command(&job, command, &args).await })
    }

    /// Runs the call in its node's commands, once the command set checked it
    /// and the plugins that decide on commands let it run, with the plugin's
    /// message the calling agent works for. A call sent again after a restart
    /// was let run before.
    fn dispatch(
        &self,
        job: Rc<JobOrigin>,
        mut invocation: RpcInvocation,
        port: RpcPort,
    ) -> LocalBoxFuture<'static, Result<u8, RpcError>> {
        let core = self.core();
        Box::pin(async move {
            let core = core.map_err(RpcError::Failed)?;
            let commands = core.commands().commands_of(&job).map_err(RpcError::Failed)?;
            let conversation = ConversationId::try_from(job.context.conversation.clone()).ok();
            if needs_live_tree(&invocation.path)
                && let Some(conversation) = &conversation
            {
                core
                    .ensure_tree_for_call(conversation, &port)
                    .await
                    .map_err(RpcError::Failed)?;
            }
            if let Some(conversation) = &conversation {
                let root = root_of(conversation);
                let node = invocation.caller.as_ref().map_or(&root, |caller| &caller.node);
                invocation.woken_by = core.woken_by(conversation, node);
                invocation.call_block = invocation.caller.as_ref().and_then(|caller| {
                    core.agent().node(&root, &caller.node)?.session().call_block(&caller.tool_use_id)
                });
            }
            let path = invocation.path.clone();
            let handler = commands.check(&invocation).map_err(|error| commands.tell(&path, error))?.clone();
            if !invocation.resumed {
                tokio::select! {
                    () = port.cancelled() => return Err(RpcError::Failed("the command was stopped".into())),
                    allowed = core.before_command(&job, path.join(" "), &invocation.args) => {
                        allowed.map_err(RpcError::Failed)?;
                    }
                }
            }
            handler.call(invocation, port).await.map_err(|error| commands.tell(&path, error))
        })
    }

    /// The blobs of the user's namespace a handler returns as media.
    fn read_blob(&self, blob: BlobRef) -> LocalBoxFuture<'static, Result<Option<Bytes>, String>> {
        let core = self.core();
        Box::pin(async move {
            core?
                .device_core()
                .blobs()
                .get(&blob)
                .await
                .map_err(|error| error.to_string())
        })
    }

    /// Restores the tree of the conversation the backend recorded the job
    /// for, as a report of the job does, and has the node that ran the job
    /// take it up; why it could not, when it could not.
    fn take_up_job(&self, job: String) -> LocalBoxFuture<'static, Result<(), String>> {
        let core = self.core();
        let device = self.device.clone();
        Box::pin(async move {
            let core = core?;
            let conversation = core
                .store().running_jobs(device)
                .await
                .map_err(|error| error.to_string())?
                .into_iter()
                .find(|recorded| recorded.sent && recorded.job == job)
                .map(|recorded| recorded.conversation)
                .ok_or("rpc requires a live job dispatched to this device")?;
            // Counted before the open, so the close waits for it before the
            // agent shuts down.
            let _opening = core.tree_openers().token();
            if core.is_closing() {
                return Err("the backend is shutting down".into());
            }
            core.restore_tree(&conversation).await?;
            core.agent().take_up_job(&root_of(&conversation), &job).await
        })
    }

    /// Revokes the device at its runner's request, as the user's
    /// revocation does: only a paired device.
    fn revoke_device(&self) -> LocalBoxFuture<'static, Result<(), String>> {
        let core = self.core();
        let device = self.device.clone();
        Box::pin(async move {
            let core = core?;
            let record = core
                .store().device(device.clone())
                .await
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "the device is gone".to_owned())?;
            if record.kind != DeviceKind::User {
                return Err("only a paired device is revoked".into());
            }
            core
                .revoke_device(device)
                .await
                .map(drop)
                .map_err(|error| error.to_string())
        })
    }

    /// Reserves the numbers in the conversation's sequence, for a
    /// conversation of the user that reaches this device as its primary device or
    /// an attached one.
    fn reserve_numbers(
        &self,
        conversation: String,
        sequence: ResidentSequence,
        count: u32,
    ) -> LocalBoxFuture<'static, Result<u64, String>> {
        let core = self.core();
        let device = self.device.clone();
        Box::pin(async move {
            let core = core?;
            let conversation = reaching(&core, &conversation, &device).await?;
            let sequence = match sequence {
                ResidentSequence::Tab => Sequence::Tab,
                ResidentSequence::Device => Sequence::Device,
            };
            core.store().databases()
                .db(&conversation)
                .call(move |connection| sequences::reserve(connection, sequence, count))
                .await
                .map_err(|error| error.to_string())
        })
    }

    /// Knows a direct stream of a conversation of the user that reaches this
    /// device as an open user stream.
    ///
    /// It holds the conversation active with a demand lease of its stream gate,
    /// and its idle watch started, as a device admission starts it
    /// (`crates/core/src/lifecycle/mod.rs`). It installs what a
    /// relay stream of the user stream `name` may: the executable of the package
    /// the name binds, which the runner fetches from where the published catalog
    /// says.
    fn direct_stream(
        &self,
        conversation: String,
        name: String,
    ) -> LocalBoxFuture<'static, Result<DirectAdmission, String>> {
        let core = self.core();
        let device = self.device.clone();
        Box::pin(async move {
            let core = core?;
            let conversation = reaching(&core, &conversation, &device).await?;
            let lease = watches(&core, &conversation).await;
            let services = core.services();
            let package = services
                .user_streams()
                .get(&name)
                .map(|binding| binding.package.clone());
            Ok(DirectAdmission {
                lease,
                package,
                resolver: services.packages.resolver(),
            })
        })
    }

    /// Holds the conversation active again, as [`Self::direct_stream`]'s
    /// admission does.
    fn watch_stream(&self, conversation: String) -> LocalBoxFuture<'static, Result<GateLease, String>> {
        let core = self.core();
        let device = self.device.clone();
        Box::pin(async move {
            let core = core?;
            let conversation = reaching(&core, &conversation, &device).await?;
            Ok(watches(&core, &conversation).await)
        })
    }

    fn package_event(&self, event: PackageEvent) -> LocalBoxFuture<'static, ()> {
        let core = self.core();
        let device = self.device.clone();
        Box::pin(async move {
            // A core that is gone has no plugin to tell.
            let Ok(core) = core else { return };
            match event {
                PackageEvent::Message {
                    package,
                    conversation,
                    message,
                } => match reaching(&core, &conversation, &device).await {
                    Ok(conversation) => {
                        core
                            .plugins()
                            .package_message(&package, &conversation, &device, message)
                            .await;
                    }
                    Err(error) => {
                        tracing::warn!(event = "package_event.dropped", device_id = %device, %package, cause = "conversation_unreachable", %error, "a package message was dropped");
                    }
                },
                PackageEvent::Lost { package } => {
                    core.package_lost(&device, Lost::Package(&package)).await;
                }
            }
        })
    }

    fn forward_event(&self, event: ForwardEvent) {
        // A core that is closing serves no forward.
        if let Ok(core) = self.core() {
            core.forward_event(&self.device, event);
        }
    }

    fn storage_measured(&self, report: jush_runner_protocol::wire::StorageReport) {
        // A core that is closing keeps nothing; the next pass reports again.
        if let Ok(core) = self.core() {
            core.storage_reported(&self.device, report);
        }
    }

    fn worktrees(&self, directory: String, worktrees: Vec<LinkedWorktree>) {
        // A core that is closing stores nothing; the next connection
        // reports again.
        if let Ok(core) = self.core() {
            core.worktrees_reported(&self.device, directory, worktrees);
        }
    }
}

/// `conversation`, a conversation of the user that reaches `device`, as its
/// primary device or an attached one; or why it is none.
async fn reaching(core: &Core, conversation: &str, device: &DeviceId) -> Result<ConversationId, String> {
    let conversation = ConversationId::try_from(conversation)
        .map_err(|_| format!("no conversation {conversation}"))?;
    let devices = reachable(core.device_core(), &conversation)
        .await
        .map_err(|error| error.to_string())?;
    if !devices.iter().any(|each| &each.device == device) {
        return Err("the conversation does not reach this device".into());
    }
    Ok(conversation)
}
