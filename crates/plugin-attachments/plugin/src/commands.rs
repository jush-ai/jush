//! The `jush attachment` group: `upload` and `download`.

use jush_device_interface::{GroupBuilder, LeafBuilder, RpcInvocation};
use jush_plugin_interface::{CommandPlugin, Placement, PluginError, PluginPort, PortFailure, PortHandled, decode_args};
use jush_shared_types::output::{Cell, Table};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

const SUMMARY: &str = "Give the user files of this device as attachments of the conversation, which your messages show, and fetch the conversation's attachments as files.";

/// The group's entry in the model's capability index, with how a reply
/// delivers a file, which the model needs without asking for help first.
const ENTRY: &str = "Makes a device file an attachment of the conversation, or downloads one. Deliver a file as an attachment: `jush attachment upload`, then `<attachment id=\"a3\" />` on its own line; a medium a tool result showed you has its `attachment_id` already.";

const UPLOAD_SUMMARY: &str = "Copy files into the conversation as attachments a1, a2, ..., each kept as it is now, whatever later becomes of the file, and print each one's number. Deliver one in your reply as <attachment id=\"a3\" /> on a line of its own, not also a link to its path: an image shows, a video and audio play, and any other file is a card the user opens. Returns no medium; jush file view shows you a file.";

const DOWNLOAD_SUMMARY: &str = "Write attachments of the conversation, such as a file the user sent as <attachment id=\"a7\" ... />, into the current directory, or the one --dir names, under their names, and print each one's path. A file never replaces another: it takes the first free name, and the same file already there is that file.";

/// The input of `jush attachment upload`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UploadArgs {
    /// Files to upload, relative to the current directory or absolute
    #[schemars(length(min = 1))]
    path: Vec<String>,
}

/// An attachment of `jush attachment upload --json`, which lists them in
/// the order of their paths.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct UploadedAttachment {
    /// Its number, such as `a3`.
    id: String,
    /// The path as it was given.
    path: String,
    media_type: String,
    /// In bytes.
    size: u64,
}

/// The input of `jush attachment download`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DownloadArgs {
    /// Attachments to download, such as a7
    #[schemars(length(min = 1))]
    id: Vec<String>,
    /// Directory to write them into, relative to the current directory or
    /// absolute; the current directory when omitted
    dir: Option<String>,
}

/// An attachment of `jush attachment download --json`, which lists them in
/// the order of their numbers as given.
#[derive(Serialize, JsonSchema)]
struct DownloadedAttachment {
    /// Its number, such as `a7`.
    id: String,
    /// Where it was written, as the directory was given joined with its
    /// name.
    path: String,
}

/// The plugin's commands: the `jush attachment` group.
pub(crate) fn commands() -> CommandPlugin {
    CommandPlugin::new(Placement::Jush, vec![attachment_group()]).expect("the attachment group is a valid declaration")
}

fn attachment_group() -> GroupBuilder {
    GroupBuilder::new("attachment", SUMMARY)
        .index_entry(ENTRY)
        .leaf(
            LeafBuilder::rpc("upload", UPLOAD_SUMMARY)
                .input::<UploadArgs>()
                .positionals(["path"])
                .json_output::<Vec<UploadedAttachment>>()
                .output("a table of the files uploaded: each one's attachment id, such as a3, its media type, size and path")
                .failure("a file that cannot be uploaded writes its path and why to stderr; the others are still uploaded, and the command exits 1")
                .bind(PortHandled),
        )
        .leaf(
            LeafBuilder::rpc("download", DOWNLOAD_SUMMARY)
                .input::<DownloadArgs>()
                .positionals(["id"])
                .json_output::<Vec<DownloadedAttachment>>()
                .output("a table of the attachments written: each one's id and path")
                .failure("an attachment that cannot be written writes its id and why to stderr; the others are still written, and the command exits 1")
                .bind(PortHandled),
        )
}

/// Runs the leaf `invocation` names, which [`CommandPlugin::check`] passed.
pub(crate) async fn run(invocation: RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    // A cancellation also ends the port message under way, and that failure
    // is no word for the user, so the cancellation is looked at first.
    tokio::select! {
        biased;
        () = port.cancelled() => Ok(130),
        code = answer(&invocation, port) => code,
    }
}

async fn answer(invocation: &RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    match invocation.path.last().map(String::as_str).unwrap_or_default() {
        "upload" => upload(invocation, port).await,
        "download" => download(invocation, port).await,
        leaf => Err(PluginError::failed(format!("the plugin has no command \"{leaf}\""))),
    }
}

async fn upload(invocation: &RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let UploadArgs { path: paths } = decode_args(invocation)?;
    let mut uploaded = Vec::new();
    let mut failed = false;
    for path in paths {
        match port.attach_file(&path).await {
            Ok(attachment) => uploaded.push(UploadedAttachment {
                id: attachment.id,
                path,
                media_type: attachment.media_type,
                size: attachment.size,
            }),
            Err(failure) => {
                failed = true;
                refused(invocation, port, &path, failure).await?;
            }
        }
    }
    let mut table = Table::new(["id", "media type", "size (bytes)", "path"]);
    for attachment in &uploaded {
        table.row::<Cell>([
            attachment.id.as_str().into(),
            attachment.media_type.as_str().into(),
            attachment.size.into(),
            attachment.path.as_str().into(),
        ]);
    }
    print(invocation, port, &uploaded, &table).await?;
    Ok(u8::from(failed))
}

async fn download(invocation: &RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let DownloadArgs { id: ids, dir } = decode_args(invocation)?;
    let directory = dir.as_deref().unwrap_or(".");
    let mut written = Vec::new();
    let mut failed = false;
    for id in ids {
        match port.save_attachment(&id, directory).await {
            Ok(path) => written.push(DownloadedAttachment { id, path }),
            Err(failure) => {
                failed = true;
                refused(invocation, port, &id, failure).await?;
            }
        }
    }
    let mut table = Table::new(["id", "path"]);
    for attachment in &written {
        table.row::<Cell>([attachment.id.as_str().into(), attachment.path.as_str().into()]);
    }
    print(invocation, port, &written, &table).await?;
    Ok(u8::from(failed))
}

/// Tells why `named`, a path or an attachment, was refused, so the command
/// goes on with the next; a port that no longer answers ends the command.
async fn refused(invocation: &RpcInvocation, port: &PluginPort, named: &str, failure: PortFailure) -> Result<(), PluginError> {
    let PortFailure::Refused(refusal) = failure else {
        return Err(failure.into());
    };
    port.rpc().stderr(format!("jush {}: {named}: {refusal}\n", invocation.path.join(" "))).await?;
    Ok(())
}

/// Prints `listed` as the command's `--json`, or as `table`.
async fn print(invocation: &RpcInvocation, port: &PluginPort, listed: &impl Serialize, table: &Table) -> Result<(), PluginError> {
    let printed = match invocation.json {
        true => format!("{}\n", serde_json::to_string(listed).map_err(PluginError::failed)?),
        false => table.render(),
    };
    port.rpc().stdout(printed).await?;
    Ok(())
}
