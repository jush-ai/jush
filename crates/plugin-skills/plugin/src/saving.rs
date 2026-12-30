//! What changes a skill Jush keeps: a save, a version brought back, its switch,
//! its place and its deletion, for the commands and the page alike.
//!
//! One change of the library runs at a time (`State::changing`), a source's
//! switch and fetch included, so two changes never take one name. A write that
//! still loses to another reads the skill again.

use std::collections::BTreeSet;

use jush_plugin_interface::{PluginError, PluginPort};
use jush_web_api_protocol::ids::WorkspaceId;

use crate::State;
use crate::saved::{self, Author, Draft, SavedSkill, Version};
use crate::skill::Parsed;
use crate::sources::{self, Library, Places, Which, name_taken};

/// What a save did.
#[derive(Debug)]
pub(crate) enum Outcome {
    /// The skill as it is now, with the new version in use, and how many files
    /// that version changed.
    Saved { skill: SavedSkill, changed: usize },
    /// The files are those of the version in use, so there is no new one.
    Unchanged { current: Version },
    /// The version in use is not the one the files were made from. Nothing
    /// was saved.
    Outdated { current: Version },
}

fn not_found(name: &str) -> PluginError {
    PluginError::refused("skill_not_found", format!("Jush keeps no skill named \"{name}\""))
}

/// Refuses `name` for a saved skill while another than `id` has it.
fn check_free(library: &Library, places: &Places, name: &str, id: Option<&str>) -> Result<(), PluginError> {
    let other = library
        .saved
        .iter()
        .find(|(other, (skill, _))| Some(other.as_str()) != id && skill.current.name == name);
    let Some((_, (other, _))) = other else {
        return Ok(());
    };
    let place = places.name(other.workspace.as_ref());
    let how = if places.offered(other.workspace.as_ref()) {
        format!("; to change it, take a copy with jush skills download {name}, and save that with --base")
    } else {
        String::new()
    };
    Err(PluginError::refused(
        "skill_exists",
        format!("Jush keeps a skill named \"{name}\" already, in {place}{how}"),
    ))
}

impl Library {
    /// The saved skill `name` that a conversation in `places` is offered. The
    /// refusal of a name a skill had before says the one it has now: a copy of
    /// an earlier version still has the old one.
    pub(crate) async fn saved_named(
        &self,
        port: &PluginPort,
        places: &Places,
        name: &str,
    ) -> Result<(&str, &SavedSkill), PluginError> {
        let offered = || {
            let skills = self.saved.iter().map(|(id, (skill, _))| (id.as_str(), skill));
            skills.filter(|(_, skill)| places.offered(skill.workspace.as_ref()))
        };
        if let Some(found) = offered().find(|(_, skill)| skill.current.name == name) {
            return Ok(found);
        }
        for (id, skill) in offered() {
            if saved::earlier(port, id).await?.iter().any(|version| version.name == name) {
                return Err(PluginError::refused(
                    "skill_renamed",
                    format!("{name} is named {} now, at version {}", skill.current.name, skill.current.number),
                ));
            }
        }
        Err(not_found(name))
    }

    pub(crate) fn saved_skill(&self, id: &str) -> Result<(&SavedSkill, u64), PluginError> {
        self.saved
            .get(id)
            .map(|(skill, revision)| (skill, *revision))
            .ok_or_else(|| not_found(id))
    }
}

impl State {
    /// Keeps `draft` as a new skill in `workspace`, or in Global without one.
    /// It starts on, as a new skill of a source does, unless it is never
    /// offered to an agent or a skill of its name is on.
    pub(crate) async fn save_new(
        &self,
        port: &PluginPort,
        draft: Draft,
        workspace: Option<WorkspaceId>,
    ) -> Result<SavedSkill, PluginError> {
        let _one = self.changing.lock().await;
        let (library, places) = self.library(port).await?;
        check_free(&library, &places, &draft.skill.name, None)?;
        let skill = SavedSkill {
            added: library.saved.values().map(|(skill, _)| skill.added).max().unwrap_or(0) + 1,
            workspace,
            enabled: !draft.skill.disable_model_invocation && library.holder(&draft.skill.name, |_| false).is_none(),
            current: Version::new(1, self.clock.now(), draft),
        };
        port.change_values(vec![saved::write(&saved::new_id(), &skill, None)]).await?;
        self.directories_changed(port).await?;
        Ok(skill)
    }

    /// Makes `draft`, whose files were made from version `base`, the version in
    /// use of the saved skill `id`.
    pub(crate) async fn save_next(
        &self,
        port: &PluginPort,
        id: &str,
        base: u32,
        draft: Draft,
    ) -> Result<Outcome, PluginError> {
        let _one = self.changing.lock().await;
        self.replace(port, id, base, draft).await
    }

    /// Makes the files of version `number` of the saved skill `id` its next
    /// version, for `by`.
    pub(crate) async fn restore(
        &self,
        port: &PluginPort,
        id: &str,
        number: u32,
        by: Author,
    ) -> Result<Outcome, PluginError> {
        let _one = self.changing.lock().await;
        let (library, _) = self.library(port).await?;
        let (skill, _) = library.saved_skill(id)?;
        let version = saved::version(port, id, skill, number).await?.ok_or_else(|| {
            PluginError::refused(
                "version_not_found",
                format!("{} has no version {number}; the newest is {}", skill.current.name, skill.current.number),
            )
        })?;
        let draft = Draft {
            skill: Parsed {
                name: version.name,
                description: version.description,
                disable_model_invocation: version.disable_model_invocation,
                warnings: version.warnings,
            },
            files: version.files,
            by,
            note: String::new(),
            restores: Some(number),
        };
        self.replace(port, id, skill.current.number, draft).await
    }

    async fn replace(&self, port: &PluginPort, id: &str, base: u32, draft: Draft) -> Result<Outcome, PluginError> {
        loop {
            let (library, places) = self.library(port).await?;
            let (skill, revision) = library.saved_skill(id)?;
            let current = &skill.current;
            if current.number != base {
                return Ok(Outcome::Outdated { current: current.clone() });
            }
            let changed = saved::changes(&current.files, &draft.files).len();
            if changed == 0 {
                return Ok(Outcome::Unchanged { current: current.clone() });
            }
            let name = &draft.skill.name;
            if *name != current.name {
                check_free(&library, &places, name, Some(id))?;
                let this = |which: Which<'_>| which == Which::Saved { id };
                if let Some(holder) = library.holder(name, this).filter(|_| skill.enabled) {
                    return Err(name_taken(name, holder, &places));
                }
            }
            let next = Version::new(current.number + 1, self.clock.now(), draft.clone());
            let changes = saved::replace(id, skill, revision, next.clone());
            match port.change_values(changes.into()).await {
                Ok(()) => {
                    let skill = SavedSkill { current: next, ..skill.clone() };
                    self.directories_changed(port).await?;
                    return Ok(Outcome::Saved { skill, changed });
                }
                Err(failure) if sources::conflict(&failure) => continue,
                Err(failure) => return Err(failure.into()),
            }
        }
    }

    /// Turns the saved skills `ids` on or off, all or none: turning one on is
    /// refused while another skill of its name is on.
    pub(crate) async fn switch_saved(
        &self,
        port: &PluginPort,
        ids: &BTreeSet<String>,
        enabled: bool,
    ) -> Result<(), PluginError> {
        self.change_saved(port, ids, |library, places, skill| {
            let name = &skill.current.name;
            if enabled
                && !skill.enabled
                && let Some(holder) = library.holder(name, |_| false)
            {
                return Err(name_taken(name, holder, places));
            }
            Ok(SavedSkill { enabled, ..skill.clone() })
        })
        .await
    }

    /// Moves the saved skill `id`, with its versions, to `workspace`, or to
    /// Global without one.
    pub(crate) async fn move_saved(
        &self,
        port: &PluginPort,
        id: &str,
        workspace: Option<WorkspaceId>,
    ) -> Result<(), PluginError> {
        self.change_saved(port, &BTreeSet::from([id.to_owned()]), |_, places, skill| {
            if !places.exists(workspace.as_ref()) {
                return Err(PluginError::refused("workspace_not_found", "The workspace no longer exists"));
            }
            Ok(SavedSkill { workspace: workspace.clone(), ..skill.clone() })
        })
        .await
    }

    /// Writes what `change` makes of each saved skill of `ids`, in one change;
    /// its version in use stays.
    async fn change_saved(
        &self,
        port: &PluginPort,
        ids: &BTreeSet<String>,
        change: impl Fn(&Library, &Places, &SavedSkill) -> Result<SavedSkill, PluginError>,
    ) -> Result<(), PluginError> {
        let _one = self.changing.lock().await;
        loop {
            let (library, places) = self.library(port).await?;
            let mut changes = Vec::new();
            for id in ids {
                let (skill, revision) = library.saved_skill(id)?;
                let changed = change(&library, &places, skill)?;
                if changed != *skill {
                    changes.push(saved::write(id, &changed, Some(revision)));
                }
            }
            if changes.is_empty() {
                return Ok(());
            }
            match port.change_values(changes).await {
                Ok(()) => return self.directories_changed(port).await,
                Err(failure) if sources::conflict(&failure) => continue,
                Err(failure) => return Err(failure.into()),
            }
        }
    }

    /// Deletes the saved skill `id` with every version, which nothing brings
    /// back: only the page asks for it, once the user confirmed that `versions`
    /// versions go. One saved since is not among them, so it refuses then.
    pub(crate) async fn delete_saved(&self, port: &PluginPort, id: &str, versions: u32) -> Result<(), PluginError> {
        let _one = self.changing.lock().await;
        loop {
            let (library, _) = self.library(port).await?;
            let (skill, revision) = library.saved_skill(id)?;
            if skill.current.number != versions {
                return Err(PluginError::refused(
                    "version_outdated",
                    format!("{} was saved meanwhile", skill.current.label()),
                ));
            }
            match saved::remove(port, id, revision).await {
                Ok(()) => return self.directories_changed(port).await,
                Err(failure) if sources::conflict(&failure) => continue,
                Err(failure) => return Err(failure.into()),
            }
        }
    }
}
