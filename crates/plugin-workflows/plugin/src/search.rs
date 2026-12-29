//! The search for a directory's workflow files.
//!
//! A workflow is a `.jush/workflows/*.yaml` file of the nearest directory that
//! has it, from the project's directory up to the root of its git repository;
//! a conversation in a linked worktree of the project reads the project's, and
//! the worktree's own only when it picks one of them. The one parser reads it
//! (`format.rs`).
//!
//! The core keeps what a search of a conversation's directory found current
//! with the runner's file watch, and gives it to each request of an agent.
//!
//! Why it is built this way:
//!
//! - Nothing applies by itself. A repository is often someone else's, so a
//!   workflow applies only when the user picks it in a conversation's Workflow
//!   menu, or allows an agent of that conversation to pick it (`jush workflows
//!   use`), never because a repository holds it.
//! - A spawn takes the workflow as its file is then, without asking the device, so
//!   a slow or stopped device never holds a spawn; only a directory's first search
//!   holds one, briefly.
//! - A chosen workflow that no longer reads is shown as unavailable with why,
//!   and spawns fail with that reason until the user picks another, rather than
//!   quietly spawning with other settings.

use jush_device_interface::{DeviceFile, DeviceRead, EntryKind, project};
use jush_device_paths::DevicePaths;
use jush_plugin_interface::{PluginPort, PortFailure, SubscriptionKind, WatchSubject};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::format::{WORKFLOW_EXTENSION, WORKFLOW_FILE_MAX_BYTES, WORKFLOWS_DIRECTORY, Workflow, parse_workflow, workflow_id};
use crate::protocol::{DirectoryWorkflows, MenuWorkflow, WorkflowChoice};

/// What the search of the directory a conversation works in found.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Found {
    /// The project's workflows, which a conversation in no linked worktree
    /// reads in its own directory.
    pub(crate) project: Workflows,
    /// Those of the linked worktree the conversation works in, while they
    /// differ from the project's.
    pub(crate) worktree: Option<Workflows>,
}

/// The workflows a directory has.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Workflows {
    /// The `.jush/workflows` directory they are in, or would be; none when
    /// no directory searched has a `.jush` that holds one.
    pub(crate) directory: Option<String>,
    /// Why that directory cannot be used, as the device could not read it; none
    /// while it can.
    pub(crate) unavailable: Option<String>,
    /// Each file, by id.
    pub(crate) files: Vec<WorkflowFile>,
}

/// One workflow file as the device read it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WorkflowFile {
    pub(crate) id: String,
    pub(crate) path: String,
    /// Its text, or why the device could not read it.
    text: Result<String, String>,
}

/// The directory a search was asked about is not there, or is no directory,
/// as the device said.
#[derive(Debug)]
pub(crate) struct NoDirectory;

impl Found {
    /// The workflows a choice of the project's, or with `worktree` of the
    /// worktree's, names. A worktree's that are the project's are the
    /// project's, as the menu lists them.
    pub(crate) fn of(&self, worktree: bool) -> &Workflows {
        self.worktree.as_ref().filter(|_| worktree).unwrap_or(&self.project)
    }
}

impl Workflows {
    pub(crate) fn get(&self, id: &str) -> Option<&WorkflowFile> {
        self.files.iter().find(|file| file.id == id)
    }

    /// The workflow `id` with its file, or why it cannot be used: its
    /// directory cannot, it does not read, or it is gone.
    pub(crate) fn usable(&self, id: &str) -> Result<(&WorkflowFile, Workflow), String> {
        if let Some(reason) = &self.unavailable {
            return Err(reason.clone());
        }
        let file = self.get(id).ok_or("it is no longer in the project's .jush/workflows/")?;
        file.usable().map(|workflow| (file, workflow))
    }

    /// Two directories offer the same workflows when their digests are the
    /// same: the same ids, each reading as the same workflow or neither
    /// reading, wherever their files are.
    pub(crate) fn digest(&self) -> String {
        let offered: Vec<(&str, Option<Workflow>)> =
            self.files.iter().map(|file| (file.id.as_str(), file.read().ok())).collect();
        hex::encode(Sha256::digest(format!("{:?}", (self.unavailable.is_some(), offered))))
    }

    /// The Workflow menu's list, by id.
    pub(crate) fn menu(&self) -> DirectoryWorkflows {
        let workflows = self
            .files
            .iter()
            .map(|file| {
                let (read, unavailable) = match file.usable() {
                    Ok(workflow) => (Some(workflow), None),
                    Err(reason) => (None, Some(reason)),
                };
                MenuWorkflow {
                    id: file.id.clone(),
                    path: file.path.clone(),
                    unavailable,
                    profiles: read
                        .iter()
                        .flat_map(|workflow| workflow.profiles.iter().map(|profile| profile.id.clone()))
                        .collect(),
                    user_profiles: read.as_ref().is_some_and(|workflow| workflow.user_profiles),
                    pool: read.as_ref().is_some_and(|workflow| workflow.pool),
                    board: read.as_ref().and_then(Workflow::board_schema),
                    name: read.map(|workflow| workflow.name),
                }
            })
            .collect();
        DirectoryWorkflows { directory: self.directory.clone(), unavailable: self.unavailable.clone(), workflows }
    }
}

impl WorkflowFile {
    /// The workflow, or what is wrong with the file.
    pub(crate) fn read(&self) -> Result<Workflow, String> {
        let text = self.text.as_ref().map_err(String::clone)?;
        parse_workflow(text).map_err(|error| error.to_string())
    }

    /// The workflow, or why it cannot be used, in one line, the path first.
    pub(crate) fn usable(&self) -> Result<Workflow, String> {
        self.read().map_err(|error| {
            let first = error.lines().next().unwrap_or_default();
            let first = first.strip_prefix("error: ").unwrap_or(first);
            format!("{} does not read: {first}", self.path)
        })
    }
}

/// The choice a new conversation that chose `choice` starts with in a
/// directory whose workflows are `list`: No Subagents in place of a workflow
/// the directory does not have.
pub(crate) fn starting(choice: WorkflowChoice, list: &DirectoryWorkflows) -> WorkflowChoice {
    match &choice {
        WorkflowChoice::Workflow { id, .. } if list.workflows.iter().any(|file| file.id == *id && file.pool) => {
            WorkflowChoice::Default
        }
        WorkflowChoice::Workflow { id, .. }
            if list.unavailable.is_none() && !list.workflows.iter().any(|listed| listed.id == *id) =>
        {
            WorkflowChoice::None
        }
        _ => choice,
    }
}

/// The text of a workflow file the device answered, read with a limit one
/// byte past [`WORKFLOW_FILE_MAX_BYTES`]: a file larger than that, by the
/// size the device gave or by the bytes it sent, is refused.
pub(crate) fn workflow_text(answer: DeviceFile) -> Result<String, String> {
    match answer {
        DeviceFile::File { size, bytes }
            if size > WORKFLOW_FILE_MAX_BYTES || bytes.as_bytes().len() as u64 > WORKFLOW_FILE_MAX_BYTES =>
        {
            Err("the file is larger than 1 MiB".to_owned())
        }
        DeviceFile::File { bytes, .. } => {
            String::from_utf8(bytes.as_bytes().to_vec()).map_err(|_| "the file is not UTF-8 text".to_owned())
        }
        DeviceFile::Unreadable { message } => Err(format!("the device cannot read it: {message}")),
        DeviceFile::Directory { .. } => Err("it is a directory".to_owned()),
        DeviceFile::Missing | DeviceFile::Other => Err("there is no such file".to_owned()),
    }
}

/// What is watched of a directory that is gone, for its coming back.
pub(crate) fn coming_back(directory: String) -> Vec<WatchSubject> {
    vec![WatchSubject { kind: SubscriptionKind::FolderNames, path: directory, suffix: None }]
}

/// The workflows of `directory` on the port's device, and what changes them.
///
/// It reads in two requests: one finds `directory` itself, and `.git`, `.jush`
/// and `.jush/workflows` in every directory from it up to the repository's
/// root, and one more reads the nearest workflows directory's files.
///
/// A `.jush` the device cannot read makes that directory's workflows unavailable
/// rather than looked past.
///
/// It watches only what its answer depends on, so that the files a home folder
/// or a repository's root gains all day change nothing:
///
/// - the `.git` whose coming moves the repository's root nearer;
/// - in each directory it passed, the coming of the entry it looked for and
///   did not find, its `.jush`, or its `.jush/workflows`;
/// - in the workflows directory, the `.yaml` entries and their contents.
pub(crate) async fn search(
    port: &PluginPort,
    paths: DevicePaths,
    directory: &str,
) -> Result<Result<(Workflows, Vec<WatchSubject>), NoDirectory>, PortFailure> {
    let ancestors = paths.ancestors(directory);
    let [jush, workflows] = WORKFLOWS_DIRECTORY;
    let dot_jush = |directory: &str| paths.join(directory, jush);
    let workflows_of = |directory: &str| paths.join(&dot_jush(directory), workflows);
    let mut reads = vec![DeviceRead::new(directory.to_owned(), 0)];
    reads.extend(project::root_reads(paths, &ancestors));
    for directory in &ancestors {
        for path in [dot_jush(directory), workflows_of(directory)] {
            reads.push(DeviceRead::new(path, 0));
        }
    }
    let found = port.read_device_files(reads).await?;
    let (itself, found) = found.split_at(1);
    if !matches!(itself[0], DeviceFile::Directory { .. }) {
        return Ok(Err(NoDirectory));
    }
    let (git, kept) = found.split_at(ancestors.len());
    let searched = project::searched(&ancestors, git);
    let file = |path: String| WatchSubject { kind: SubscriptionKind::File, path, suffix: None };
    let mut watch: Vec<WatchSubject> = project::root_watch(paths, &ancestors, git).into_iter().map(file).collect();
    let mut nearest = None;
    for (directory, answers) in searched.iter().zip(kept.chunks(2)) {
        let unusable = |reason: String| (workflows_of(directory), Err(reason));
        match (&answers[0], &answers[1]) {
            (DeviceFile::Missing | DeviceFile::File { .. } | DeviceFile::Other, _) => {
                watch.push(file(dot_jush(directory)));
                continue;
            }
            (DeviceFile::Unreadable { message }, _) => {
                watch.push(file(dot_jush(directory)));
                nearest = Some(unusable(format!("the device cannot read {}: {message}", dot_jush(directory))));
            }
            (DeviceFile::Directory { .. }, DeviceFile::Missing | DeviceFile::File { .. } | DeviceFile::Other) => {
                watch.push(file(workflows_of(directory)));
                continue;
            }
            (DeviceFile::Directory { .. }, DeviceFile::Unreadable { message }) => {
                watch.push(file(workflows_of(directory)));
                nearest = Some(unusable(format!("the device cannot read {}: {message}", workflows_of(directory))));
            }
            (DeviceFile::Directory { .. }, DeviceFile::Directory { entries }) => {
                watch.push(WatchSubject {
                    kind: SubscriptionKind::FolderDetails,
                    path: workflows_of(directory),
                    suffix: Some(WORKFLOW_EXTENSION.to_owned()),
                });
                nearest = Some((workflows_of(directory), Ok(entries.clone())));
            }
        }
        break;
    }
    let (directory, entries) = match nearest {
        None => return Ok(Ok((Workflows::default(), watch))),
        Some((directory, Err(reason))) => {
            let unusable = Workflows { directory: Some(directory), unavailable: Some(reason), files: Vec::new() };
            return Ok(Ok((unusable, watch)));
        }
        Some((directory, Ok(entries))) => (directory, entries),
    };
    let mut named: Vec<(String, String)> = entries
        .iter()
        .filter(|entry| matches!(entry.kind, EntryKind::File | EntryKind::Symlink))
        .filter_map(|entry| {
            let id = workflow_id(&entry.name)?;
            Some((id.to_owned(), paths.join(&directory, &entry.name)))
        })
        .collect();
    named.sort();
    // One byte past the largest file read, to tell a larger one.
    let reads: Vec<DeviceRead> =
        named.iter().map(|(_, path)| DeviceRead::new(path.clone(), WORKFLOW_FILE_MAX_BYTES + 1)).collect();
    let answers = if reads.is_empty() { Vec::new() } else { port.read_device_files(reads).await? };
    let mut answers = answers.into_iter();
    let files = named
        .into_iter()
        .map(|(id, path)| WorkflowFile { id, path, text: workflow_text(answers.next().unwrap_or(DeviceFile::Missing)) })
        .collect();
    Ok(Ok((Workflows { directory: Some(directory), unavailable: None, files }, watch)))
}
