//! What a client is told of a transcript's blocks.
//!
//! A `shell` call is the one tool call a transcript holds: its title is its
//! description, its content the script, the files it changed as diffs and what
//! it printed, and its kind what the script does.

use agent_client_protocol_schema::v1::{
    ContentBlock, Diff, ImageContent, ResourceLink, TextContent, ToolCall, ToolCallContent,
    ToolCallLocation, ToolCallStatus as Status, ToolKind,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jush_agent_tools::SHELL;
use jush_backend_blobs::blobs::UserBlobs;
use jush_conversation_lane_protocol::ShellStatus;
use jush_shared_types::{
    EditKind, EditedFile, MediaSource, ShellViewStatus, ToolCallBlock, ToolCallStatus,
    ToolResultContentBlock, ToolView, UserContentBlock,
};
use serde::Deserialize;

use super::{Gone, blocking};

/// What of a `shell` call's input the client is told.
#[derive(Default, Deserialize)]
struct Input {
    #[serde(default)]
    description: String,
    #[serde(default)]
    script: String,
}

/// The files the call changed, once its command exited.
pub(super) fn files(call: &ToolCallBlock) -> &[EditedFile] {
    match &call.view {
        Some(ToolView::Shell(view)) => view.files.as_deref().unwrap_or_default(),
        _ => &[],
    }
}

/// The call as the client is told it, with `diffs` of the files it changed
/// and, while its command runs, what `running` shows of it.
pub(super) fn tool_call(call: &ToolCallBlock, running: Option<&ShellStatus>, diffs: Vec<Diff>) -> ToolCall {
    // An input the model wrote wrong is no JSON, and then has neither.
    let input: Input = serde_json::from_str(&call.input).unwrap_or_default();
    let title = [&input.description, &input.script]
        .into_iter()
        .filter_map(|text| text.lines().next())
        .find(|line| !line.trim().is_empty())
        .unwrap_or(&call.tool_name)
        .to_owned();
    let files = files(call);
    let kind = if !files.is_empty() {
        ToolKind::Edit
    } else if call.tool_name == SHELL {
        script_kind(&input.script)
    } else {
        ToolKind::Other
    };
    let mut content = Vec::new();
    if !input.script.is_empty() {
        content.push(text(fenced("sh", &input.script)));
    }
    content.extend(diffs.into_iter().map(ToolCallContent::Diff));
    let output = output(call, running);
    if !output.is_empty() {
        content.push(text(fenced("", &output)));
    }
    ToolCall::new(call.id.as_str().to_owned(), title)
        .kind(kind)
        .status(match call.status {
            ToolCallStatus::Executing => Status::InProgress,
            ToolCallStatus::Completed => Status::Completed,
            ToolCallStatus::Error => Status::Failed,
        })
        .content(content)
        .locations(files.iter().map(|file| ToolCallLocation::new(file.path.as_str())).collect())
        .raw_input(serde_json::from_str::<serde_json::Value>(&call.input).ok())
}

fn text(text: String) -> ToolCallContent {
    ToolCallContent::from(ContentBlock::Text(TextContent::new(text)))
}

/// `body` in a Markdown code block of `language`, whose fence is longer than
/// any run of backticks in it.
fn fenced(language: &str, body: &str) -> String {
    let longest = body
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or(0);
    let fence = "`".repeat((longest + 1).max(3));
    let end = if body.ends_with('\n') { "" } else { "\n" };
    format!("{fence}{language}\n{body}{end}{fence}")
}

/// What the call printed: its command's output as it runs, else as the call
/// stored it; for a call with no command, its result's text.
fn output(call: &ToolCallBlock, running: Option<&ShellStatus>) -> String {
    let view = match &call.view {
        Some(ToolView::Shell(view)) => Some(view),
        _ => None,
    };
    // A command that ran on past its call is shown by its live view.
    if let Some(running) = running
        && view.is_none_or(|view| view.status == ShellViewStatus::Running)
    {
        return running.command().tail.clone();
    }
    let printed: String = view
        .into_iter()
        .flat_map(|view| &view.chunks)
        .map(|chunk| chunk.text.as_str())
        .collect();
    if !printed.is_empty() || (view.is_some() && call.status != ToolCallStatus::Error) {
        return printed;
    }
    call.output
        .iter()
        .filter_map(|part| match part {
            ToolResultContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// What a `shell` call's script does, when it is one command whose name says
/// it; any other script executes.
fn script_kind(script: &str) -> ToolKind {
    let script = script.trim();
    // A script of several commands, or one that writes, is not one of these.
    let compound = ['\n', ';', '&', '>', '<', '`'].iter().any(|mark| script.contains(*mark))
        || script.contains("$(");
    if compound {
        return ToolKind::Execute;
    }
    // A pipeline does what its first command does.
    let mut words = script.split('|').next().unwrap_or_default().split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (Some("cat" | "head" | "tail" | "ls"), _, _) | (Some("jush"), Some("file"), Some("view")) => ToolKind::Read,
        (Some("grep" | "rg" | "find" | "fd"), _, _) | (Some("jush"), Some("web"), Some("search")) => ToolKind::Search,
        (Some("curl" | "wget"), _, _) | (Some("jush"), Some("web"), Some("fetch")) => ToolKind::Fetch,
        _ => ToolKind::Execute,
    }
}

/// The diff of each file the call changed, from the file before its first
/// edit to the file after its last: none for a file without stored copies,
/// whose sides are not text, or that was only removed or renamed.
pub(super) async fn diffs(blobs: &UserBlobs, files: &[EditedFile]) -> Result<Vec<Diff>, Gone> {
    let mut diffs = Vec::new();
    for file in files {
        let (Some(first), Some(last)) = (
            file.edits.first().and_then(|edit| edit.copies.as_ref()),
            file.edits.last().and_then(|edit| edit.copies.as_ref()),
        ) else {
            continue;
        };
        let (Some(original), Some(modified)) = (
            blob_text(blobs, &first.original).await?,
            blob_text(blobs, &last.modified).await?,
        ) else {
            continue;
        };
        let original = (file.kind != EditKind::Added).then_some(original);
        diffs.push(Diff::new(file.path.as_str(), modified).old_text(original));
    }
    Ok(diffs)
}

/// The text of the blob `blob`; none when it cannot be read or is no text,
/// which is logged.
async fn blob_text(blobs: &UserBlobs, blob: &jush_shared_types::BlobRef) -> Result<Option<String>, Gone> {
    let Some(bytes) = blob_bytes(blobs, blob).await else {
        return Ok(None);
    };
    // A whole file is checked and copied on the blocking pool.
    blocking(move || String::from_utf8(bytes.to_vec()).ok()).await
}

async fn blob_bytes(blobs: &UserBlobs, blob: &jush_shared_types::BlobRef) -> Option<bytes::Bytes> {
    match blobs.get(blob).await {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::warn!(event = "acp.blob_unread", %blob, error = &error as &dyn std::error::Error, "a blob a session shows was not read");
            None
        }
    }
}

/// A message's content as the client is shown it: its text, its images with
/// their bytes, and its files by name.
pub(super) async fn user_content(blobs: &UserBlobs, content: &[UserContentBlock]) -> Result<Vec<ContentBlock>, Gone> {
    let mut shown = Vec::new();
    for part in content {
        match part {
            UserContentBlock::Text { text } => shown.push(ContentBlock::Text(TextContent::new(text.as_str()))),
            UserContentBlock::Reference { reference } => {
                shown.push(ContentBlock::Text(TextContent::new(reference.as_str())));
            }
            UserContentBlock::Image {
                source: MediaSource::Ref { r#ref, media_type, .. },
            } => {
                if let Some(bytes) = blob_bytes(blobs, r#ref).await {
                    let data = blocking(move || STANDARD.encode(bytes)).await?;
                    shown.push(ContentBlock::Image(ImageContent::new(data, media_type.as_str())));
                }
            }
            // An image a message holds is shown itself, not also as its file.
            UserContentBlock::Attachment(file) if !file.media_type.starts_with("image/") => {
                let link = ResourceLink::new(file.name.as_str(), file.name.as_str()).mime_type(file.media_type.clone());
                shown.push(ContentBlock::ResourceLink(link));
            }
            _ => {}
        }
    }
    Ok(shown)
}
