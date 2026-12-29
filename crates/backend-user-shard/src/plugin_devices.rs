//! What the server answers its `devices` plugin: what it keeps of the user's
//! devices, the user's Cloud, the runner's installers, pairing, revocation and
//! the user's port forwards.

use std::rc::Rc;

use garde::Validate as _;
use jush_backend_cloud::user_core::CloudOfCore as _;
use jush_backend_runners::install::install_commands;
use jush_core::Core;
use jush_core_store::conversation_index::RecordChange;
use jush_plugin_devices::server::{PairedDevice, Revoked, ToServer};
use jush_web_api_protocol::port_forwards::refusal;
use serde::Serialize;
use serde_json::Value;

use crate::devices::claims::{self, PairOptions};
use crate::devices::facts;
use crate::port_forwards;
use crate::server_starter::ServerCore as _;

/// Answers `message` of the plugin; a refusal says why in the words the agent
/// reads.
pub(crate) async fn answer(core: &Rc<Core>, message: ToServer) -> Result<Value, String> {
    Ok(match message {
        ToServer::Facts => encode(&facts(core).await.map_err(words)?),
        ToServer::Cloud => encode(&core.cloud_core().cloud_device().await.map_err(words)?.id),
        ToServer::Reach { conversation, device } => {
            core.device_core()
                .transition(&conversation, RecordChange::Reach(device).into())
                .await
                .map_err(words)?;
            Value::Null
        }
        ToServer::InstallCommands => {
            encode(&core.server_services().public_url.get().map(|backend| install_commands(backend.url())))
        }
        ToServer::Pair { code, replace, ephemeral, restricted } => {
            let options = PairOptions { replace, ephemeral, restricted };
            let paired = claims::claim(core.server_services(), core.user(), &code, options)
                .await
                .map_err(|refusal| claims::told_agent(&code, refusal))?;
            encode(&PairedDevice { id: paired.id, name: paired.name, restricted: paired.restricted })
        }
        ToServer::Revoke { device } => encode(&Revoked {
            projects: core.remove_device(device).await.map_err(words)?,
        }),
        ToServer::Forwards => encode(&port_forwards::port_forwards(core).await.map_err(words)?),
        ToServer::AddForward { patch } => {
            patch.validate().map_err(|report| refusal(&report))?;
            encode(&port_forwards::create(core, patch).await.map_err(words)?)
        }
        ToServer::RemoveForward { id } => {
            port_forwards::remove(core, id).await.map_err(words)?;
            Value::Null
        }
    })
}

fn encode(answer: &impl Serialize) -> Value {
    serde_json::to_value(answer).expect("an answer encodes as JSON")
}

fn words(error: impl std::fmt::Display) -> String {
    error.to_string()
}
