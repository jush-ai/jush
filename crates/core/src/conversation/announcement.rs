//! The context block a node reads before its first request, and before its next
//! one once the conversation's execution context changed
//! (`crates/core-device-access/src/transition.rs`).
//!
//! A block holds, in order:
//!
//! 1. The primary device with its system and the directory its shells start in.
//! 2. What the program said since about a device of the conversation
//!    ([`Core::announce_device`]), such as that its files are new.
//! 3. After a switch, the departed and current targets, and that no files
//!    moved.
//!
//! A plugin tells of the other devices the agent reaches in a block of its
//! own.
//!
//! What a node saw is the context blocks of its own transcript since its last
//! compaction: each block names the revision it describes, and a node is told
//! of a switch and of a notice until it read a block of the revision they made
//! or a later one.

use jush_core_store::StorageError;
use jush_core_store::conversation_index::{ExecutionTarget, TargetSwitch};
use jush_core_store::devices::DeviceRecord;
use jush_agent_store::Placement;
use jush_conversation_lane_protocol::{AgentEntry, Version};
use jush_agent_tools::NodeContext;
use jush_core_device_access::access::DeviceAccessError;
use jush_core_device_access::{conversation_of, root_of};
use jush_device_paths::DevicePaths;
use jush_runner_protocol::wire::RunnerPlatform;
use jush_web_api_protocol::ids::{ConversationId, DeviceId};

use crate::Core;

/// Why the conversation's agents could not be listed.
#[derive(Debug, thiserror::Error)]
pub enum AgentsError {
    #[error(transparent)]
    Device(#[from] DeviceAccessError),
    /// The conversation's database could not be read.
    #[error(transparent)]
    Unreadable(jush_agent_store::StoreError),
}

/// What opens every context block, before the revision it describes.
const CONTEXT: &str = "[Execution context ";

/// The line that opens a switch's announcement.
const SWITCHED: &str = "[Execution target switched]";

/// What a block for Linux, or for a device whose system is not known, says of a
/// job's standard utilities and shells (`crates/runner-shell/src/utilities.rs`):
/// the utilities that write files or start programs are Jush's, so that their
/// changes are recorded, and the others are the system's own.
const UTILITIES: &str = "sh, bash and the standard utilities that write files or start programs (sed, cp, mv, rm, find, xargs, …) are Jush's own, GNU's, and what they write is recorded as your changes; every other program (grep, ls, cat, tar, patch, python, …) is the system's own, and what it writes is not recorded";

/// What a block for a Mac says: the utilities that write files or start
/// programs are Jush's, so that their changes are recorded, and the others
/// are the Mac's own, BSD, in /bin and /usr/bin.
const MACOS_UTILITIES: &str = "sh, bash and the standard utilities that write files or start programs (sed, cp, mv, rm, find, xargs, …) are Jush's own, GNU's, read macOS's forms too (`sed -i ''`), and what they write is recorded as your changes; every other program (grep, ls, cat, tar, patch, python, …) is macOS's own, in /bin and /usr/bin, and what it writes is not recorded";

/// Where the agent keeps the files only it needs (`crates/runner-jobs/src/scratch.rs`), which every block says after where shells start.
const SCRATCH: &str = "Files only you need (screenshots, probe scripts) go in $JUSH_SCRATCH, which shows as no change; what goes unused for a while, or past its size limit, is removed.";

/// What a block for Windows says of its utilities: the others are Git for
/// Windows' (`crates/runner/src/git.rs`).
const WINDOWS_UTILITIES: &str = "sh, bash and the standard utilities that write files or start programs (sed, cp, mv, rm, find, xargs, …) are Jush's own, GNU's, and what they write is recorded as your changes; every other utility (grep, ls, cat, …) is Git for Windows' own, and any other program is the system's, and what they write is not recorded";

/// What a block for Windows adds: what the shell is, since a model
/// otherwise guesses Git Bash or MSYS, and which drive path a program takes.
const WINDOWS_SHELLS: &str = "Shells are bash (Jush's own, not Git Bash or WSL); Windows programs such as cmd, powershell and git run by name. The shell and its utilities read /c/Users/… as C:/Users/…, a Windows program only C:/Users/…; quote a path with backslashes.";

impl Core {
    /// The context block for a node of the conversation `id` whose
    /// transcript holds the context texts `seen`, oldest first; none when
    /// the node saw the current revision.
    pub(crate) async fn execution_context(
        &self,
        id: &ConversationId,
        seen: &[&str],
    ) -> Result<Option<String>, StorageError> {
        let store = self.store();
        let Some(record) = store.conversation(id.clone()).await? else {
            return Ok(None);
        };
        let marker = format!("{CONTEXT}{}]", record.context_version);
        if seen.iter().any(|text| text.contains(&marker)) {
            return Ok(None);
        }
        let primary = self.device_core().resolve_target(&record).await?;
        let mut lines = vec![marker, self.primary_device_line(&primary).await?];
        // A node was told what made a revision when it read a block of that
        // revision or a later one, whatever the block called the devices:
        // their names may have changed since.
        let read = seen.iter().filter_map(|text| read_revision(text)).max();
        let untold = |revision: u64| read.is_none_or(|read| read < revision);
        for notice in store.device_notices(record.id.clone()).await? {
            if untold(notice.revision) {
                let name = store.device(notice.device.clone()).await?.map_or_else(|| notice.device.to_string(), |device| device.name);
                lines.push(format!("[Notice about \"{name}\"]"));
                lines.push(notice.text);
            }
        }
        if let Some((switch, revision)) = store.last_switch(record.id.clone()).await? {
            if untold(revision) {
                let description = format!(
                    "Previous target: {}. Current target: {}. New shells start in {}.",
                    self.describe(&switch.from).await?,
                    self.describe(&switch.to).await?,
                    switch.to.path
                );
                lines.extend(switch_lines(&switch, description));
            }
        }
        Ok(Some(lines.join("\n")))
    }

    /// The primary device's record, none once it was removed, and its name as
    /// the model reads it.
    pub(crate) async fn primary_device(
        &self,
        target: &ExecutionTarget,
    ) -> Result<(Option<DeviceRecord>, String), StorageError> {
        let device = self.store().device(target.device.clone()).await?;
        let name = device.as_ref().map_or_else(|| target.device.to_string(), |record| record.name.clone());
        Ok((device, name))
    }

    /// Where `node` works: a child's own placement, and for the root the
    /// conversation's, its target's (`crates/agent-server/src/node/mod.rs`).
    pub(crate) async fn node_placement(&self, node: NodeContext<'_>) -> Result<Placement, DeviceAccessError> {
        match node.placement {
            Some(placement) => Ok(placement.clone()),
            None => self.placement(&conversation_of(node.root)).await,
        }
    }

    /// Where the conversation `id` works now: its primary device and its
    /// directory there, read without reaching the device.
    pub async fn placement(&self, id: &ConversationId) -> Result<Placement, DeviceAccessError> {
        let record = self.device_core().owned_conversation(id).await?;
        let target = self.device_core().resolve_target(&record).await?;
        Ok(Placement {
            device: Some(target.device.to_string()),
            directory: target.path,
        })
    }

    /// The agents of the conversation `id` as its metadata lists them, and
    /// their version: the live tree's, or the store's while none is live
    /// (`crates/agent-server/src/server/tree/agents.rs`).
    pub async fn conversation_agents(&self, id: &ConversationId) -> Result<(Version, Vec<AgentEntry>), AgentsError> {
        let placement = self.placement(id).await?;
        self.agent()
            .agents(&root_of(id), Some(placement))
            .await
            .map_err(AgentsError::Unreadable)
    }

    /// How the device of `device` writes its paths, in the form of the system
    /// its runner reported; POSIX for a device not known.
    pub(crate) async fn device_paths(&self, device: &DeviceId) -> Result<DevicePaths, StorageError> {
        let record = self.store().device(device.clone()).await?;
        Ok(record.map_or(DevicePaths::Posix, |record| record.platform.paths()))
    }

    /// How the primary device of the conversation `id` writes its paths: in
    /// the form of the system its runner reported, which the device keeps.
    pub(crate) async fn primary_device_paths(&self, id: &ConversationId) -> Result<DevicePaths, StorageError> {
        let Some(record) = self.store().conversation(id.clone()).await? else {
            return Ok(DevicePaths::Posix);
        };
        let target = self.device_core().resolve_target(&record).await?;
        let (device, _) = self.primary_device(&target).await?;
        Ok(device.map_or(DevicePaths::Posix, |record| record.platform.paths()))
    }

    /// The primary device as the model reads it.
    ///
    /// It gives:
    ///
    /// - its name;
    /// - its operating system with its architecture as its runner last reported
    ///   them;
    /// - the directory its shells start in, and where the files only the agent
    ///   needs go;
    /// - which of its standard utilities are Jush's own, GNU's, and which the
    ///   system's, and what a Windows device's shell is;
    /// - what the program says about it.
    ///
    /// A device whose runner never connected is named without its system.
    async fn primary_device_line(&self, target: &ExecutionTarget) -> Result<String, StorageError> {
        let (device, name) = self.primary_device(target).await?;
        let mut utilities = match device.as_ref().map(|record| &record.platform) {
            Some(RunnerPlatform::Darwin) => format!("{MACOS_UTILITIES}."),
            Some(RunnerPlatform::Win32) => format!("{WINDOWS_UTILITIES}. {WINDOWS_SHELLS}"),
            _ => format!("{UTILITIES}."),
        };
        if let Some(about) = device.as_ref().and_then(|record| record.about.as_deref()) {
            utilities = format!("{utilities} {about}");
        }
        let described = match device.as_ref().and_then(DeviceRecord::os) {
            Some(os) => format!("{name}, {} ({})", os.name, os.arch),
            None => name,
        };
        Ok(format!(
            "Primary device: {described}. Shells start in {}. {SCRATCH} {utilities}",
            target.path
        ))
    }

    /// A target as the model reads it.
    async fn describe(&self, target: &ExecutionTarget) -> Result<String, StorageError> {
        let name = match self.store().device(target.device.clone()).await? {
            Some(record) => format!("\"{}\"", record.name),
            None => target.device.to_string(),
        };
        Ok(format!("directory {} on device {name}", target.path))
    }
}

/// The revision the context block `text` describes, which its first line
/// names.
fn read_revision(text: &str) -> Option<u64> {
    let (_, rest) = text.split_once(CONTEXT)?;
    rest.split_once(']')?.0.parse().ok()
}

/// A switch's announcement: what changed, and that no file moved.
fn switch_lines(switch: &TargetSwitch, description: String) -> Vec<String> {
    let mut lines = vec![
        SWITCHED.to_owned(),
        description,
        "No files were moved: everything created earlier lives on the previous target, and file paths from before the switch — including the full outputs of earlier commands — are stale here.".to_owned(),
    ];
    if switch.from.device == switch.to.device {
        lines.push(format!(
            "The previous directory {} is on the same device, so it is also directly accessible from this shell.",
            switch.from.path
        ));
    }
    lines
}
