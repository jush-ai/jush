//! The skills Jush keeps for the user, with every version.
//!
//! ```text
//!   saved/<id>                 the skill: its place, whether it is on, and
//!                              the version in use, whole
//!   versions/<id>/<number>     each earlier version, written once
//! ```
//!
//! - The version in use is always the newest. A change of the files makes the
//!   next one, and bringing an old version back makes the next one with its
//!   files, so a number always names the same files.
//! - One transaction moves the version in use to a value of its own and puts
//!   the new one in its place. No version is lost or written twice, whatever
//!   stops the backend.
//! - Each value names the blobs of its version's files, which keeps them.
//! - The id is not the name, which a later version may change.
//!
//! The history has keys of its own because the skills are read before every
//! request to a model, and their history only when somebody asks for it.

use std::collections::{BTreeMap, BTreeSet};

use jush_plugin_interface::{
    DeviceDirectory, DirectoryFile, PluginError, PluginPort, PortFailure, StoredValue, ValueChange,
};
use jush_shared_types::{B64Bytes, BlobRef, Timestamp};
use jush_web_api_protocol::ids::WorkspaceId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::skill::Parsed;

/// What the commands call the source of the skills Jush keeps, which no
/// repository's name can be: one without an owner is none.
pub(crate) const SOURCE: &str = "jush";

const SKILLS: &str = "saved/";
const VERSIONS: &str = "versions/";

/// How long a replaced version stays on the devices: a script that started
/// from its directory may still run, and read more of it.
const REPLACED_STAYS_MS: i64 = 24 * 60 * 60 * 1000;

/// The names of files and directories that are never part of a skill: what a
/// tool makes again, or what belongs to one machine or holds its secrets.
pub(crate) const LEFT_OUT: [&str; 11] = [
    ".DS_Store",
    ".env",
    ".git",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".venv",
    "Thumbs.db",
    "__pycache__",
    "node_modules",
    "venv",
];

/// A skill Jush keeps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SavedSkill {
    /// Its place in the order the user's skills were saved in.
    pub(crate) added: u64,
    /// The workspace whose conversations are offered it; none for Global,
    /// every conversation's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) workspace: Option<WorkspaceId>,
    pub(crate) enabled: bool,
    /// The version in use, the newest.
    pub(crate) current: Version,
}

/// A version of a saved skill, which never changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Version {
    /// 1 for the first, and one more for each after it.
    pub(crate) number: u32,
    pub(crate) saved_at: Timestamp,
    pub(crate) by: Author,
    /// What changed, in its author's words; empty for one that brings a
    /// version back.
    pub(crate) note: String,
    /// The version whose files it brought back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) restores: Option<u32>,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) disable_model_invocation: bool,
    pub(crate) warnings: Vec<String>,
    /// In the order of their paths.
    pub(crate) files: Vec<DirectoryFile>,
}

/// Who saved a version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum Author {
    User,
    /// An agent, in the conversation of this id.
    Agent { conversation: String },
}

/// What a version is made of, before it has a number.
#[derive(Debug, Clone)]
pub(crate) struct Draft {
    pub(crate) skill: Parsed,
    pub(crate) files: Vec<DirectoryFile>,
    pub(crate) by: Author,
    pub(crate) note: String,
    pub(crate) restores: Option<u32>,
}

impl Version {
    pub(crate) fn new(number: u32, saved_at: Timestamp, draft: Draft) -> Self {
        let Draft { skill, files, by, note, restores } = draft;
        Self {
            number,
            saved_at,
            by,
            note,
            restores,
            name: skill.name,
            description: skill.description,
            disable_model_invocation: skill.disable_model_invocation,
            warnings: skill.warnings,
            files,
        }
    }

    /// The version as the commands name it.
    pub(crate) fn label(&self) -> String {
        format!("{}@{}", self.name, self.number)
    }

    /// The directory a device holds it in; a saved skill's name is a
    /// directory's.
    pub(crate) fn directory(&self, workspace: Option<&WorkspaceId>) -> DeviceDirectory {
        DeviceDirectory {
            name: self.name.clone(),
            files: self.files.clone(),
            workspace: workspace.cloned(),
        }
    }

    fn blobs(&self) -> Vec<BlobRef> {
        let blobs: BTreeSet<&BlobRef> = self.files.iter().map(|file| &file.blob).collect();
        blobs.into_iter().cloned().collect()
    }
}

/// The user's saved skills, by id, each with the revision its write names.
pub(crate) type SavedSkills = BTreeMap<String, (SavedSkill, u64)>;

/// An id for a new skill.
pub(crate) fn new_id() -> String {
    format!("{:032x}", rand::random::<u128>())
}

pub(crate) async fn read(port: &PluginPort) -> Result<SavedSkills, PluginError> {
    port.values(SKILLS)
        .await?
        .into_iter()
        .map(|(key, stored)| {
            let revision = stored.revision;
            Ok((key[SKILLS.len()..].to_owned(), (decode(stored)?, revision)))
        })
        .collect()
}

/// The versions of skill `id` before the one in use, oldest first.
pub(crate) async fn earlier(port: &PluginPort, id: &str) -> Result<Vec<Version>, PluginError> {
    // A number is written with as many digits as the largest, so the keys'
    // order is the numbers'.
    port.values(&format!("{VERSIONS}{id}/")).await?.into_values().map(decode).collect()
}

/// Version `number` of skill `id`, if it has one.
pub(crate) async fn version(
    port: &PluginPort,
    id: &str,
    skill: &SavedSkill,
    number: u32,
) -> Result<Option<Version>, PluginError> {
    if number == skill.current.number {
        return Ok(Some(skill.current.clone()));
    }
    port.value(version_key(id, number)).await?.map(decode).transpose()
}

fn decode<T: serde::de::DeserializeOwned>(stored: StoredValue) -> Result<T, PluginError> {
    serde_json::from_value(stored.value)
        .map_err(|error| PluginError::failed(format!("a saved skill does not read: {error}")))
}

fn version_key(id: &str, number: u32) -> String {
    format!("{VERSIONS}{id}/{number:010}")
}

/// Writes `skill` as `id` if it is still at `revision`, none for a new one.
pub(crate) fn write(id: &str, skill: &SavedSkill, revision: Option<u64>) -> ValueChange {
    ValueChange::Write {
        key: format!("{SKILLS}{id}"),
        value: serde_json::to_value(skill).expect("a saved skill encodes as JSON"),
        revision,
        blobs: skill.current.blobs(),
    }
}

/// Puts `next` in the place of skill `id`'s version in use, which becomes an
/// earlier one.
pub(crate) fn replace(id: &str, skill: &SavedSkill, revision: u64, next: Version) -> [ValueChange; 2] {
    let earlier = ValueChange::Write {
        key: version_key(id, skill.current.number),
        value: serde_json::to_value(&skill.current).expect("a version encodes as JSON"),
        revision: None,
        blobs: skill.current.blobs(),
    };
    let next = SavedSkill { current: next, ..skill.clone() };
    [earlier, write(id, &next, Some(revision))]
}

/// Removes skill `id`, at `revision`, with every version of it.
pub(crate) async fn remove(port: &PluginPort, id: &str, revision: u64) -> Result<(), PortFailure> {
    let versions = port.values(&format!("{VERSIONS}{id}/")).await?;
    let mut changes = vec![ValueChange::Remove { key: format!("{SKILLS}{id}"), revision }];
    changes.extend(
        versions
            .into_iter()
            .map(|(key, stored)| ValueChange::Remove { key, revision: stored.revision }),
    );
    port.change_values(changes).await
}

/// The directories of `skill`'s versions that were replaced less than
/// [`REPLACED_STAYS_MS`] before `now`.
pub(crate) async fn replaced(
    port: &PluginPort,
    id: &str,
    skill: &SavedSkill,
    now: Timestamp,
) -> Result<Vec<DeviceDirectory>, PluginError> {
    let stays = |replaced_at: Timestamp| now.as_millisecond() - replaced_at.as_millisecond() < REPLACED_STAYS_MS;
    let mut replaced_at = skill.current.saved_at;
    if skill.current.number == 1 || !stays(replaced_at) {
        return Ok(Vec::new());
    }
    let mut directories = Vec::new();
    for version in earlier(port, id).await?.into_iter().rev() {
        if !stays(replaced_at) {
            break;
        }
        directories.push(version.directory(skill.workspace.as_ref()));
        replaced_at = version.saved_at;
    }
    Ok(directories)
}

/// A saved skill as a command names it: `label-printer`, or one version of it,
/// `label-printer@4`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Named {
    pub(crate) name: String,
    pub(crate) number: Option<u32>,
}

impl Named {
    pub(crate) fn parse(text: &str) -> Result<Self, PluginError> {
        let text = text.trim();
        let (name, number) = match text.rsplit_once('@') {
            None => (text, None),
            Some((name, number)) => match number.parse() {
                Ok(number) => (name, Some(number)),
                Err(_) => {
                    return Err(PluginError::refused(
                        "version_invalid",
                        format!("\"{text}\" names no version: write a skill's name and a number, such as label-printer@4"),
                    ));
                }
            },
        };
        Ok(Self { name: name.to_owned(), number })
    }
}

/// What happened to a file between two versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileChangeKind {
    Added,
    Modified,
    Removed,
}

/// A file that differs between two versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    pub path: String,
    pub kind: FileChangeKind,
}

/// A path with its file before and after; one of the two may be missing.
type Sides<'a> = (&'a str, Option<&'a DirectoryFile>, Option<&'a DirectoryFile>);

/// The files that differ from `before` to `after`, in the order of their
/// paths, with their two sides.
fn differing<'a>(before: &'a [DirectoryFile], after: &'a [DirectoryFile]) -> Vec<Sides<'a>> {
    let mut sides: BTreeMap<&str, (Option<&DirectoryFile>, Option<&DirectoryFile>)> = BTreeMap::new();
    for file in before {
        sides.entry(&file.path).or_default().0 = Some(file);
    }
    for file in after {
        sides.entry(&file.path).or_default().1 = Some(file);
    }
    sides
        .into_iter()
        .filter(|(_, (before, after))| before != after)
        .map(|(path, (before, after))| (path, before, after))
        .collect()
}

/// What changed from `before` to `after`.
pub(crate) fn changes(before: &[DirectoryFile], after: &[DirectoryFile]) -> Vec<FileChange> {
    differing(before, after)
        .into_iter()
        .map(|(path, before, after)| FileChange {
            path: path.to_owned(),
            kind: match (before, after) {
                (None, _) => FileChangeKind::Added,
                (_, None) => FileChangeKind::Removed,
                _ => FileChangeKind::Modified,
            },
        })
        .collect()
}

/// A version as the commands' JSON and the page show it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct VersionState {
    pub number: u32,
    /// The skill's name in it.
    pub name: String,
    pub saved_at: Timestamp,
    pub by: Author,
    pub note: String,
    /// The version whose files it brought back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restores: Option<u32>,
    /// The files that differ from the version before it.
    pub changes: Vec<FileChange>,
}

/// Every version of `skill`, which is `id`, newest first. One saved since
/// `skill` was read is left out, with the copy of it that made room for it.
pub(crate) async fn history(port: &PluginPort, id: &str, skill: &SavedSkill) -> Result<Vec<VersionState>, PluginError> {
    let mut versions = earlier(port, id).await?;
    versions.retain(|version| version.number < skill.current.number);
    versions.push(skill.current.clone());
    let mut before: &[DirectoryFile] = &[];
    let mut states = Vec::with_capacity(versions.len());
    for version in &versions {
        states.push(VersionState {
            number: version.number,
            name: version.name.clone(),
            saved_at: version.saved_at,
            by: version.by.clone(),
            note: version.note.clone(),
            restores: version.restores,
            changes: changes(before, &version.files),
        });
        before = &version.files;
    }
    states.reverse();
    Ok(states)
}

/// The most text of a file's side the page shows, as its other views of a file
/// do (`TEXT_FILE_BYTES`).
const TEXT_MAX_BYTES: usize = 8 * 1024 * 1024;

/// A file a version changed, before and after it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum VersionFile {
    /// Its text on each side, empty where it was not there.
    Text { before: String, after: String },
    /// One side is not text.
    Binary,
    /// One side is larger than a page shows.
    TooLarge,
}

/// The file `path` of version `number` of skill `id`, and of the version before
/// it.
pub(crate) async fn version_file(
    port: &PluginPort,
    id: &str,
    skill: &SavedSkill,
    number: u32,
    path: &str,
) -> Result<VersionFile, PluginError> {
    let missing = || PluginError::refused("version_not_found", format!("{} has no version {number}", skill.current.name));
    let after = version(port, id, skill, number).await?.ok_or_else(missing)?;
    let before = match number {
        1 => None,
        number => version(port, id, skill, number - 1).await?,
    };
    let mut sides = Vec::new();
    for version in [before.as_ref(), Some(&after)] {
        let file = version.and_then(|version| version.files.iter().find(|file| file.path == path));
        let bytes = match file {
            Some(file) => bytes(port, file).await?,
            None => B64Bytes::new(Vec::new()),
        };
        if bytes.len() > TEXT_MAX_BYTES {
            return Ok(VersionFile::TooLarge);
        }
        match std::str::from_utf8(&bytes) {
            Ok(text) if !text.contains('\0') => sides.push(text.to_owned()),
            _ => return Ok(VersionFile::Binary),
        }
    }
    let after = sides.pop().expect("two sides were read");
    let before = sides.pop().expect("two sides were read");
    Ok(VersionFile::Text { before, after })
}

/// The two sides of a file as a diff reads them.
struct Compared {
    path: String,
    before: Option<(bool, B64Bytes)>,
    after: Option<(bool, B64Bytes)>,
}

/// The difference from `before` to `after` as `git diff` writes it; empty when
/// the files are the same.
pub(crate) async fn diff(
    port: &PluginPort,
    before: &[DirectoryFile],
    after: &[DirectoryFile],
) -> Result<String, PluginError> {
    let mut compared = Vec::new();
    for (path, before, after) in differing(before, after) {
        compared.push(Compared {
            path: path.to_owned(),
            before: side(port, before).await?,
            after: side(port, after).await?,
        });
    }
    // Comparing large files takes long, which the shard's thread must not.
    tokio::task::spawn_blocking(move || compared.iter().map(render).collect())
        .await
        .map_err(PluginError::failed)
}

async fn side(port: &PluginPort, file: Option<&DirectoryFile>) -> Result<Option<(bool, B64Bytes)>, PluginError> {
    let Some(file) = file else {
        return Ok(None);
    };
    Ok(Some((file.executable, bytes(port, file).await?)))
}

/// The bytes of `file`, which a version names.
pub(crate) async fn bytes(port: &PluginPort, file: &DirectoryFile) -> Result<B64Bytes, PluginError> {
    port.blob(file.blob.clone())
        .await?
        .ok_or_else(|| PluginError::failed(format!("the stored file {} is missing", file.path)))
}

fn render(file: &Compared) -> String {
    let Compared { path, before, after } = file;
    let mode = |executable: bool| if executable { "100755" } else { "100644" };
    let mut text = format!("diff --git a/{path} b/{path}\n");
    match (before, after) {
        (None, Some((executable, _))) => text.push_str(&format!("new file mode {}\n", mode(*executable))),
        (Some((executable, _)), None) => text.push_str(&format!("deleted file mode {}\n", mode(*executable))),
        (Some((old, _)), Some((new, _))) if old != new => {
            text.push_str(&format!("old mode {}\nnew mode {}\n", mode(*old), mode(*new)));
        }
        _ => {}
    }
    let old = before.as_ref().map(|(_, bytes)| bytes.as_ref()).unwrap_or_default();
    let new = after.as_ref().map(|(_, bytes)| bytes.as_ref()).unwrap_or_default();
    if old == new {
        return text;
    }
    let from = if before.is_some() { format!("a/{path}") } else { "/dev/null".to_owned() };
    let to = if after.is_some() { format!("b/{path}") } else { "/dev/null".to_owned() };
    match (std::str::from_utf8(old), std::str::from_utf8(new)) {
        (Ok(old), Ok(new)) if !old.contains('\0') && !new.contains('\0') => {
            let diff = similar::TextDiff::from_lines(old, new);
            text.push_str(&diff.unified_diff().header(&from, &to).to_string());
        }
        _ => text.push_str(&format!("Binary files {from} and {to} differ\n")),
    }
    text
}
