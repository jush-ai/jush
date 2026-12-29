//! A script that a plugin's command runs on a device, with the command's own
//! pipes (`PortMessage::RunOn`), as `jush device shell` of Jush's server does.
//!
//! The script runs as one job on the device, which carries its invoking job's
//! command context, caller and commands. Its standard output is the calling
//! command's, and so is its standard input unless the plugin says the script
//! came from there. The relayed pipes' far ends become the job's device, so
//! the bytes flow between the two devices through the core's pipes, never
//! through a runner socket or the plugin, and move to the two runners' direct
//! channel when they may talk directly. Like the agent's own jobs, its
//! admission installs the plugins' device directories there before it starts
//! and tells the core when it ended.
//!
//! The conversation reaches the device from then on, so it lets go of what
//! the job leaves there as it is released, and a leave of the device stops
//! the job.

use std::collections::BTreeMap;
use std::rc::Rc;

use jush_core_store::conversation_index::RecordChange;
use jush_core_store::devices::DeviceRecord;
use jush_device_interface::{ProcessEnd, RpcInvocation, RpcPort};
use jush_runner_client::{JobEnd, JobStart, Pipe, RemoteJob, Withdrawal};
use jush_runner_protocol::pairs::PairRoute;
use jush_shared_types::StreamKind;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};
use tokio_util::sync::CancellationToken;

use crate::DeviceCore;
use crate::access::JobAgent;

/// Runs `script` on `device`, starting in `directory` there or in its home,
/// for the command `invocation` of `conversation`, with the command's standard
/// output, and its standard input while `streams_stdin`. Answers the script's
/// exit status, or why it did not run or end, in the words the plugin's
/// caller reads.
pub async fn run_on(
    core: &dyn DeviceCore,
    conversation: &ConversationId,
    device: DeviceRecord,
    directory: Option<String>,
    script: String,
    streams_stdin: bool,
    invocation: &RpcInvocation,
    port: &RpcPort,
) -> Result<u8, String> {
    let primary = core
        .owned_conversation(conversation)
        .await
        .map_err(|error| error.to_string())?
        .target
        .device;
    if primary != device.id {
        core
            .transition(conversation, RecordChange::Reach(device.id.clone()).into())
            .await
            .map_err(|refusal| format!("{}: {refusal}", device.name))?;
    }
    run_on_device(core, conversation, &device, directory, script, streams_stdin, invocation, port).await
}

/// Runs `script` as one job on `target` through the conversation's device
/// access, with the calling command's standard output, and its standard
/// input when `streams_stdin` says the script did not come from there.
async fn run_on_device(
    core: &dyn DeviceCore,
    conversation: &ConversationId,
    target: &DeviceRecord,
    directory: Option<String>,
    script: String,
    streams_stdin: bool,
    invocation: &RpcInvocation,
    port: &RpcPort,
) -> Result<u8, String> {
    let node = invocation
        .caller
        .as_ref()
        .map(|caller| caller.node.as_str())
        .ok_or("device shell runs for an agent")?;
    let commands = core.commands().selection_of(node, conversation);
    let relayed = invocation
        .pipes
        .as_ref()
        .ok_or("cross-device execution requires a machine job")?;
    let stdout = core
        .pipes()
        .pipe(&relayed.stdout)
        .ok_or("the command's standard output is gone")?;
    let stdin = match relayed.stdin.as_ref().filter(|_| streams_stdin) {
        Some(id) => Some(
            core
                .pipes()
                .pipe(id)
                .ok_or("the command's standard input is gone")?,
        ),
        None => None,
    };
    let device = target.id.as_str();
    if let Some(stdin) = &stdin {
        stdin.sink_to(device, &target.name).map_err(|error| error.to_string())?;
    }
    stdout
        .source_from(device, &target.name)
        .map_err(|error| error.to_string())?;
    // Between two devices whose runners may talk directly, the bytes move to
    // their direct channel once it is up.
    if invocation.device != device {
        let route = pair_route(core, &invocation.device, device).await?;
        if route != PairRoute::Relay {
            stdout.may_go_direct(route);
            if let Some(stdin) = &stdin {
                stdin.may_go_direct(route);
            }
        }
    }
    let withdrawal = Rc::new(Withdrawal::default());
    // The admission's waits end with the call.
    let cancel = CancellationToken::new();
    core.tasks().spawn_local({
        let port = port.clone();
        let cancel = cancel.clone();
        async move {
            port.cancelled().await;
            cancel.cancel();
        }
    });
    let ran = core
        .with_device(conversation, Some(&target.id), &cancel, async |admitted| {
            if port.is_cancelled() {
                return Ok(None);
            }
            if !admitted.device.online() {
                // The primary device, admitted while its runner is away,
                // answers with its offline error as an attached one is
                // refused with it.
                return Err(match core.store().device(target.id.clone()).await {
                    Ok(Some(record)) => core.offline(&record).message,
                    _ => format!("{} is offline", target.name),
                });
            }
            // Its home is known once its runner connected.
            let Some(cwd) = directory.or_else(|| admitted.home.clone()) else {
                return Err(format!("{}: its home directory is not known yet", target.name));
            };
            // A leave of its device ends it, as it ends the root's jobs
            // there.
            let _held = core
                .conversations()
                .slot(conversation)
                .hold_job(target.id.clone(), JobAgent::Following, None, withdrawal.clone());
            // A leave of the device that committed since the admission ends
            // the call here, before the job starts.
            core
                .reaches(conversation, &target.id, &withdrawal)
                .await
                .map_err(|error| error.message)?;
            core.check_installed(&target.id);
            let start = JobStart {
                invoking_job: Some(invocation.job_id.clone()),
                id: jush_runner_client::RemoteDevice::job_id(),
                script,
                cwd,
                env: BTreeMap::new(),
                context: invocation.context.clone(),
                // No result attaches the far job's media: its stdout is the
                // calling command's.
                viewable: None,
                caller: invocation.caller.clone(),
                commands,
                stdin: stdin.as_ref().map(Pipe::wire_ref),
                stdout: Some(stdout.wire_ref()),
                // The far job stops as the call that started it does.
                stop: cancel.clone(),
            };
            let job = admitted
                .device
                .start_job(start)
                .await
                .map_err(|error| error.message)?;
            let ending = async {
                tokio::select! {
                    end = job.end() => end,
                    () = port.cancelled() => {
                        stop(&job, &stdout, stdin.as_ref(), "command aborted", "the device's runner went away while the command ran").await
                    }
                    // Nobody reads what it writes any more, so it does not
                    // run on unseen; a caller that comes back reads why.
                    () = gone(core, &invocation.device) => {
                        tracing::info!(
                            event = "device_shell.caller_lost",
                            device_id = %target.id,
                            caller = invocation.device.as_str(),
                            "a device shell's far job stopped: its calling device went away"
                        );
                        let reason = format!("the script on {} was stopped: this device was away too long", target.name);
                        stop(&job, &stdout, stdin.as_ref(), &reason, &reason).await
                    }
                    // A far device that goes silent, with no connection
                    // that breaks, ends the call too.
                    () = gone(core, target.id.as_str()) => {
                        let reason = format!("{} went away while the script ran", target.name);
                        stop(&job, &stdout, stdin.as_ref(), &reason, &reason).await
                    }
                    reason = withdrawal.asked() => {
                        stdout.fail(&reason);
                        if let Some(stdin) = &stdin {
                            stdin.fail(&reason);
                        }
                        job.stop_unless_away(&reason).await
                    }
                }
            };
            // The far job's view carries the first bytes of its standard
            // error; its standard output is the pipe. A message without bytes
            // says only that the stream grows.
            let view = async {
                while let Some(output) = job.next_output().await {
                    if output.stream == StreamKind::Stderr && !output.bytes.is_empty() {
                        // A caller that went away reads nothing more.
                        let _ = port.stderr(output.bytes).await;
                    }
                }
            };
            let (end, ()) = tokio::join!(ending, view);
            // Bash never took its pipes: they end here, or the calling
            // command would read them until their arrival deadline.
            if matches!(end.status, ProcessEnd::NotStarted(_)) {
                stdout.fail("the script did not start");
                if let Some(stdin) = &stdin {
                    stdin.fail("the script did not start");
                }
            }
            // The end and the output are read, stopped or not: the runner
            // may remove the job's directory.
            job.release().await;
            Ok(Some(end))
        })
        .await
        .map_err(|error| error.to_string())
        .and_then(|ran| ran);
    // A far job that never started never takes its pipes: they end with
    // why, or the calling command would read them until their arrival
    // deadline.
    let ran = ran.inspect_err(|reason| {
        stdout.fail(reason);
        if let Some(stdin) = &stdin {
            stdin.fail(reason);
        }
    })?;
    // Stopped before it started.
    let Some(ran) = ran else {
        return Ok(130);
    };
    // The conversation left its device: the caller reads why as the call's failure.
    if let Some(reason) = withdrawal.reason() {
        return Err(reason);
    }
    match ran.status {
        ProcessEnd::NotStarted(error) => {
            let detail = error
                .detail
                .map(|detail| format!(" — {detail}"))
                .unwrap_or_default();
            // Bash could not run the script at all: 127, as a shell answers.
            // A caller that went away reads nothing more.
            let _ = port
                .stderr(format!(
                    "{}: {}{detail}\n",
                    invocation.path.join(" "),
                    error.kind
                ))
                .await;
            Ok(127)
        }
        _ if port.is_cancelled() => Ok(130),
        ProcessEnd::Exited(code) => Ok(u8::try_from(code).unwrap_or(1)),
        ProcessEnd::Signalled(_) => Ok(1),
        ProcessEnd::Lost(reason) => Err(reason),
    }
}

/// Resolves once `device` is away and did not come back within the wait its
/// runner gets after a dropped connection, so a blip of the network ends
/// nothing; never for a device that is no id. A connection that is closing
/// ends first, so its close is not read as the device gone before its wait
/// began.
async fn gone(core: &dyn DeviceCore, device: &str) {
    let Ok(device) = DeviceId::try_from(device.to_owned()) else {
        return std::future::pending().await;
    };
    loop {
        core.devices().until_away(&device).await;
        core.devices().settled(&device).await;
        if !core.devices().reached(&device).await {
            return;
        }
    }
}

/// Stops the far job as a stop does (`RemoteJob::stop`), except that a runner
/// that is away ends it as lost with `lost`: the call has to end, and its
/// caller reads why. Its pipes fail with `reason`.
async fn stop(job: &RemoteJob, stdout: &Pipe, stdin: Option<&Pipe>, reason: &str, lost: &str) -> JobEnd {
    stdout.fail(reason);
    if let Some(stdin) = stdin {
        stdin.fail(reason);
    }
    job.stop_unless_away(lost).await
}



/// How the runners of devices `one` and `other` may talk; through the relay
/// only when either is gone.
async fn pair_route(core: &dyn DeviceCore, one: &str, other: &str) -> Result<PairRoute, String> {
    let devices = core.store().devices().await.map_err(|error| error.to_string())?;
    let find = |id: &str| devices.iter().find(|device| device.id.as_str() == id);
    Ok(find(one)
        .zip(find(other))
        .map_or(PairRoute::Relay, |(one, other)| one.pair_route(other)))
}
