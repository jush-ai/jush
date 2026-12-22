//! What the core's own `jush` commands share: a handler that acts in the live
//! core, and how one fails.

use std::future::Future;
use std::rc::{Rc, Weak};

use futures_util::future::LocalBoxFuture;
use jush_device_interface::{Call, RpcError, RpcPort};

use crate::Core;

/// A handler over the live core, for the groups that act in it; a call after
/// the core closed fails.
pub(crate) fn verb<A, F, Fut>(
    core: Weak<Core>,
    run: F,
) -> impl Fn(Call<A>, RpcPort) -> LocalBoxFuture<'static, Result<u8, RpcError>>
where
    A: 'static,
    F: Fn(Rc<Core>, Call<A>, RpcPort) -> Fut + Clone + 'static,
    Fut: Future<Output = Result<u8, RpcError>> + 'static,
{
    move |call, port| {
        let core = core.upgrade();
        let run = run.clone();
        Box::pin(async move {
            let core =
                core.ok_or_else(|| RpcError::Failed("the backend is shutting down".into()))?;
            run(core, call, port).await
        })
    }
}

pub(crate) fn failed(error: impl ToString) -> RpcError {
    RpcError::Failed(error.to_string())
}

/// Arguments a handler refuses, such as a blank title: a usage error, which
/// the dispatcher tells with the leaf's usage, exit 2 (`crates/command-declarations/src/parse.rs`).
pub(crate) fn refused(message: impl ToString) -> RpcError {
    RpcError::Usage(message.to_string())
}
