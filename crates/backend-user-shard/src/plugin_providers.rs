//! What the server answers its `providers` plugin: the user's provider entries
//! for the agents, and their changes, each made through the operations of the
//! settings page (`crates/core/src/provider_settings.rs`), with its checks and
//! its words.

use garde::Validate;
use jush_core::Core;
use jush_core::model_scope::Scope;
use jush_core::provider_settings::{ProviderRefusal, named};
use jush_core_device_access::root_of;
use jush_core_providers::vault::accounts as vault_accounts;
use jush_core_providers::vault::entries::Vault;
use jush_core_sync::Part;
use jush_plugin_providers::protocol::{
    AccountLimit, AccountList, AddedModel, Caller, ConnectsThrough, ListedAccount, ListedEntry, ModelContext, ModelFields, ModelSource,
    RemovedEntry, ServedEntry, ServedModel, StartedList, ToServer,
};
use jush_provider_registry::entry::{EntryCredential, ProviderEntry};
use jush_provider_registry::rotation::ReadAgain;
use jush_shared_types::{AccountInfo, ModelSelection, ThinkingForm, Timestamp, output::one_line, applied_context_limit, context_word, model_reads_images};
use jush_web_api_protocol::error::problems;
use jush_web_api_protocol::ids::{CredentialId, ProviderId};
use jush_web_api_protocol::providers::{
    Availability, CatalogProvider, CredentialKind, ConfiguredModel, ConfiguredModels, CreateProvider, ModelKind, ModelMatch, ProviderPatch,
};
use jush_web_api_protocol::settings::{ContextLimitChange, HiddenModel, PreferencesPatch};
use jush_web_api_protocol::text::Trimmed;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::server_starter::{ServerCore as _, ServerSide};

/// Answers `message` of the plugin; a refusal says why in the words the agent
/// reads.
pub(crate) async fn answer(core: &Core, message: ToServer) -> Result<Value, String> {
    // Agents run commands side by side. A change of a model list reads the
    // whole list and writes it back, so of two at once the later would undo the
    // other: the changes go one after another.
    let _turn = match &message {
        ToServer::List { .. } | ToServer::Entry { .. } | ToServer::Accounts { .. } | ToServer::SearchModels { .. } => None,
        _ => Some(ServerSide::of(core).provider_changes.acquire().await),
    };
    Ok(match message {
        ToServer::List { all, caller } => encode(&list(core, all, caller).await?),
        ToServer::Entry { entry, caller } => encode(&one(core, &entry, caller).await?),
        ToServer::Add { body } => {
            let body: CreateProvider = body_of(body)?;
            encode(&core.services().create_provider(core.user(), body).await.map_err(words)?.id)
        }
        ToServer::Edit { entry, patch } => {
            let entries = core.provider_entries().await.map_err(words)?;
            let id = &named(&entries, &entry)?.id;
            let patch: ProviderPatch = body_of(patch)?;
            core.services().update_provider(core.user(), id.as_str(), patch).await.map_err(words)?;
            encode(id)
        }
        ToServer::Remove { entry } => encode(&remove(core, &entry).await?),
        ToServer::Order { entries } => {
            order(core, &entries).await?;
            Value::Null
        }
        ToServer::ShowInMenu { entry, model, shown } => encode(&show_in_menu(core, &entry, model, shown).await?),
        ToServer::Context { entry, model, limit } => encode(&set_context(core, &entry, model, limit).await?),
        ToServer::Accounts { entries } => encode(&list_accounts(core, entries).await?),
        ToServer::ActivateAccount { entry, account } => encode(&activate_account(core, &entry, &account).await?),
        ToServer::OrderAccounts { entry, accounts } => encode(&order_accounts(core, &entry, &accounts).await?),
        ToServer::SearchModels { query } => {
            encode(&core.services().search_models(core.user(), &query, None).await.map_err(words)?)
        }
        ToServer::AddModel { entry, reference, kind, fields } => {
            encode(&add_model(core, &entry, reference.as_deref(), kind, fields).await?)
        }
        ToServer::EditModel { entry, model, fields } => encode(&edit_model(core, &entry, &model, fields).await?),
        ToServer::RemoveModel { entry, model } => encode(&remove_model(core, &entry, &model).await?),
    })
}

fn encode(answer: &impl Serialize) -> Value {
    serde_json::to_value(answer).expect("an answer encodes as JSON")
}

fn words(error: impl ToString) -> String {
    error.to_string()
}

/// `body` as the settings page's route reads it, checked by its rules.
fn body_of<T: DeserializeOwned + Validate<Context = ()>>(body: Map<String, Value>) -> Result<T, String> {
    let body: T = serde_json::from_value(Value::Object(body)).map_err(words)?;
    body.validate().map_err(|report| problems(&report))?;
    Ok(body)
}

async fn list(core: &Core, all: bool, caller: Option<Caller>) -> Result<Vec<ListedEntry>, String> {
    let scope = core.scope().await.map_err(words)?;
    let current = caller_model(core, caller);
    let listed = scope.entries.iter().filter_map(|entry| {
        let hidden = scope.preferences.hides_provider(&entry.id);
        let catalog = scope.catalog_of(entry).filter(|_| all || !hidden)?;
        Some(ListedEntry {
            id: entry.id.as_str().to_owned(),
            label: entry.label.clone(),
            kind: entry.kind(),
            status: catalog.availability.clone(),
            hidden,
            models: models_of(&scope, entry, current.as_ref()).filter(|model| all || !model.hidden).collect(),
        })
    });
    Ok(listed.collect())
}

async fn one(core: &Core, name: &str, caller: Option<Caller>) -> Result<ServedEntry, String> {
    let scope = core.scope().await.map_err(words)?;
    let entry = named(&scope.entries, name)?;
    serve(core, &scope, entry, caller_model(core, caller).as_ref()).await
}

/// The model the calling agent runs on, while its session is live.
fn caller_model(core: &Core, caller: Option<Caller>) -> Option<ModelSelection> {
    let Caller { conversation, agent } = caller?;
    Some(core.agent().node(&root_of(&conversation), &agent)?.session().model())
}

/// The text models `entry` offers now.
fn models_of<'a>(
    scope: &'a Scope,
    entry: &'a ProviderEntry,
    current: Option<&'a ModelSelection>,
) -> impl Iterator<Item = ServedModel> + 'a {
    let catalog = scope.catalog_of(entry).map(|catalog| &catalog.models[..]).unwrap_or_default();
    catalog.iter().map(move |model| ServedModel {
        id: model.model.id.clone(),
        display_name: model.model.display_name.clone(),
        context_window: model.model.context_window,
        output_limit: model.model.output_limit,
        efforts: model.model.efforts(),
        can_turn_off: model.model.can_turn_thinking_off(),
        tiers: model.model.service_tiers.iter().map(|tier| tier.id.clone()).collect(),
        accepted_extensions: model.model.accepted_extensions.clone(),
        reads_images: model_reads_images(&model.selection.model),
        hidden: scope.preferences.hides_model(&entry.id, &model.model.id),
        current: current
            .is_some_and(|current| current.provider_id == entry.id.as_str() && current.model.id == model.model.id),
    })
}

/// `entry` as the commands print it.
async fn serve(core: &Core, scope: &Scope, entry: &ProviderEntry, current: Option<&ModelSelection>) -> Result<ServedEntry, String> {
    let services = core.services();
    let accounts = match entry.credential {
        EntryCredential::Subscription { .. } if Vault::manages(core.user(), entry) => {
            let accounts = services.vault.accounts(entry.id.clone()).await.map_err(words)?;
            accounts.into_iter().map(|account| account.label).collect()
        }
        _ => Vec::new(),
    };
    let catalog = scope.catalog_of(entry);
    let models_from = match &entry.credential {
        EntryCredential::ApiKey(config) if !services.provider_registry.reads_directory(entry) => {
            // A compatible entry lists only its own models, none at first.
            if config.models.is_some() || config.is_compatible() { ModelSource::List } else { ModelSource::Vendor }
        }
        _ => ModelSource::Provider,
    };
    let through_name = match &entry.through_device {
        Some(id) => {
            let device = core.store().device(id.clone()).await.map_err(words)?;
            Some(device.map_or_else(|| id.as_str().to_owned(), |device| device.name))
        }
        None => None,
    };
    Ok(ServedEntry {
        entry: services.provider_registry.provider_dto(entry),
        status: catalog.map_or_else(
            || Availability::setup(services.provider_registry.missing(entry)),
            |catalog| catalog.availability.clone(),
        ),
        hidden: scope.preferences.hides_provider(&entry.id),
        accounts,
        models_from,
        models: models_of(scope, entry, current).collect(),
        through_name,
    })
}

async fn remove(core: &Core, name: &str) -> Result<RemovedEntry, String> {
    let entries = core.provider_entries().await.map_err(words)?;
    let id = named(&entries, name)?.id.clone();
    let removed = core.services().delete_provider(core.starter(), core.user(), id.as_str()).await.map_err(words)?;
    Ok(RemovedEntry {
        id: removed.id.as_str().to_owned(),
        label: removed.label,
        removed: true,
    })
}

async fn order(core: &Core, names: &[String]) -> Result<(), String> {
    let user = core.user();
    let entries = core.provider_entries().await.map_err(words)?;
    let mut ids = Vec::new();
    for name in names {
        let entry = named(&entries, name)?;
        if !Vault::manages(user, entry) {
            return Err(words(ProviderRefusal::NotConfiguring));
        }
        if !ids.contains(&entry.id) {
            ids.push(entry.id.clone());
        }
    }
    // The order is of the user's own entries: another's, which a shared
    // instance lends them, keep the order their owner gave them.
    for entry in entries.iter().filter(|entry| Vault::manages(user, entry)) {
        if !ids.contains(&entry.id) {
            ids.push(entry.id.clone());
        }
    }
    core.services().order_providers(user, ids).await.map_err(words)
}

/// The catalog of `entry`, when it offers the model `model`.
fn offering<'a>(scope: &'a Scope, entry: &ProviderEntry, model: &str) -> Option<&'a CatalogProvider> {
    scope.catalog_of(entry).filter(|catalog| catalog.models.iter().any(|offered| offered.model.id == model))
}

fn offers_no(entry: &ProviderEntry, model: &str) -> String {
    format!("{} offers no model {model}; `jush providers show {}` lists its models", entry.label, entry.id)
}

/// Turns the entry, or its model `model`, on or off in the model menu, as
/// Settings › Providers' Show in Model Menu does: the saved lists of what
/// the user turned off gain or lose it, read and written in one
/// transaction so a change made beside it stays.
async fn show_in_menu(core: &Core, name: &str, model: Option<String>, shown: bool) -> Result<ProviderId, String> {
    let scope = core.scope().await.map_err(words)?;
    let entry = named(&scope.entries, name)?;
    if let Some(model) = &model {
        if core.services().provider_registry.reads_directory(entry) {
            return Err(format!(
                "--model: {} is shared by another server, whose settings say which of its models it offers",
                entry.label
            ));
        }
        if offering(&scope, entry, model).is_none() {
            return Err(format!("--model: {}", offers_no(entry, model)));
        }
    }
    let provider = entry.id.clone();
    core.store()
        .patch_preferences(move |mut saved| {
            match model {
                Some(model_id) => {
                    saved
                        .hidden_models
                        .retain(|hidden| !(hidden.provider_id == provider && hidden.model_id == model_id));
                    if !shown {
                        saved.hidden_models.push(HiddenModel { provider_id: provider, model_id });
                    }
                }
                None => {
                    saved.hidden_providers.retain(|hidden| *hidden != provider);
                    if !shown {
                        saved.hidden_providers.push(provider);
                    }
                }
            }
            saved
        })
        .await
        .map_err(words)?;
    core.mark(Part::Preferences);
    Ok(entry.id.clone())
}

/// Stores the user's limit on a model, or removes it, as the model menu's
/// Context row does: the same patch of the preferences, read and written
/// in one transaction.
async fn set_context(core: &Core, name: &str, model: String, limit: Option<u32>) -> Result<ModelContext, String> {
    let scope = core.scope().await.map_err(words)?;
    let entry = named(&scope.entries, name)?;
    let catalog = offering(&scope, entry, &model).ok_or_else(|| offers_no(entry, &model))?;
    let offered = catalog.models.iter().find(|offered| offered.model.id == model).expect("the catalog offers the model");
    let Some(window) = offered.model.context_window else {
        return Err(format!(
            "{model}'s window is unknown, so no limit applies to it; `jush providers models edit --context` gives it one"
        ));
    };
    if limit.is_some_and(|tokens| tokens > window) {
        return Err(format!("{model} has a window of {}; give a size up to it, or full", context_word(window)));
    }
    let limit = limit.and_then(|tokens| applied_context_limit(window, Some(tokens)));
    let patch = PreferencesPatch {
        context_limit: Some(ContextLimitChange {
            provider_id: entry.id.clone(),
            model_id: model.clone(),
            tokens: limit,
        }),
        ..PreferencesPatch::default()
    };
    let checked = jush_core::settings::check(patch).map_err(words)?;
    core.store().patch_preferences(move |saved| jush_core::settings::merge(saved, checked)).await.map_err(words)?;
    core.mark(Part::Preferences);
    Ok(ModelContext {
        entry: entry.label.clone(),
        model,
        window,
        limit,
    })
}

/// Resolve the whole list before probing. A user who can only infer with
/// an entry can neither read its accounts nor make the vendor read them.
async fn list_accounts(core: &Core, names: Option<Vec<String>>) -> Result<AccountList, String> {
    let mut answer = AccountList::default();
    let explicit = names.is_some();
    let available = core.provider_entries().await.map_err(words)?;
    let mut entries: Vec<ProviderEntry> = Vec::new();
    match names {
        None => {
            let preferences = core.store().preferences().await.map_err(words)?;
            entries.extend(available.into_iter().filter(|entry| {
                entry.kind() == CredentialKind::Subscription && Vault::manages(core.user(), entry)
                    && !preferences.hides_provider(&entry.id)
            }));
        }
        Some(names) => {
            for name in names {
                let entry = named(&available, &name)?;
                if entry.kind() == CredentialKind::ApiKey {
                    answer.notes.push(format!("{} has an API key, and no accounts", entry.label));
                } else if !Vault::manages(core.user(), entry) {
                    answer.notes.push(format!("the accounts of {} are shown to the user who configures it", entry.label));
                } else if !entries.iter().any(|listed| listed.id == entry.id) {
                    entries.push(entry.clone());
                }
            }
        }
    }
    let registry = &core.services().provider_registry;
    let read = futures_util::future::join_all(entries.iter().map(|entry| registry.candidates(entry, ReadAgain::OldLimits))).await;
    // One moment after the last read, so a limit that reset meanwhile is
    // whole in every column.
    let now = registry.now();
    answer.limits_at = Some(now);
    for (entry, read) in entries.iter().zip(read) {
        let (candidates, mut warnings) = match read {
            Ok(candidates) => (candidates, Vec::new()),
            // The accounts still list, with their kept reports.
            Err(error) => (Vec::new(), vec![format!("the limits of {} could not be read: {}", entry.label, reason(&error))]),
        };
        let listed = accounts_of(core, entry, Some(now)).await?;
        if explicit && listed.is_empty() {
            let what = format!("{} has no account; the user signs in to one in Settings > Providers", entry.label);
            answer.notes.push(what);
        }
        for account in &listed {
            let unread = candidates.iter().find(|candidate| candidate.id.as_str() == account.id).and_then(|candidate| candidate.unread.as_ref());
            if account.signed_out {
                warnings.push(format!(
                    "the vendor signed {} of {} out; the user signs in to it again in Settings > Providers",
                    account.label, entry.label
                ));
            } else if let Some(error) = unread {
                warnings.push(format!("the limits of {} of {} could not be read: {}", account.label, entry.label, reason(error)));
            }
        }
        answer.warnings.extend(warnings);
        answer.accounts.extend(listed);
    }
    Ok(answer)
}

/// `error` as a warning says it: on one line, and its first 300 characters.
/// A subscription's command-line tool can fail with 64 KiB of its own output,
/// which the agent would read at each call until the account is read again;
/// the server's log has it whole.
fn reason(error: &impl ToString) -> String {
    let words = one_line(&error.to_string());
    match words.char_indices().nth(300) {
        Some((end, _)) => format!("{}…", &words[..end]),
        None => words,
    }
}

/// The entry `name` names, when the user manages it: changing its accounts
/// is the configuring user's, as in Settings.
async fn managed(core: &Core, name: &str) -> Result<ProviderEntry, String> {
    let entries = core.provider_entries().await.map_err(words)?;
    let id = named(&entries, name)?.id.clone();
    core.services().managed_entry(core.user(), id.as_str()).await.map_err(words)
}

async fn activate_account(core: &Core, name: &str, account: &str) -> Result<AccountList, String> {
    let entry = managed(core, name).await?;
    let services = core.services();
    let listed = vault_accounts::list(&services.vault, &entry, true).await.map_err(words)?;
    let account = account_named(&listed.accounts, account)?;
    {
        let _held = services.hold_entry(&entry).map_err(words)?;
        vault_accounts::activate(&services.vault, &services.provider_registry, &entry, account).await.map_err(words)?;
    }
    let entry = managed(core, entry.id.as_str()).await?;
    Ok(AccountList { accounts: accounts_of(core, &entry, None).await?, ..AccountList::default() })
}

async fn order_accounts(core: &Core, name: &str, accounts: &[String]) -> Result<AccountList, String> {
    let entry = managed(core, name).await?;
    let services = core.services();
    let listed = vault_accounts::list(&services.vault, &entry, true).await.map_err(words)?;
    let order = accounts.iter().map(|named| account_named(&listed.accounts, named)).collect::<Result<Vec<_>, _>>()?;
    {
        let _held = services.hold_entry(&entry).map_err(words)?;
        vault_accounts::reorder(&services.vault, &entry, order).await.map_err(words)?;
    }
    Ok(AccountList { accounts: accounts_of(core, &entry, None).await?, ..AccountList::default() })
}

/// The account `named` names among `accounts`: by its id, else by its
/// label, which must name one alone.
fn account_named(accounts: &[AccountInfo], named: &str) -> Result<CredentialId, String> {
    let account = match accounts.iter().find(|account| account.id == named) {
        Some(account) => account,
        None => {
            let matching: Vec<&AccountInfo> = accounts.iter().filter(|account| account.label == named).collect();
            match matching.as_slice() {
                [account] => *account,
                [] => {
                    return Err(format!(
                        "no account is labeled or has the id \"{named}\"; `jush providers accounts list` lists them"
                    ));
                }
                several => {
                    let ids: Vec<&str> = several.iter().map(|account| account.id.as_str()).collect();
                    return Err(format!(
                        "several accounts are labeled \"{named}\"; name one by its id: {}",
                        ids.join(", ")
                    ));
                }
            }
        }
    };
    CredentialId::try_from(account.id.as_str()).map_err(words)
}

/// The accounts may have changed while the probes ran. Use the current
/// order and only the latest report still belonging to each account.
async fn accounts_of(
    core: &Core, entry: &ProviderEntry, limits: Option<Timestamp>,
) -> Result<Vec<ListedAccount>, String> {
    let registry = &core.services().provider_registry;
    let cloud = &core.server_services().cloud;
    let mut accounts = Vec::new();
    for record in registry.store().accounts(entry.id.clone()).await.map_err(words)? {
        let connects_through = if registry.cli(entry).is_some() {
            let machine = record.device.as_ref().and_then(|device| cloud.account_machine(device));
            Some(match machine.and_then(|machine| machine.proxy) {
                Some(proxy) => ConnectsThrough::Proxy {
                    name: cloud.proxy_name(&proxy).await.map_err(words)?.unwrap_or_else(|| proxy.to_string()),
                },
                None => ConnectsThrough::Server,
            })
        } else { None };
        let snapshot = registry.quotas().latest(&entry.id, &record);
        let windows = snapshot.as_ref().filter(|_| !record.signed_out).map_or(&[][..], |snapshot| &snapshot.windows);
        accounts.push(ListedAccount {
            entry_id: entry.id.as_str().to_owned(),
            entry: entry.label.clone(),
            active: entry.active() == Some(&record.id),
            id: record.id.into_string(),
            label: record.label,
            signed_out: record.signed_out,
            connects_through,
            limits: limits.map(|now| windows.iter().map(|window| AccountLimit::at(window, now)).collect()),
            plan: snapshot.and_then(|snapshot| snapshot.plan).map(|plan| plan.label),
        });
    }
    Ok(accounts)
}

async fn add_model(
    core: &Core,
    name: &str,
    reference: Option<&str>,
    kind: ModelKind,
    fields: ModelFields,
) -> Result<AddedModel, String> {
    let scope = core.scope().await.map_err(words)?;
    let entry = named(&scope.entries, name)?;
    wire_fields_for(entry, &fields)?;
    // An entry that follows its vendor's list starts its own from the
    // models the vendor offers now, so adding one removes none.
    let (mut models, starts) = match list_of(entry)? {
        Some(models) => (models, false),
        None => (vendor_list(&scope, entry), true),
    };
    let found = match reference {
        Some(reference) => {
            let found = core.services().models_dev_model(reference).await.map_err(words)?;
            Some(found.ok_or_else(|| {
                format!("models.dev lists no model \"{reference}\"; `jush providers models search` finds one")
            })?)
        }
        None => None,
    };
    let mut model = new_model(found.as_ref(), kind, fields)?;
    if starts {
        // The vendor's own copy of the model gives way to the one added.
        models.retain(|listed| listed.id != model.id);
    }
    // A taken id takes the first free suffix (`crates/core/src/provider_settings.rs`).
    if models.iter().any(|listed| listed.id == model.id) {
        let id = (2..)
            .map(|number| format!("{}-{number}", model.id.as_str()))
            .find(|id| models.iter().all(|listed| listed.id.as_str() != id))
            .expect("a list holds finitely many models");
        model.id = Trimmed::from(id);
    }
    models.push(model.clone());
    // A compatible entry followed no vendor's list before its first model.
    let started =
        (starts && !compatible(entry)).then(|| StartedList { entry: entry.label.clone(), models: models.len() });
    write_list(core, entry, models).await?;
    Ok(AddedModel { model, started })
}

/// The models the entry's vendor offers now, as a configured list holds
/// them.
fn vendor_list(scope: &Scope, entry: &ProviderEntry) -> Vec<ConfiguredModel> {
    let catalog = scope.catalog_of(entry).map(|catalog| &catalog.models[..]).unwrap_or_default();
    catalog
        .iter()
        .map(|model| {
            let model = &model.model;
            ConfiguredModel {
                kind: ModelKind::Text,
                id: Trimmed::from(model.id.clone()),
                display_name: Trimmed::from(model.display_name.clone()),
                context_window: model.context_window,
                output_limit: model.output_limit,
                thinking_efforts: model.efforts(),
                accepted_extensions: model.accepted_extensions.clone(),
                fast_tier: model.service_tiers.iter().find(|tier| tier.fast).map(|tier| tier.id.clone()),
                thinking_form: model.thinking_form,
                interleaved_thinking: model.interleaved_thinking,
            }
        })
        .collect()
}

async fn edit_model(core: &Core, name: &str, id: &str, fields: ModelFields) -> Result<ConfiguredModel, String> {
    let entries = core.provider_entries().await.map_err(words)?;
    let entry = named(&entries, name)?;
    wire_fields_for(entry, &fields)?;
    let mut models = owned_list(entry)?;
    let index = listed(entry, &models, id)?;
    let model = &mut models[index];
    if let Some(id) = fields.id {
        model.id = Trimmed::from(id);
    }
    if let Some(name) = fields.name {
        model.display_name = Trimmed::from(name);
    }
    if let Some(context) = fields.context {
        model.context_window = Some(context);
    }
    if let Some(output) = fields.output {
        model.output_limit = output;
    }
    if let Some(efforts) = fields.efforts {
        model.thinking_efforts = efforts;
    }
    if let Some(extensions) = fields.extensions {
        model.accepted_extensions = extensions;
    }
    if let Some(form) = fields.thinking {
        model.thinking_form = form;
    }
    if let Some(on) = fields.interleaved_thinking {
        model.interleaved_thinking = on;
    }
    if let Some(tier) = fields.fast_tier {
        model.fast_tier = tier;
    }
    let model = model.clone();
    write_list(core, entry, models).await?;
    Ok(model)
}

async fn remove_model(core: &Core, name: &str, id: &str) -> Result<ConfiguredModel, String> {
    let entries = core.provider_entries().await.map_err(words)?;
    let entry = named(&entries, name)?;
    let mut models = owned_list(entry)?;
    let index = listed(entry, &models, id)?;
    let model = models.remove(index);
    write_list(core, entry, models).await?;
    Ok(model)
}

/// The entry's own model list, which a subscription entry has none of;
/// none for an entry whose models come from elsewhere.
fn list_of(entry: &ProviderEntry) -> Result<Option<Vec<ConfiguredModel>>, String> {
    match &entry.credential {
        EntryCredential::ApiKey(config) => Ok(config.models.clone().map(|models| models.0)),
        EntryCredential::Subscription { .. } => Err(words(ProviderRefusal::OwnModels(entry.label.clone()))),
    }
}

/// Whether `entry` is a compatible API, whose models are the ones the user
/// adds.
fn compatible(entry: &ProviderEntry) -> bool {
    matches!(&entry.credential, EntryCredential::ApiKey(config) if config.is_compatible())
}

/// Refuses `--thinking` and `--interleaved-thinking` but on a compatible
/// entry: a vendor's model takes both from models.dev, as Edit Model shows
/// neither for it.
fn wire_fields_for(entry: &ProviderEntry, fields: &ModelFields) -> Result<(), String> {
    if compatible(entry) || fields.thinking.is_none() && fields.interleaved_thinking.is_none() {
        return Ok(());
    }
    Err(format!(
        "--thinking and --interleaved-thinking set a compatible API's model; {}'s models take both from models.dev",
        entry.label
    ))
}

/// The entry's own model list, which `models edit` and `remove` change.
fn owned_list(entry: &ProviderEntry) -> Result<Vec<ConfiguredModel>, String> {
    list_of(entry)?.ok_or_else(|| {
        format!(
            "{} has no model list of its own: its models come from its vendor or its provider; `jush providers models add` starts one",
            entry.label
        )
    })
}

/// Where the model `id` is in `models`.
fn listed(entry: &ProviderEntry, models: &[ConfiguredModel], id: &str) -> Result<usize, String> {
    models.iter().position(|model| model.id.as_str() == id).ok_or_else(|| {
        format!("{} has no model \"{id}\" in its list; `jush providers show {}` shows it", entry.label, entry.id)
    })
}

/// Saves `models` as the entry's list through the settings page's path,
/// checked by the page's rules.
async fn write_list(core: &Core, entry: &ProviderEntry, models: Vec<ConfiguredModel>) -> Result<(), String> {
    let patch = ProviderPatch {
        models: Some(Some(ConfiguredModels(models))),
        ..ProviderPatch::default()
    };
    patch.validate().map_err(|report| problems(&report))?;
    core.services().update_provider(core.user(), entry.id.as_str(), patch).await.map_err(words)?;
    Ok(())
}

/// A new model: `found`'s facts, with what `fields` set over them.
fn new_model(found: Option<&ModelMatch>, kind: ModelKind, fields: ModelFields) -> Result<ConfiguredModel, String> {
    let id = fields
        .id
        .or_else(|| found.map(|found| found.id.clone()))
        .ok_or("id: give the model's id with --id, or a search match")?;
    let display_name = fields
        .name
        .or_else(|| found.map(|found| found.display_name.clone()))
        .unwrap_or_else(|| id.clone());
    // A model that is not text has only its ID and name.
    if kind != ModelKind::Text {
        return Ok(ConfiguredModel {
            kind,
            id: Trimmed::from(id),
            display_name: Trimmed::from(display_name),
            context_window: None,
            output_limit: None,
            thinking_efforts: Vec::new(),
            accepted_extensions: None,
            fast_tier: None,
            thinking_form: ThinkingForm::default(),
            interleaved_thinking: false,
        });
    }
    Ok(ConfiguredModel {
        kind,
        id: Trimmed::from(id),
        display_name: Trimmed::from(display_name),
        context_window: fields.context.or_else(|| found.and_then(|found| found.context_window)),
        output_limit: match fields.output {
            Some(output) => output,
            None => found.and_then(|found| found.output_limit),
        },
        thinking_efforts: match fields.efforts {
            Some(efforts) => efforts,
            None => found.map(|found| found.thinking_efforts.clone()).unwrap_or_default(),
        },
        accepted_extensions: match fields.extensions {
            Some(extensions) => extensions,
            None => found.and_then(|found| found.accepted_extensions.clone()),
        },
        fast_tier: fields.fast_tier.flatten(),
        thinking_form: fields.thinking.or_else(|| found.map(|found| found.thinking_form)).unwrap_or_default(),
        interleaved_thinking: fields
            .interleaved_thinking
            .or_else(|| found.map(|found| found.interleaved_thinking))
            .unwrap_or(false),
    })
}
