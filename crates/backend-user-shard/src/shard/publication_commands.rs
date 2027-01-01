//! The product's `jush publish` group (`publications.rs`).
//!
//! An agent puts files at an address and brings an earlier version back. It
//! neither deletes a publication nor makes its address anew, which nothing
//! undoes: the user does both in Settings › Published.

use std::collections::HashMap;
use std::rc::{Rc, Weak};

use jush_backend_database::publications::{PublicationRecord, PublicationVersion, Published, PublishedFile};
use jush_backend_device_access::device_commands::conversation_of;
use jush_device_interface::{Call, GroupBuilder, LeafBuilder, RpcError, RpcPort, TypedRpc};
use jush_shared_types::html_view_media_type;
use jush_shared_types::output::{Cell, Table, note};
use jush_web_api_protocol::ids::DeviceId;
use jush_web_api_protocol::publications::{PublicationDto, PublicationVersionDto};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::Shard;
use super::publications::{PublicationError, address, entry, version_dto};
use crate::conversation::organize::{failed, refused, verb};

/// The longest name, in characters: it is one part of an address.
const NAME_MAX: usize = 48;

/// What a directory holds that nobody means to publish: what a tool makes
/// again, or what belongs to one machine or holds its secrets.
const LEFT_OUT: [&str; 7] = [".DS_Store", ".env", ".git", ".venv", "Thumbs.db", "__pycache__", "node_modules"];

const SUMMARY: &str = "Static files at an address that stays: publish a file or a directory, list what is published, and bring an earlier version back. Whoever has an address reads it without signing in, a program too. The user deletes a publication or gives it a new address in Settings › Published.";

/// The group's entry in the model's capability index.
const ENTRY: &str = "Publishes a file or a directory of static files, such as a feed, JSON or a built web page, at an address that stays as its files change and that programs can read.";

const PUT_SUMMARY: &str = "Publish a file or a directory as --name and print its address. A name published before gets its next version at the same address, all files at once. Anyone with the address reads the files as they are, so publish nothing secret. An HTML page runs its scripts in a sandbox without cookies, localStorage, IndexedDB or service workers; link its files by relative URLs, and route in the hash. A directory's address opens its index.html.";

/// The input of `put`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PutArgs {
    /// The file, or the directory whose files to publish
    path: String,
    /// What it is published as, which its address holds: lowercase letters, digits and hyphens
    #[schemars(length(min = 1, max = NAME_MAX))]
    name: String,
    /// The media type of a single file, such as application/rss+xml; its extension says it otherwise
    #[serde(rename = "type")]
    media_type: Option<String>,
}

/// The input of `list`, which takes none.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

/// The input of `history`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NameArgs {
    /// The publication, by name
    name: String,
}

/// The input of `restore`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RestoreArgs {
    /// The version, such as news@4
    version: String,
}

/// `put --json` and `restore --json`.
#[derive(Serialize, JsonSchema)]
struct PutAnswer {
    name: String,
    url: String,
    version: u32,
    /// Whether there is a new version; false when the files are the same.
    changed: bool,
}

/// The `publish` group, whose handlers act in `shard`.
pub(crate) fn publish_group(shard: Weak<Shard>) -> GroupBuilder {
    GroupBuilder::new("publish", SUMMARY)
        .index_entry(ENTRY)
        .leaf(
            LeafBuilder::rpc("put", PUT_SUMMARY)
                .input::<PutArgs>()
                .positionals(["path"])
                .json_output::<PutAnswer>()
                .success_output("the version and its address; on stderr, what was left out, such as .git")
                .bind(TypedRpc::new(verb(shard.clone(), put))),
        )
        .leaf(
            LeafBuilder::rpc("list", "List the user's publications: each one's name, version in use, when it was published, its files and bytes, and its address.")
                .input::<NoArgs>()
                .json_output::<Vec<PublicationDto>>()
                .bind(TypedRpc::new(verb(shard.clone(), list))),
        )
        .leaf(
            LeafBuilder::rpc("history", "List a publication's versions, newest first. A replaced version is kept for 30 days.")
                .input::<NameArgs>()
                .positionals(["name"])
                .json_output::<Vec<PublicationVersionDto>>()
                .bind(TypedRpc::new(verb(shard.clone(), history))),
        )
        .leaf(
            LeafBuilder::rpc("restore", "Publish the files of an earlier version, such as news@4, again as the newest.")
                .input::<RestoreArgs>()
                .positionals(["version"])
                .json_output::<PutAnswer>()
                .bind(TypedRpc::new(verb(shard, restore))),
        )
}

/// Refuses what cannot be one part of an address as it is.
fn check_name(name: &str) -> Result<(), RpcError> {
    let inner = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    if name.is_empty() || name.len() > NAME_MAX || !name.chars().all(inner) || name.starts_with('-') || name.ends_with('-') {
        return Err(refused(format!(
            "--name {name:?}: use 1 to {NAME_MAX} lowercase letters, digits and hyphens, with no hyphen at either end"
        )));
    }
    Ok(())
}

/// Whether `value` is one media type, `type/subtype` with any parameters, in
/// the characters RFC 9110 allows. What a browser reads any other way never
/// reaches a header.
fn is_media_type(value: &str) -> bool {
    let token = |text: &str| {
        !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
    };
    let mut parts = value.split(';');
    let essence = parts.next().and_then(|essence| essence.split_once('/'));
    essence.is_some_and(|(kind, subtype)| token(kind) && token(subtype))
        && parts.all(|parameter| {
            parameter
                .trim_start_matches(' ')
                .split_once('=')
                .is_some_and(|(name, value)| token(name) && token(value))
        })
}

/// The media type of the file at `path`, by its extension.
fn media_type_of(path: &str) -> String {
    if let Some(known) = html_view_media_type(path) {
        return match known {
            "text/markdown" => "text/markdown; charset=utf-8".to_owned(),
            known => known.to_owned(),
        };
    }
    let guessed = mime_guess::from_path(path).first_or_octet_stream();
    match guessed.type_() {
        mime_guess::mime::TEXT => format!("{}; charset=utf-8", guessed.essence_str()),
        _ => guessed.essence_str().to_owned(),
    }
}

/// Whether the service worker of a page opened before publications were
/// known would keep the file as the app's own page: HTML at an address
/// without an extension (`packages/web/src/offline/service-worker.ts`).
fn passes_for_the_app(file: &PublishedFile) -> bool {
    let name = file.path.rsplit('/').next().unwrap_or_default();
    !name.contains('.') && file.media_type.to_ascii_lowercase().starts_with("text/html")
}

async fn put(shard: Rc<Shard>, call: Call<PutArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let Call { args, invocation } = call;
    let conversation = conversation_of(&invocation)?;
    check_name(&args.name)?;
    if let Some(media_type) = &args.media_type
        && !is_media_type(media_type)
    {
        return Err(refused(format!("--type {media_type:?} is no media type, such as application/rss+xml")));
    }
    let device = DeviceId::try_from(invocation.device.as_str())
        .map_err(|_| failed(format!("{}: names no device", invocation.device)))?;
    let except = LEFT_OUT.map(str::to_owned);
    let read = shard
        .device_shard()
        .read_named_files(&conversation, &device, &invocation.cwd, &args.path, &except, &port.cancellation())
        .await
        .map_err(failed)?;
    if args.media_type.is_some() && !read.single {
        return Err(refused("--type is for a single file; the files of a directory have the types of their extensions"));
    }
    if read.files.is_empty() {
        return Err(failed(format!("{} holds no file to publish", args.path)));
    }
    let files: Vec<PublishedFile> = read
        .files
        .into_iter()
        .map(|(file, size)| PublishedFile {
            media_type: args.media_type.clone().unwrap_or_else(|| media_type_of(&file.path)),
            path: file.path,
            blob: file.blob,
            size,
        })
        .collect();
    if let Some(file) = files.iter().find(|file| passes_for_the_app(file)) {
        return Err(refused(format!("{}: give an HTML file the extension .html", file.path)));
    }
    let command = invocation.path.join(" ");
    if !read.left_out.is_empty() {
        port.stderr(note(&command, &format!("left out {}", read.left_out.join(", ")))).await?;
    }
    if entry(&files).is_none() {
        port.stderr(note(&command, "there is no index.html, so only the addresses of its files open")).await?;
    }
    let published = shard.publish(args.name, files, conversation).await.map_err(failed)?;
    answer(&shard, published, invocation.json, &port).await
}

/// How many files of `now` are new or different from `before`'s, and how many
/// of `before`'s are gone.
fn changed(before: &PublicationVersion, now: &PublicationVersion) -> usize {
    let mut old: HashMap<&str, &PublishedFile> = before.files.iter().map(|file| (file.path.as_str(), file)).collect();
    let new = now.files.iter().filter(|file| old.remove(file.path.as_str()) != Some(*file)).count();
    new + old.len()
}

fn files(count: usize) -> String {
    if count == 1 { "1 file".to_owned() } else { format!("{count} files") }
}

async fn answer(shard: &Shard, published: Published, json: bool, port: &RpcPort) -> Result<u8, RpcError> {
    let (publication, said) = match &published {
        Published::New { publication, before } => {
            let what = match before {
                Some(before) => format!("{} changed", files(changed(before, &publication.current))),
                None => {
                    let size: u64 = publication.current.files.iter().map(|file| file.size).sum();
                    format!("{}, {size} bytes", files(publication.current.files.len()))
                }
            };
            (publication, format!("is published: {what}"))
        }
        Published::Unchanged(publication) => (publication, "has these files already; nothing changed".to_owned()),
    };
    let url = address(shard.services(), publication);
    let version = publication.current.number;
    let printed = if json {
        let changed = matches!(published, Published::New { .. });
        let answer = PutAnswer { name: publication.name.clone(), url, version, changed };
        format!("{}\n", serde_json::to_string(&answer).map_err(failed)?)
    } else {
        format!("{}@{version} {said}\n{url}\n", publication.name)
    };
    port.stdout(printed).await?;
    Ok(0)
}

async fn list(shard: Rc<Shard>, call: Call<NoArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let publications = shard.publication_list().await.map_err(failed)?;
    let printed = if call.invocation.json {
        format!("{}\n", serde_json::to_string(&publications).map_err(failed)?)
    } else {
        let mut table = Table::new(["name", "version", "published", "files", "size (bytes)", "address"]);
        for publication in &publications {
            let current = &publication.current;
            table.row::<Cell>([
                publication.name.as_str().into(),
                current.number.into(),
                current.published_at.into(),
                current.files.into(),
                current.size.into(),
                publication.url.as_str().into(),
            ]);
        }
        table.render()
    };
    port.stdout(printed).await?;
    Ok(0)
}

/// The user's publication `name`, or the refusal that names it.
async fn named(shard: &Shard, name: &str) -> Result<PublicationRecord, RpcError> {
    let found = shard
        .services()
        .control
        .publication_named(shard.user().clone(), name.to_owned())
        .await
        .map_err(failed)?;
    found.ok_or_else(|| failed(format!("nothing is published as {name:?}; jush publish list shows what is")))
}

async fn history(shard: Rc<Shard>, call: Call<NameArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let publication = named(&shard, &call.args.name).await?;
    let versions = shard
        .services()
        .control
        .publication_versions(shard.user().clone(), publication.id)
        .await
        .map_err(failed)?;
    let versions: Vec<PublicationVersionDto> = versions.iter().map(version_dto).collect();
    let printed = if call.invocation.json {
        format!("{}\n", serde_json::to_string(&versions).map_err(failed)?)
    } else {
        let mut table = Table::new(["version", "published", "files", "size (bytes)", "restores", "conversation"]);
        for version in &versions {
            table.row::<Cell>([
                version.number.into(),
                version.published_at.into(),
                version.files.into(),
                version.size.into(),
                version.restores.map(|number| number.to_string()).unwrap_or_default().into(),
                version.conversation.as_ref().map(|id| id.as_str().to_owned()).unwrap_or_default().into(),
            ]);
        }
        table.render()
    };
    port.stdout(printed).await?;
    Ok(0)
}

async fn restore(shard: Rc<Shard>, call: Call<RestoreArgs>, port: RpcPort) -> Result<u8, RpcError> {
    let conversation = conversation_of(&call.invocation)?;
    let version = &call.args.version;
    let Some((name, number)) = version.rsplit_once('@').and_then(|(name, number)| Some((name, number.parse().ok()?)))
    else {
        return Err(refused(format!("{version:?}: name a version as news@4")));
    };
    let publication = named(&shard, name).await?;
    let published = shard.restore_version(publication.id, number, Some(conversation)).await.map_err(|error| match error {
        PublicationError::NoVersion(_) => failed(format!("{name} has no version {number}; jush publish history {name} lists them")),
        error => failed(error),
    })?;
    answer(&shard, published, call.invocation.json, &port).await
}
