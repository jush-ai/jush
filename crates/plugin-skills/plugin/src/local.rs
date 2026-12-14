//! Local skills: the skills a device holds where they are, found through
//! device reads that never wake the device. Two places hold them:
//!
//! - a project, in `.agents/skills` and `.claude/skills` of its directory;
//! - a device's home, in `~/.agents/skills`, the directory agents share, and
//!   not in another agent's own, such as `~/.claude/skills`, whose skills may
//!   name that agent's tools. It is searched only while the user turns on
//!   device skills.
//!
//! Each round of the search reads every path it needs in one request. The
//! backend keeps the result and searches again when what the search names to
//! watch changes: the names in the skills directories, the coming of one that
//! is not there yet, and each skill's `SKILL.md`.
//!
//! A known gap: each of those is a watch of one file or folder, and a runner
//! on macOS keeps at most 64 of them outside a watched tree. A home's skills
//! directory, or a project's outside a working tree, with more skills than
//! that left keeps its last search's skills until the runner reconnects; a
//! change to one past the limit goes unnoticed. The way out, refused for now
//! as a runner change of its own, is a subscription to a folder's whole tree,
//! which the runner keeps as one FSEvents stream whatever its size, in place
//! of a watch per `SKILL.md`.
//!
//! Their files stay where they are, and the catalog names each `SKILL.md` at
//! its own path. Jush does not check them first: the user chose the directory,
//! and the agent runs its code in any case.
//!
//! Only these directories are read, never one above a project's own directory
//! or a subagent's own working directory.

use jush_device_paths::DevicePaths;
use jush_plugin_interface::{PluginPort, PortFailure, SubscriptionKind, WatchSubject};
use jush_device_interface::{EntryKind, DeviceFile, DeviceRead};
use serde::{Deserialize, Serialize};

use crate::skill::{self, SKILL_MD_MAX_BYTES};

/// The most directories one search reads: the search follows symlinks, so a
/// loop of them would otherwise be walked without end.
const MAX_DIRECTORIES: usize = 2_000;

/// How deep below a skills directory a search looks, bounded for the same
/// reason.
const MAX_DEPTH: usize = 6;

/// The skills directories of a project, the first over the second.
pub(crate) const PROJECT_SKILLS: &[&str] = &[".agents/skills", ".claude/skills"];

/// The skills directory of a device's home.
pub(crate) const HOME_SKILLS: &[&str] = &[".agents/skills"];

/// A local skill, listed at its own path on the device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LocalSkill {
    pub(crate) name: String,
    pub(crate) description: String,
    /// The path of its `SKILL.md` on the device.
    pub(crate) location: String,
    pub(crate) disable_model_invocation: bool,
}

/// The local skills of `skills`, the skills directories below `directory`
/// that it reads, one per name, an earlier directory's over a later's, with
/// what tells of a change to them.
///
/// What tells of a change is:
///
/// - the names of every directory the search listed;
/// - the coming of a skills directory that is not there, or of the folder it
///   is in, such as `.agents`, when that is missing too: a subscription to a
///   missing path watches its folder, which must be there, and one to
///   `directory`'s names would count every file made in it;
/// - every `SKILL.md` it looked for below them, found, missing or not a skill,
///   so a manifest created in an empty skill directory, a skill added to a
///   group or a manifest repaired is seen.
///
/// A skill's own directory is not listed, so a file added beside its `SKILL.md`
/// changes nothing. What is not a skill, has warnings or is shadowed is logged.
///
/// `paths` is how the device writes its paths, which every path the search reads
/// is built in.
pub(crate) async fn search(
    port: &PluginPort,
    paths: DevicePaths,
    directory: &str,
    skills: &[&str],
) -> Result<(Vec<LocalSkill>, Vec<WatchSubject>), PortFailure> {
    let join = |directory: &str, name: &str| paths.join(directory, name);
    let above = |skills: &str| paths.parent(skills).expect("a skills directory is in a folder");
    let file = |path: String| WatchSubject {
        kind: SubscriptionKind::File,
        path,
        suffix: None,
    };
    let mut frontier: Vec<Node> = skills
        .iter()
        .enumerate()
        .map(|(rank, skills)| Node {
            path: join(directory, skills),
            rank,
            depth: 0,
        })
        .collect();
    let mut watch: Vec<WatchSubject> = Vec::new();
    let mut found: Vec<(usize, LocalSkill)> = Vec::new();
    let mut read = 0;
    while !frontier.is_empty() && read < MAX_DIRECTORIES {
        let room = MAX_DIRECTORIES - read;
        frontier.truncate(room);
        read += frontier.len();
        let reads: Vec<DeviceRead> = frontier
            .iter()
            .flat_map(|node| {
                // A skills directory has no manifest; the folder it is in is
                // read instead, to know which of the two is missing.
                let second = if node.depth == 0 {
                    DeviceRead::new(above(&node.path), 0)
                } else {
                    DeviceRead::new(
                        join(&node.path, "SKILL.md"),
                        u64::try_from(SKILL_MD_MAX_BYTES).expect("a size fits") + 1,
                    )
                };
                [DeviceRead::new(node.path.clone(), 0), second]
            })
            .collect();
        let files = port.read_device_files(reads).await?;
        let mut next = Vec::new();
        for (node, answers) in frontier.iter().zip(files.chunks(2)) {
            let [listing, second] = answers else {
                unreachable!("two answers per node")
            };
            let entries = match listing {
                DeviceFile::Directory { entries } => Some(entries),
                _ => None,
            };
            if node.depth == 0 {
                if entries.is_none() {
                    let missing = match second {
                        DeviceFile::Directory { .. } => node.path.clone(),
                        _ => above(&node.path),
                    };
                    watch.push(file(missing));
                }
            } else {
                watch.push(file(join(&node.path, "SKILL.md")));
                if let DeviceFile::File { bytes, size } = second {
                    if let Some(skill) = local_skill(paths, &node.path, bytes.as_bytes(), *size) {
                        found.push((node.rank, skill));
                    }
                    continue;
                }
            }
            let Some(entries) = entries else {
                continue;
            };
            watch.push(WatchSubject {
                kind: SubscriptionKind::FolderNames,
                path: node.path.clone(),
                suffix: None,
            });
            if node.depth == MAX_DEPTH {
                continue;
            }
            for entry in entries {
                if matches!(entry.kind, EntryKind::Directory | EntryKind::Symlink) {
                    next.push(Node {
                        path: join(&node.path, &entry.name),
                        rank: node.rank,
                        depth: node.depth + 1,
                    });
                }
            }
        }
        frontier = next;
    }
    // Stable: in one skills directory, the search's order holds.
    found.sort_by_key(|(rank, _)| *rank);
    let mut kept: Vec<LocalSkill> = Vec::new();
    for (_, skill) in found {
        match kept.iter().find(|earlier| earlier.name == skill.name) {
            Some(earlier) => tracing::info!(
                event = "skill.shadowed",
                skill = %skill.location,
                kept = %earlier.location,
                by = "earlier_local_skill",
                "a local skill is shadowed by one of the same name"
            ),
            None => kept.push(skill),
        }
    }
    Ok((kept, watch))
}

/// A directory the search reads.
struct Node {
    path: String,
    /// The precedence of the skills directory it is in, the first first.
    rank: usize,
    depth: usize,
}

/// The skill in `directory` whose `SKILL.md` is `text`, of `size` bytes;
/// none, logged, when it is not one.
fn local_skill(paths: DevicePaths, directory: &str, text: &[u8], size: u64) -> Option<LocalSkill> {
    let location = paths.join(directory, "SKILL.md");
    let name = paths.file_name(directory);
    let too_large = usize::try_from(size).map_or(true, |size| size > SKILL_MD_MAX_BYTES);
    let parsed = if too_large {
        Err(skill::NotASkill::too_large())
    } else {
        skill::parse(name, text)
    };
    match parsed {
        Ok(parsed) => {
            for warning in &parsed.warnings {
                tracing::info!(event = "local_skill.warned", skill = %location, %warning, "a local skill has a warning");
            }
            Some(LocalSkill {
                name: parsed.name,
                description: parsed.description,
                location,
                disable_model_invocation: parsed.disable_model_invocation,
            })
        }
        Err(reason) => {
            tracing::info!(event = "local_skill.rejected", skill = %location, %reason, "a local SKILL.md is not a skill");
            None
        }
    }
}
