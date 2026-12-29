//! The notices the package leaves for the agent: how a connection ended that
//! the user began in a task's window. Each wakes the agent once, and the
//! package keeps it until it did.

use jush_command_package_skydive_protocol::skydive::{
    Notice, NoticesInput, NoticesResult, NotifiedInput, NotifiedResult, SkydiveOperation, TaskId,
};
use jush_plugin_interface::{CallKind, PluginError, PluginPort};
use jush_shared_types::Timestamp;

use crate::page;

/// Tells the conversation's agent the notices of `task`, and the package of
/// each that it did.
pub(crate) async fn tell(task: &TaskId, port: &PluginPort) -> Result<(), PluginError> {
    let input = NoticesInput { id: task.clone() };
    let NoticesResult { notices } = page::run(port, SkydiveOperation::Notices, input, CallKind::Looks).await?;
    for Notice { id, at, surface, text } in notices {
        let at = i64::try_from(at).map_err(PluginError::failed)?;
        let at = Timestamp::from_millisecond(at).map_err(PluginError::failed)?;
        port.tell_agent(id.clone(), at, surface, text).await?;
        let input = NotifiedInput { id: task.clone(), notice: id };
        page::run::<NotifiedResult, _>(port, SkydiveOperation::Notified, input, CallKind::Looks).await?;
    }
    Ok(())
}
