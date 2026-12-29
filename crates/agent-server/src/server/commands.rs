//! The shell tool's own commands and the cache of live command sets.
//! A set never retains a tree. Its handlers look up the invoking job.

use std::{cell::RefCell, rc::{Rc, Weak}};

use jush_agent_tools::{DeviceResolver, Toolset};
use jush_device_interface::{Call, CommandSet, JUSH_ROOT, GroupBuilder, RegisterError, RpcError, RpcPort};
use jush_shared_types::NodeId;

use super::{AgentServer, shell_output::shell_group, tree::Tree};

#[derive(Default)]
pub(crate) struct NodeCommandSets {
    toolsets: RefCell<Vec<HeldToolset>>,
    grafted: RefCell<Vec<Grafted>>,
}

/// A toolset some node holds, which the last node to drop it frees.
struct HeldToolset {
    revision: Rc<str>,
    commands: Weak<CommandSet>,
}

/// A set some node holds, which the last node to drop it frees.
struct Grafted {
    /// Weak: a node holds its inherited set itself. The allocation stays
    /// while this does, so no other set takes its address.
    inherited: Weak<CommandSet>,
    commands: Weak<CommandSet>,
}

impl NodeCommandSets {
    /// The toolset a node holds, when it is of `revision`.
    pub(crate) fn toolset(&self, revision: &str) -> Option<Toolset> {
        let mut toolsets = self.toolsets.borrow_mut();
        toolsets.retain(|held| held.commands.strong_count() > 0);
        let held = toolsets.iter().find(|held| &*held.revision == revision)?;
        Some(Toolset {
            commands: held.commands.upgrade()?,
            revision: held.revision.clone(),
        })
    }

    /// Keeps `composed` beside the toolsets of other revisions, unless
    /// another open composed the same revision first, whose toolset it
    /// answers then.
    pub(crate) fn hold_toolset(&self, composed: Toolset) -> Toolset {
        if let Some(held) = self.toolset(&composed.revision) {
            return held;
        }
        self.toolsets.borrow_mut().push(HeldToolset {
            revision: composed.revision.clone(),
            commands: Rc::downgrade(&composed.commands),
        });
        composed
    }

    /// The set a node grafted on `inherited` holds, if one
    /// still does.
    pub(crate) fn grafted(
        &self,
        inherited: &Rc<CommandSet>,
    ) -> Option<Rc<CommandSet>> {
        let inherited = Rc::downgrade(inherited);
        let mut grafted = self.grafted.borrow_mut();
        grafted.retain(|held| held.commands.strong_count() > 0);
        grafted
            .iter()
            .find(|held| held.inherited.ptr_eq(&inherited))
            .and_then(|held| held.commands.upgrade())
    }

    pub(crate) fn hold_grafted(
        &self,
        inherited: &Rc<CommandSet>,
        commands: &Rc<CommandSet>,
    ) {
        self.grafted.borrow_mut().push(Grafted {
            inherited: Rc::downgrade(inherited),
            commands: Rc::downgrade(commands),
        });
    }
}

/// The shell tool reads long output through this group even when the
/// program has narrowed its list of commands.
pub(crate) fn with_shell<H: DeviceResolver>(
    product: &CommandSet,
    server: &Rc<AgentServer<H>>,
) -> Result<CommandSet, RegisterError> {
    let mut commands = product.clone();
    let shell = shell_group(Rc::downgrade(server));
    if commands.declarations().any(|root| root.name() == JUSH_ROOT) {
        commands.graft(&[JUSH_ROOT], shell)?;
    } else {
        commands.register(GroupBuilder::new(JUSH_ROOT, "Jush agent runtime commands.").group(shell))?;
    }
    Ok(match product.list() {
        Some(list) => commands.named(Rc::new(list.and(&["shell"]))),
        None => commands,
    })
}

/// A verb's call against the live tree of the invoking job's conversation,
/// on behalf of the job's node.
pub(super) struct Invoked<H: DeviceResolver, A> {
    pub(super) tree: Rc<Tree<H>>,
    /// The node whose job runs the command.
    pub(super) caller: NodeId,
    /// The command's path, which a failure of one of several values
    /// begins with (`crates/device-interface/src/rpc.rs`).
    pub(super) command: String,
    pub(super) json: bool,
    pub(super) args: A,
}

/// Binds `run` to the tree and node a call names. A call from a job whose
/// tree is not live fails.
pub(super) fn verb<H, A, F, Fut>(
    server: Weak<AgentServer<H>>,
    run: F,
) -> impl Fn(Call<A>, RpcPort) -> futures_util::future::LocalBoxFuture<'static, Result<u8, RpcError>>
where
    H: DeviceResolver,
    A: 'static,
    F: Fn(Invoked<H, A>, RpcPort) -> Fut + Copy + 'static,
    Fut: std::future::Future<Output = Result<u8, RpcError>> + 'static,
{
    move |call: Call<A>, port: RpcPort| {
        let server = server.clone();
        Box::pin(async move {
            let server = server
                .upgrade()
                .ok_or_else(|| RpcError::Failed("the agent server is gone".into()))?;
            let context = &call.invocation.context;
            let root = NodeId::try_from(context.conversation.as_str())
                .map_err(|error| RpcError::Failed(error.to_string()))?;
            // The backend's record of the job names its node and call.
            let job = call.invocation.caller.clone().ok_or_else(|| {
                RpcError::Failed("the command runs only in an agent's job".into())
            })?;
            let tree = server
                .tree(&root)
                .ok_or_else(|| RpcError::Failed(format!("the conversation {root} is not open")))?;
            let invoked = Invoked {
                tree,
                caller: job.node,
                command: call.invocation.path.join(" "),
                json: call.invocation.json,
                args: call.args,
            };
            run(invoked, port).await
        })
    }
}

/// Arguments a verb refuses, such as options that do not go together or an
/// empty message: a usage error, which the dispatcher tells with the leaf's
/// usage, exit 2 (`crates/command-declarations/src/parse.rs`).
pub(super) fn refuse(reason: &str) -> Result<u8, RpcError> {
    Err(RpcError::Usage(reason.to_owned()))
}

/// A verb's failure, which the dispatcher tells after the command's path:
/// `jush shell <verb>: <reason>` on stderr, exit 1.
pub(super) fn fail(reason: &str) -> Result<u8, RpcError> {
    Err(RpcError::Failed(reason.to_owned()))
}

/// The failure of one of several ids, told at once as GNU tools tell
/// theirs, `jush shell output: 9: no such command`; the verb goes on with
/// the next.
pub(super) async fn fail_one(
    port: &RpcPort,
    command: &str,
    id: impl std::fmt::Display,
    reason: &str,
) -> Result<(), RpcError> {
    port.stderr(format!("{command}: {id}: {reason}\n").into_bytes())
        .await?;
    Ok(())
}

/// Refuses `--json` with several ids, whose output is one JSON value, as a
/// usage error.
pub(super) fn one_for_json<H: DeviceResolver, A>(call: &Invoked<H, A>, ids: usize) -> Result<(), RpcError> {
    if call.json && ids > 1 {
        return Err(RpcError::Usage("--json takes one id; give the others a call each".into()));
    }
    Ok(())
}
