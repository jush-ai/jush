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
//! The callback is authorized here, where the backend holds the device's runner
//! connection, in the owner's shard, rather than delegated to the generic device
//! adapter, which knows no user policy.

use std::rc::{Rc, Weak};

use bytes::Bytes;
use jush_backend_database::sequences;
use jush_backend_device_access::device_commands::reachable;
use jush_backend_device_access::root_of;
use jush_plugin_host::Lost;
use jush_backend_database::server_log::ServerLog;
use jush_runner_client::{CallStreams, CommandCatalog, ControlAdmission, DirectAdmission, ForwardEvent, DeviceLog, JobOrigin, LinkPolicy, PackageEvent};
use jush_runner_protocol::wire::{DeviceLogLine, LinkedWorktree};
use jush_backend_runners::device_key::conversation_of;
use jush_command_protocol::ResidentSequence;
use jush_device_interface::{RpcError, RpcInvocation, RpcPort};
use jush_shared_gates::{GateLease, Purpose};
use jush_shared_types::{BlobRef, Sequence};
use jush_web_api_protocol::devices::{DeviceKind, DeviceRoute};
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use futures_util::future::LocalBoxFuture;

use super::{Shard, ShardUnavailable};

/// The rules of one device's connection, in its user's shard.
pub(crate) struct ShardPolicy {
    /// Weak: the shard owns the connection this policy serves.
    shard: Weak<Shard>,
    device: DeviceId,
}

impl ShardPolicy {
    pub fn new(shard: &Rc<Shard>, device: DeviceId) -> Self {
        Self {
            shard: Rc::downgrade(shard),
            device,
        }
    }

    fn shard(&self) -> Result<Rc<Shard>, String> {
        self.shard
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

/// One device's runner lines, stored in the backend's log under the device's ID.
struct DeviceLines {
    log: ServerLog,
    device: String,
    /// Weak: the shard owns the connection this store serves.
    shard: Weak<Shard>,
}

impl DeviceLog for DeviceLines {
    fn since(&self) -> LocalBoxFuture<'static, Option<u64>> {
        let log = self.log.clone();
        let device = self.device.clone();
        Box::pin(async move { log.device_since(&device).await })
    }

    fn store(&self, lines: Vec<DeviceLogLine>, missed: u64) {
        let Some(shard) = self.shard.upgrade() else {
            return;
        };
        // The device's lines are its owner's.
        self.log
            .store_device(&self.device, shard.user().as_str(), lines, missed);
    }
}

/// A demand lease of the conversation's stream gate, which holds it active
/// as a watched stream does, with its idle watch started, as a device
/// admission starts it (`crates/backend-user-shard/src/lifecycle/mod.rs`).
async fn watches(shard: &Shard, conversation: &ConversationId) -> GateLease {
    let lease = shard
        .conversations()
        .slot(conversation)
        .streams
        .enter(Purpose::Demand)
        .await;
    shard.track_idle(conversation);
    lease
}

impl LinkPolicy for ShardPolicy {
    fn programs(&self) -> Option<CommandCatalog> {
        let shard = self.shard.upgrade()?;
        Some(shard.catalog().clone())
    }

    fn device_log(&self) -> Option<Rc<dyn DeviceLog>> {
        let shard = self.shard.upgrade()?;
        Some(Rc::new(DeviceLines {
            log: shard.services().log.clone(),
            device: self.device.to_string(),
            shard: self.shard.clone(),
        }))
    }

    fn admit_call<'a>(&'a self, job: &'a JobOrigin) -> LocalBoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            // The link stays up for the work shutdown hands back to the
            // runner. A new call could start another turn during the handoff.
            let shard = self.shard()?;
            if shard.is_closing() {
                return Err(ShardUnavailable::Closing.to_string());
            }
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
            if shard.devices().jobs(&self.device).is_restricted() {
                return Err(jush_runner_client::RESTRICTED_RPC_REFUSAL.to_owned());
            }
            let Ok(conversation) = ConversationId::try_from(conversation) else {
                return Ok(());
            };
            let active_watch = job.caller.as_ref().is_some_and(|caller| {
                caller.turn.is_none()
                    && shard.watch_active_on(&conversation, &self.device, &caller.node, &caller.tool_use_id)
            });
            if !active_watch
                && let Ok(devices) = shard.device_shard().conversation_devices(&conversation).await
                && !devices.iter().any(|each| each.device == self.device)
            {
                return Err("this device is no longer one of the conversation's".into());
            }
            Ok(())
        })
    }

    fn call_streams(
        &self,
        path: &[String],
        args: &serde_json::Map<String, serde_json::Value>,
    ) -> CallStreams {
        jush_backend_device_access::device_commands::call_streams(path, args)
    }

    /// Runs the call in its node's commands, once the command set checked it.
    fn dispatch(
        &self,
        job: Rc<JobOrigin>,
        invocation: RpcInvocation,
        port: RpcPort,
    ) -> LocalBoxFuture<'static, Result<u8, RpcError>> {
        let shard = self.shard();
        Box::pin(async move {
            let shard = shard.map_err(RpcError::Failed)?;
            let commands = shard.commands().commands_of(&job).map_err(RpcError::Failed)?;
            if needs_live_tree(&invocation.path)
                && let Ok(conversation) = ConversationId::try_from(job.context.conversation.clone())
            {
                shard
                    .ensure_tree_for_call(&conversation, &port)
                    .await
                    .map_err(RpcError::Failed)?;
            }
            commands.dispatch(invocation, port).await
        })
    }

    /// The blobs of the user's namespace a handler returns as media.
    fn read_blob(&self, blob: BlobRef) -> LocalBoxFuture<'static, Result<Option<Bytes>, String>> {
        let shard = self.shard();
        Box::pin(async move {
            shard?
                .device_shard()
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
        let shard = self.shard();
        let device = self.device.clone();
        Box::pin(async move {
            let shard = shard?;
            let conversation = shard
                .services()
                .control
                .running_jobs(device)
                .await
                .map_err(|error| error.to_string())?
                .into_iter()
                .find(|recorded| recorded.dispatch.sent() && recorded.job == job)
                .map(|recorded| recorded.conversation)
                .ok_or("rpc requires a live job dispatched to this device")?;
            let _opening = shard.use_trees().ok_or("the backend is shutting down")?;
            shard.restore_tree(&conversation).await?;
            shard.agent().take_up_job(&root_of(&conversation), &job).await
        })
    }

    /// Revokes the device at its runner's request, as the user's
    /// revocation does: only a paired device.
    fn revoke_device(&self) -> LocalBoxFuture<'static, Result<(), String>> {
        let shard = self.shard();
        let device = self.device.clone();
        Box::pin(async move {
            let shard = shard?;
            let record = shard
                .services()
                .control
                .device(device.clone())
                .await
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "the device is gone".to_owned())?;
            if record.kind != DeviceKind::User {
                return Err("only a paired device is revoked".into());
            }
            shard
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
        let shard = self.shard();
        let device = self.device.clone();
        Box::pin(async move {
            let shard = shard?;
            let conversation = reaching(&shard, &conversation, &device).await?;
            let sequence = match sequence {
                ResidentSequence::Tab => Sequence::Tab,
                ResidentSequence::Device => Sequence::Device,
                ResidentSequence::Skydive => Sequence::Skydive,
            };
            shard
                .services()
                .conversations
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
    /// (`crates/backend-user-shard/src/lifecycle/mod.rs`). It installs what a
    /// relay stream of the user stream `name` may: the executable of the package
    /// the name binds, which the runner fetches from where the published catalog
    /// says.
    fn direct_stream(
        &self,
        conversation: String,
        name: String,
    ) -> LocalBoxFuture<'static, Result<DirectAdmission, String>> {
        let shard = self.shard();
        let device = self.device.clone();
        Box::pin(async move {
            let shard = shard?;
            let conversation = reaching(&shard, &conversation, &device).await?;
            let lease = watches(&shard, &conversation).await;
            let services = shard.services();
            let package = services
                .user_streams
                .get(&name)
                .map(|binding| binding.package.clone());
            Ok(DirectAdmission {
                lease,
                package,
                resolver: services.native.resolver(&services.public_url),
            })
        })
    }

    fn direct_control(
        &self,
        control: jush_runner_protocol::direct::WindowControl,
        cancel: tokio_util::sync::CancellationToken,
    ) -> LocalBoxFuture<'static, Option<ControlAdmission>> {
        let shard = self.shard();
        let device = self.device.clone();
        Box::pin(async move {
            let shard = shard.ok()?;
            let conversation = ConversationId::try_from(control.conversation).ok()?;
            let record = shard.services().control.device(device.clone()).await.ok()??;
            if record.user != *shard.user() || record.kind != DeviceKind::User || record.restricted
                || record.route == DeviceRoute::Server || shard.devices().jobs(&device).is_restricted() {
                return None;
            }
            let (operation, method, disabled) = shard.plugins().control(&control.plugin, &control.method).await.ok()?;
            let binding = super::plugins::binding(&shard, operation).ok()?;
            let kind = super::plugins::user_kind(method.kind);
            let (open, request) = shard.device_shard().direct_control(
                &conversation, &device, control.primary, kind, &binding, &cancel,
            ).await.ok()?;
            Some(ControlAdmission {
                grant: jush_runner_protocol::wire::ControlGrant {
                    context: request.context, cwd: request.cwd, binding,
                    unavailable: method.unavailable.clone(),
                },
                resolver: request.resolver,
                ended: Box::pin(async move {
                    tokio::select! {
                        () = open.ended.cancelled() => {}
                        () = disabled.cancelled() => {}
                    }
                    drop(open);
                }),
            })
        })
    }

    /// Holds the conversation active again, as [`Self::direct_stream`]'s
    /// admission does.
    fn watch_stream(&self, conversation: String) -> LocalBoxFuture<'static, Result<GateLease, String>> {
        let shard = self.shard();
        let device = self.device.clone();
        Box::pin(async move {
            let shard = shard?;
            let conversation = reaching(&shard, &conversation, &device).await?;
            Ok(watches(&shard, &conversation).await)
        })
    }

    fn package_event(&self, event: PackageEvent) -> LocalBoxFuture<'static, ()> {
        let shard = self.shard();
        let device = self.device.clone();
        Box::pin(async move {
            // A shard that is gone has no plugin to tell.
            let Ok(shard) = shard else { return };
            match event {
                PackageEvent::Message {
                    package,
                    conversation,
                    message,
                } => match reaching(&shard, &conversation, &device).await {
                    Ok(conversation) => {
                        shard
                            .plugins()
                            .package_message(&package, &conversation, &device, message)
                            .await;
                    }
                    Err(error) => {
                        tracing::warn!(event = "package_event.dropped", device_id = %device, %package, cause = "conversation_unreachable", %error, "a package message was dropped");
                    }
                },
                PackageEvent::Lost { package } => {
                    shard.package_lost(&device, Lost::Package(&package)).await;
                }
            }
        })
    }

    fn forward_event(&self, event: ForwardEvent) {
        // A shard that is closing serves no forward.
        if let Ok(shard) = self.shard() {
            shard.forward_event(&self.device, event);
        }
    }

    fn storage_measured(&self, report: jush_runner_protocol::wire::StorageReport) {
        // A shard that is closing keeps nothing; the next pass reports again.
        if let Ok(shard) = self.shard() {
            shard.storage_reported(&self.device, report);
        }
    }

    fn worktrees(&self, directory: String, worktrees: Vec<LinkedWorktree>) {
        // A shard that is closing stores nothing; the next connection
        // reports again.
        if let Ok(shard) = self.shard() {
            shard.worktrees_reported(&self.device, directory, worktrees);
        }
    }
}

/// `conversation`, a conversation of the user that reaches `device`, as its
/// primary device or an attached one; or why it is none.
async fn reaching(shard: &Shard, conversation: &str, device: &DeviceId) -> Result<ConversationId, String> {
    let conversation = ConversationId::try_from(conversation)
        .map_err(|_| format!("no conversation {conversation}"))?;
    let devices = reachable(shard.device_shard(), &conversation)
        .await
        .map_err(|error| error.to_string())?;
    if !devices.iter().any(|each| &each.device == device) {
        return Err("the conversation does not reach this device".into());
    }
    Ok(conversation)
}
