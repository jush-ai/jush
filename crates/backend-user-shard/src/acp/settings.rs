//! A session's conversation before and after it is made: what `session/new`
//! drafts and the first prompt creates, the directory `session/load` may load
//! it from, and its settings, the model and the model's thinking effort as the
//! model menu offers them.

use std::collections::BTreeMap;
use std::path::Path;

use agent_client_protocol_schema::v1::{
    Error, NewSessionRequest, SessionConfigOption, SessionConfigOptionCategory,
    SessionConfigOptionValue, SessionConfigSelectGroup, SessionConfigSelectOption,
};
use jush_core_store::conversation_index::ConversationRecord;
use jush_shared_types::{ModelSelection, THINKING_OFF};
use jush_web_api_protocol::conversations::{ConversationTarget, FirstMessageAnswer, ModelChoice, ModelSettings};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProjectId, WorkspaceId};
use jush_web_api_protocol::listed::{CreateListedConversation, ListedFieldResult, ListedPatch, ListedTarget};
use jush_web_api_protocol::providers::{Availability, CatalogModel, CatalogProvider};
use jush_web_api_protocol::settings::Language;

use super::{failed, invalid};
use crate::list::ConversationList;
use crate::list::conversations::{Made, apply_patch, create};
use crate::list::starting::{effort_of, remember_model, remember_model_of, starting_choices};
use jush_core::Core;

/// The `_meta` key of `session/new` that names the paired device the session's
/// `cwd` is on.
const DEVICE: &str = "jush.dev/device";
/// The id of the model's config option.
const MODEL: &str = "model";
/// The id of the thinking effort's config option.
const EFFORT: &str = "effort";

/// A conversation that `session/new` named and its first prompt makes.
pub(super) struct Draft {
    workspace: WorkspaceId,
    /// The directory of the paired device the editor names; none for the
    /// conversation's own on the Cloud.
    target: Option<ConversationTarget>,
    place: Place,
    settings: ModelSettings,
}

/// Where the draft's conversation will be, which holds what was last chosen
/// there.
enum Place {
    Project(ProjectId),
    /// Outside projects: on the Cloud, or in a device's home.
    Outside,
    /// In a directory that has no project yet, which the creation makes.
    NewProject,
}

/// What `session/new` will make: a conversation in the device's directory
/// the request names, else on the Cloud, with the model a new conversation
/// there starts with. Nothing is made.
pub(super) async fn draft_of(core: &Core, request: NewSessionRequest) -> Result<(ConversationId, Draft), Error> {
    let list = ConversationList::of(core).store();
    let target = match request.meta.as_ref().and_then(|meta| meta.get(DEVICE)) {
        Some(device) => {
            let device = device
                .as_str()
                .and_then(|device| DeviceId::try_from(device).ok())
                .ok_or_else(|| invalid(format!("_meta[\"{DEVICE}\"] is no device's id")))?;
            let path = request
                .cwd
                .to_str()
                .ok_or_else(|| invalid("cwd is not a path in UTF-8"))?
                .to_owned();
            Some(ConversationTarget {
                device,
                path: Some(path),
            })
        }
        None => None,
    };
    // The directory as the conversation will keep it, by which its project is
    // found.
    let target = match target {
        Some(target) => Some(kept(core, target).await?),
        None => None,
    };
    let mut project = None;
    let mut place = Place::Outside;
    // The home, which is kept as no path, is no project's.
    if let Some(ConversationTarget { device, path: Some(path) }) = &target {
        project = list
            .directory_project(device.clone(), path.clone())
            .await
            .map_err(failed)?;
        place = match &project {
            Some(project) => Place::Project(project.id.clone()),
            None => Place::NewProject,
        };
    }
    let workspace = match &project {
        Some(project) => project.workspace.clone(),
        None => list
            .workspaces()
            .await
            .map_err(failed)?
            .into_iter()
            .next()
            .map(|workspace| workspace.id)
            .ok_or_else(|| failed("the account has no workspace"))?,
    };
    let preferences = list.preferences().await.map_err(failed)?;
    let choices = starting_choices(&preferences, project.as_ref());
    let language = preferences.resolved_language();
    let in_project = project.as_ref().map(|project| project.name.as_str());
    // No other model takes the place of one the menu no longer offers.
    let Some(settings) = choices.model else {
        let why = match in_project {
            Some(project) => rust_i18n::t!("acp.model_missing_project", locale = language.tag(), project = project),
            None => rust_i18n::t!("acp.model_missing", locale = language.tag()),
        };
        return Err(invalid(why.into_owned()));
    };
    let menu = model_menu(core).await?;
    let offered = find(&menu, |provider, model| {
        provider.provider_id == settings.provider_id && model.model.id == settings.model_id
    });
    let gone = match offered {
        None => Some((settings.model_id.as_str(), "acp.model_gone", "acp.model_gone_project")),
        Some((_, model))
            if model.model.thinking_for(settings.thinking_effort.as_deref()).is_err()
                || model.model.tier_for(settings.service_tier_id.as_deref()).is_err() =>
        {
            let name = model.model.display_name.as_str();
            Some((name, "acp.settings_gone", "acp.settings_gone_project"))
        }
        Some(_) => None,
    };
    if let Some((name, outside, within)) = gone {
        let why = match in_project {
            Some(project) => rust_i18n::t!(within, locale = language.tag(), model = name, project = project),
            None => rust_i18n::t!(outside, locale = language.tag(), model = name),
        };
        return Err(invalid(why.into_owned()));
    }
    let id = ConversationId::try_from(uuid::Uuid::new_v4().to_string()).expect("a UUID is a conversation's id");
    let draft = Draft {
        workspace,
        target,
        place,
        settings,
    };
    Ok((id, draft))
}

/// Makes the draft's conversation `conversation` with `message`, as the
/// page's first send does, and answers what became of the message.
pub(super) async fn make_draft(
    core: &Core,
    conversation: &ConversationId,
    draft: &Draft,
    message: jush_conversation_lane_protocol::SendMessage,
) -> Result<FirstMessageAnswer, Error> {
    let settings = draft.settings.clone();
    let request = CreateListedConversation {
        id: conversation.clone(),
        workspace_id: draft.workspace.clone(),
        title: None,
        pinned: None,
        model: Some(ModelChoice {
            provider_id: settings.provider_id,
            model_id: settings.model_id,
        }),
        thinking_effort: settings.thinking_effort,
        service_tier_id: settings.service_tier_id.map(Some),
        target: draft.target.clone().map(|target| ListedTarget::Device {
            device_id: target.device,
            path: target.path.unwrap_or_else(|| "~".to_owned()),
        }),
        plugin_options: BTreeMap::new(),
        first_message: Some(message),
    };
    match create(core, request).await.map_err(|refusal| invalid(refusal.to_string()))? {
        Made::New(made) => made.first_message.ok_or_else(|| failed("the message was not admitted")),
        Made::There(_) | Made::Unavailable => Err(failed("the conversation was not created: its id is taken")),
    }
}

/// Refuses a `session/load` of a draft from another directory than the one
/// it will work in. The Cloud's directory is not made yet, so any loads it.
pub(super) async fn check_draft_directory(core: &Core, draft: &Draft, cwd: &Path) -> Result<(), Error> {
    match &draft.target {
        Some(ConversationTarget { device, path: Some(path) }) => check_device_directory(core, device, path, cwd).await,
        _ => Ok(()),
    }
}

/// Refuses a `session/load` of a conversation on a paired device or in a
/// project whose `cwd` is another directory than the one it works in. A
/// Cloud conversation outside a project has no directory an editor could
/// name, so its `cwd` is not compared.
pub(super) async fn check_directory(core: &Core, record: &ConversationRecord, cwd: &Path) -> Result<(), Error> {
    let target = core.device_core().resolve_target(record).await.map_err(failed)?;
    let cloud = ConversationList::of(core).store().cloud();
    if cloud.as_ref() == Some(&target.device) && in_no_project(core, record).await? {
        return Ok(());
    }
    check_device_directory(core, &target.device, &target.path, cwd).await
}

/// `target` as a conversation that goes there keeps it, whose directory the
/// editor must have named as one on its device.
async fn kept(core: &Core, target: ConversationTarget) -> Result<ConversationTarget, Error> {
    let target = core.device_core().destination(target).await.map_err(|refusal| invalid(refusal.to_string()))?;
    let kept = core.store().selected(target).await.map_err(failed)?;
    kept.map_err(|_| failed("the conversation's device is gone"))
}

/// Whether the list has the conversation in no project.
async fn in_no_project(core: &Core, record: &ConversationRecord) -> Result<bool, Error> {
    let row = ConversationList::of(core).store().conversation(record.id.clone()).await.map_err(failed)?;
    Ok(row.is_none_or(|row| row.project.is_none()))
}

/// Refuses `cwd` unless it names the directory `path` on the device
/// `device_id`.
async fn check_device_directory(core: &Core, device_id: &DeviceId, path: &str, cwd: &Path) -> Result<(), Error> {
    let device = core
        .store()
        .device(device_id.clone())
        .await
        .map_err(failed)?
        .ok_or_else(|| failed("the conversation's device is gone"))?;
    let cloud = ConversationList::of(core).store().cloud().as_ref() == Some(device_id);
    if let Some(cwd) = cwd.to_str() {
        let named = ConversationTarget {
            device: device_id.clone(),
            path: Some(cwd.to_owned()),
        };
        let named = kept(core, named).await?;
        let cwd = core.store().execution_target(named).await.map_err(failed)?.path;
        if cwd.trim_end_matches('/') == path.trim_end_matches('/') {
            return Ok(());
        }
    }
    let language = language(core).await;
    // A Cloud project is on the Cloud, which the page names no device.
    let why = if !cloud {
        rust_i18n::t!("acp.other_directory", locale = language.tag(), directory = path, device = device.name)
    } else {
        rust_i18n::t!("acp.other_directory_cloud", locale = language.tag(), directory = path)
    };
    Err(invalid(why.into_owned()))
}

/// The language of the user's pages: the one chosen, or with System the
/// one their page last resolved.
pub(super) async fn language(core: &Core) -> Language {
    let preferences = ConversationList::of(core).store().preferences().await;
    preferences.unwrap_or_default().resolved_language()
}

/// The entries and models the model menu offers: the usable entries the
/// user has not turned off, each with the models not turned off.
async fn model_menu(core: &Core) -> Result<Vec<CatalogProvider>, Error> {
    let preferences = core.store().preferences().await.map_err(failed)?;
    let catalog = core.services().model_catalog(core.user(), false).await.map_err(failed)?;
    Ok(catalog
        .providers
        .into_iter()
        .filter(|provider| {
            matches!(provider.availability, Availability::Available {})
                && !preferences.hides_provider(&provider.provider_id)
        })
        .map(|mut provider| {
            let id = provider.provider_id.clone();
            provider
                .models
                .retain(|model| !preferences.hides_model(&id, &model.model.id));
            provider
        })
        .filter(|provider| !provider.models.is_empty())
        .collect())
}

/// The config options of a draft's session.
pub(super) async fn draft_options(core: &Core, draft: &Draft) -> Result<Vec<SessionConfigOption>, Error> {
    let selection = core
        .chosen_selection(&draft.settings)
        .await
        .map_err(|refusal| invalid(refusal.to_string()))?;
    config_options(core, Some(&selection)).await
}

/// The config options of a session whose conversation infers with
/// `selection`: the model, and its thinking effort when it has efforts.
pub(super) async fn config_options(core: &Core, selection: Option<&ModelSelection>) -> Result<Vec<SessionConfigOption>, Error> {
    let Some(selection) = selection else {
        return Ok(Vec::new());
    };
    let menu = model_menu(core).await?;
    let current = value(&selection.provider_id, &selection.model.id);
    let chosen = find(&menu, |provider, model| {
        value(provider.provider_id.as_str(), &model.model.id) == current
    });
    let mut groups: Vec<SessionConfigSelectGroup> = menu
        .iter()
        .map(|provider| {
            let options = provider
                .models
                .iter()
                .map(|model| {
                    SessionConfigSelectOption::new(
                        value(provider.provider_id.as_str(), &model.model.id),
                        model.model.display_name.clone(),
                    )
                })
                .collect::<Vec<_>>();
            SessionConfigSelectGroup::new(
                provider.provider_id.as_str().to_owned(),
                provider.display_name.clone(),
                options,
            )
        })
        .collect();
    // A model the menu no longer offers still names itself.
    if chosen.is_none() {
        groups.push(SessionConfigSelectGroup::new(
            selection.provider_id.clone(),
            selection.model.name.clone(),
            vec![SessionConfigSelectOption::new(current.clone(), selection.model.name.clone())],
        ));
    }
    let mut options = vec![
        SessionConfigOption::select(MODEL, "Model", current, groups)
            .category(SessionConfigOptionCategory::Model),
    ];
    if let Some((_, model)) = chosen {
        let efforts = model.model.efforts();
        if !efforts.is_empty() {
            let effort = effort_of(selection).unwrap_or_else(|| efforts[0].clone());
            let off = model.model.can_turn_thinking_off().then(|| THINKING_OFF.to_owned());
            let listed = off
                .into_iter()
                .chain(efforts)
                .map(|effort| SessionConfigSelectOption::new(effort.clone(), effort_name(&effort)))
                .collect::<Vec<_>>();
            options.push(
                SessionConfigOption::select(EFFORT, "Reasoning", effort, listed)
                    .category(SessionConfigOptionCategory::ThoughtLevel),
            );
        }
    }
    Ok(options)
}

/// Sets the draft's config option `option` to `chosen`, and remembers the
/// choice where it was made, as the page's composer does. A project that
/// does not exist yet remembers it once the conversation is made.
pub(super) async fn configure_draft(
    core: &Core,
    draft: &mut Draft,
    option: &str,
    chosen: SessionConfigOptionValue,
) -> Result<(), Error> {
    let chosen = value_id(chosen)?;
    let settings = match option {
        MODEL => {
            let menu = model_menu(core).await?;
            let (provider, model) = find_value(&menu, &chosen)?;
            ModelSettings {
                provider_id: provider.provider_id.clone(),
                model_id: model.model.id.clone(),
                thinking_effort: None,
                service_tier_id: None,
            }
        }
        EFFORT => ModelSettings {
            thinking_effort: Some(chosen),
            ..draft.settings.clone()
        },
        _ => return Err(invalid("No such option")),
    };
    core.chosen_selection(&settings)
        .await
        .map_err(|refusal| invalid(refusal.to_string()))?;
    draft.settings = settings.clone();
    let project = match &draft.place {
        Place::Project(project) => Some(project),
        Place::Outside => None,
        Place::NewProject => return Ok(()),
    };
    remember_model(core, project, settings).await.map_err(failed)
}

/// Sets the config option `option` of the conversation to `chosen`, as the
/// page's change of the conversation does, and remembers the choice as the
/// page's composer does.
pub(super) async fn set_config_option(
    core: &Core,
    conversation: &ConversationId,
    option: &str,
    chosen: SessionConfigOptionValue,
) -> Result<ConversationRecord, Error> {
    let chosen = value_id(chosen)?;
    let patch = match option {
        MODEL => {
            let menu = model_menu(core).await?;
            let (provider, model) = find_value(&menu, &chosen)?;
            ListedPatch {
                model: Some(ModelChoice {
                    provider_id: provider.provider_id.clone(),
                    model_id: model.model.id.clone(),
                }),
                ..ListedPatch::default()
            }
        }
        EFFORT => ListedPatch {
            thinking_effort: Some(chosen),
            ..ListedPatch::default()
        },
        _ => return Err(invalid("No such option")),
    };
    let update = apply_patch(core, conversation, patch)
        .await
        .map_err(failed)?
        .ok_or_else(|| Error::resource_not_found(None))?;
    let refused = update.results.into_iter().find_map(|result| match result {
        ListedFieldResult::Failed { message, .. } => Some(message),
        ListedFieldResult::Applied { .. } => None,
    });
    if let Some(message) = refused {
        return Err(invalid(message));
    }
    let record = core
        .store()
        .conversation(conversation.clone())
        .await
        .map_err(failed)?
        .ok_or_else(|| Error::resource_not_found(None))?;
    remember_model_of(core, &record).await.map_err(failed)?;
    Ok(record)
}

fn value_id(chosen: SessionConfigOptionValue) -> Result<String, Error> {
    let SessionConfigOptionValue::ValueId { value } = chosen else {
        return Err(invalid("The option takes one of its values"));
    };
    Ok(value.0.to_string())
}

/// The value that names the model `model` of the entry `provider`.
fn value(provider: &str, model: &str) -> String {
    format!("{provider}/{model}")
}

/// The first model of the menu that `matches`, with its entry.
fn find(
    menu: &[CatalogProvider],
    matches: impl Fn(&CatalogProvider, &CatalogModel) -> bool,
) -> Option<(&CatalogProvider, &CatalogModel)> {
    menu.iter().find_map(|provider| {
        let model = provider.models.iter().find(|model| matches(provider, model))?;
        Some((provider, model))
    })
}

/// The menu's model that the option value `chosen` names.
fn find_value<'a>(menu: &'a [CatalogProvider], chosen: &str) -> Result<(&'a CatalogProvider, &'a CatalogModel), Error> {
    find(menu, |provider, model| {
        value(provider.provider_id.as_str(), &model.model.id) == chosen
    })
    .ok_or_else(|| invalid("The model menu offers no such model"))
}

/// The effort as the model menu names it
/// (`packages/web-ui/src/agent/locales/en.json`, `models.effort`).
fn effort_name(effort: &str) -> String {
    match effort {
        THINKING_OFF => "Off".to_owned(),
        "xhigh" => "Extra High".to_owned(),
        other => {
            let mut letters = other.chars();
            letters
                .next()
                .map(|first| first.to_uppercase().chain(letters).collect())
                .unwrap_or_default()
        }
    }
}
