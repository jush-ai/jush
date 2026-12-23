//! An entry and its models as the commands print them.

use jush_shared_types::output::{Cell, Fields, Table};
use jush_shared_types::{FileExtension, EFFORT_OFF};
use jush_web_api_protocol::providers::{Availability, ConfiguredModel, CredentialKind, ModelKind, ProviderDto, SetupPart};
use schemars::JsonSchema;
use serde::Serialize;

use crate::protocol::{self, ModelSource, ServedEntry, ServedModel};

/// An entry as `list` lists it.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListedEntry {
    pub(crate) id: String,
    /// The entry's name as Settings shows it.
    pub(crate) label: String,
    pub(crate) kind: CredentialKind,
    /// Whether its models can be used now, and what it lacks if not.
    pub(crate) status: Availability,
    /// Whether the user turned it off in Settings > Providers.
    pub(crate) hidden: bool,
    pub(crate) models: Vec<ListedModel>,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListedModel {
    id: String,
    display_name: String,
    /// The context window in tokens; null when the catalog does not say.
    context_window: Option<u32>,
    efforts: Vec<String>,
    /// The effort a choice that names none takes: the first one listed.
    default_effort: Option<String>,
    /// Whether `off` turns its thinking off.
    can_turn_off: bool,
    tiers: Vec<String>,
    images: bool,
    /// Whether the calling agent runs on it.
    current: bool,
    /// Whether the user turned it off in Settings > Providers.
    hidden: bool,
}

/// `show --json`, and the answer of `add` and `edit`: the entry as the API
/// answers it, which `edit` patches, with what is not the entry's beside
/// it. Never its key.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ShownEntry {
    #[serde(flatten)]
    pub(crate) entry: ProviderDto,
    /// Whether its models can be used now, and what it lacks if not.
    status: Availability,
    /// Whether the user turned it off in the model menu.
    hidden: bool,
    /// The labels of a subscription's accounts, in In Order's order, for a
    /// user who configures the entries.
    accounts: Vec<String>,
    /// Where the models it offers come from.
    models_from: ModelSource,
    /// The text models it offers now, which the model menu lists.
    catalog: Vec<ShownModel>,
    /// The name of the device its requests go out from, which the text
    /// says in place of its id; the id itself once the device is gone.
    #[serde(skip)]
    through_name: Option<String>,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ShownModel {
    id: String,
    display_name: String,
    context_window: Option<u32>,
    output_limit: Option<u32>,
    efforts: Vec<String>,
    can_turn_off: bool,
    tiers: Vec<String>,
    /// The types the model reads natively: `[]` for none, null when unknown.
    accepted_extensions: Option<Vec<FileExtension>>,
    hidden: bool,
    /// Whether the calling agent runs on it.
    current: bool,
}

impl From<protocol::ListedEntry> for ListedEntry {
    fn from(served: protocol::ListedEntry) -> Self {
        Self {
            id: served.id,
            label: served.label,
            kind: served.kind,
            status: served.status,
            hidden: served.hidden,
            models: served
                .models
                .into_iter()
                .map(|model| ListedModel {
                    id: model.id,
                    display_name: model.display_name,
                    context_window: model.context_window,
                    default_effort: model.efforts.first().cloned(),
                    efforts: model.efforts,
                    can_turn_off: model.can_turn_off,
                    tiers: model.tiers,
                    images: model.reads_images,
                    current: model.current,
                    hidden: model.hidden,
                })
                .collect(),
        }
    }
}

impl From<ServedEntry> for ShownEntry {
    fn from(served: ServedEntry) -> Self {
        Self {
            entry: served.entry,
            status: served.status,
            hidden: served.hidden,
            accounts: served.accounts,
            models_from: served.models_from,
            catalog: served.models.into_iter().map(ShownModel::from).collect(),
            through_name: served.through_name,
        }
    }
}

impl From<ServedModel> for ShownModel {
    fn from(served: ServedModel) -> Self {
        Self {
            id: served.id,
            display_name: served.display_name,
            context_window: served.context_window,
            output_limit: served.output_limit,
            efforts: served.efforts,
            can_turn_off: served.can_turn_off,
            tiers: served.tiers,
            accepted_extensions: served.accepted_extensions,
            hidden: served.hidden,
            current: served.current,
        }
    }
}

/// A list of values as one cell, comma-separated; empty when it has none.
pub(crate) fn list_cell(values: &[String]) -> String {
    values.join(",")
}

/// Efforts as a cell: the model's, and `off` last when thinking can be
/// turned off.
fn efforts_cell(efforts: &[String], can_turn_off: bool) -> String {
    let mut words = efforts.to_vec();
    if can_turn_off {
        words.push(EFFORT_OFF.to_owned());
    }
    list_cell(&words)
}

/// The files a model reads as a cell: missing when unknown, `none` for no
/// file.
pub(crate) fn files_cell(extensions: Option<&[FileExtension]>) -> Cell {
    match extensions {
        None => Cell::from(None::<String>),
        Some([]) => "none".into(),
        Some(extensions) => extensions
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",")
            .into(),
    }
}

/// What an entry's state says: Ready, what it still needs, or why its
/// models cannot be used.
pub(crate) fn state(availability: &Availability) -> String {
    match availability {
        Availability::Available {} => "Ready".to_owned(),
        Availability::Unavailable {
            missing: Some(missing),
            ..
        } => {
            let parts: Vec<&str> = missing
                .iter()
                .map(|part| match part {
                    SetupPart::ApiKey => "an API key",
                    SetupPart::Endpoint => "an endpoint",
                    SetupPart::Models => "a model",
                    SetupPart::Account => "a signed-in account",
                })
                .collect();
            format!("Needs {}", and_list(&parts))
        }
        Availability::Unavailable { message, .. } => format!("Unavailable: {message}"),
    }
}

/// `a`, `a and b`, `a, b and c`.
fn and_list(parts: &[&str]) -> String {
    match parts {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

pub(crate) fn kind_text(kind: CredentialKind) -> &'static str {
    match kind {
        CredentialKind::Subscription => "subscription",
        CredentialKind::ApiKey => "API key",
    }
}

impl ShownEntry {
    /// The text `show` prints: a setting per line, then a row per model.
    pub(crate) fn render(&self) -> String {
        let mut accounts = Table::new(["account"]);
        for account in &self.accounts {
            accounts.row([account.as_str()]);
        }
        let entry = &self.entry;
        // A vendor entry lists each header its vendor documents, empty when
        // it sends none; a compatible entry sends an empty value too.
        let mut headers = Table::new(["header", "value"]);
        let mut sent = 0;
        for header in entry.headers.iter().filter(|header| entry.compatible || !header.value.is_empty()) {
            headers.row([header.name.as_str(), header.value.as_str()]);
            sent += 1;
        }
        let mut models = Table::new([
            "id",
            "context (tokens)",
            "output (tokens)",
            "default effort",
            "efforts",
            "tiers",
            "files",
            "current",
            "hidden",
            "name",
        ]);
        for model in &self.catalog {
            models.row::<Cell>([
                model.id.as_str().into(),
                model.context_window.into(),
                model.output_limit.into(),
                model.efforts.first().into(),
                efforts_cell(&model.efforts, model.can_turn_off).into(),
                list_cell(&model.tiers).into(),
                files_cell(model.accepted_extensions.as_deref()),
                model.current.into(),
                model.hidden.into(),
                model.display_name.as_str().into(),
            ]);
        }
        let api_key = entry.kind == CredentialKind::ApiKey;
        let switch = |on: bool| if on { "on" } else { "off" };
        let search = [
            ("the web", entry.search.web),
            ("X", entry.search.x),
            ("images", entry.search.images),
            ("videos", entry.search.videos),
        ]
        .into_iter()
        .filter_map(|(what, on)| Some(format!("{what} {}", switch(on?))))
        .collect::<Vec<_>>();
        let mut fields = Fields::new();
        fields
            .field("ID", entry.id.as_str())
            .field("Label", entry.label.as_str())
            .field("Kind", kind_text(entry.kind))
            .field("Vendor", entry.vendor_id.as_deref())
            .field("Family", entry.provider_type.as_str())
            .field("Wire", entry.wire_api.map(|wire| wire.to_string()))
            .field("Endpoint", entry.base_url.as_ref().map(|url| url.url().to_string()))
            .field(
                "Connect through",
                entry.connects_through.then(|| self.through_name.as_deref().unwrap_or("Server")),
            )
            .field("Key saved", api_key.then_some(entry.has_api_key));
        if sent > 0 {
            fields.table("Headers", &headers);
        }
        if entry.kind == CredentialKind::Subscription {
            fields.table("Accounts", &accounts);
            fields.field("Rotation", entry.rotation.to_string());
        }
        fields
            .field(
                "Prompt cache lifetime",
                entry.cache_ttl_presets.is_some().then(|| entry.cache_ttl.as_ref().map_or("unspecified", |ttl| ttl.as_str())),
            )
            .field("Searches", (!search.is_empty()).then(|| search.join(", ")))
            .field("Claude Code system prompt", entry.cli_system_prompt.map(switch))
            .field("Status", state(&self.status))
            .field("Hidden", self.hidden)
            .field(
                "Images",
                entry.media.image.shape.map(|shape| format!("{shape}, Image Generation {}", switch(entry.media.image.enabled))),
            )
            .field(
                "Videos",
                entry.media.video.shape.map(|shape| format!("{shape}, Video Generation {}", switch(entry.media.video.enabled))),
            )
            .field(
                "Audio",
                entry.media.audio.shape.map(|shape| format!("{shape}, Audio Generation {}", switch(entry.media.audio.enabled))),
            )
            .field(
                "Models from",
                match self.models_from {
                    ModelSource::List => "list",
                    ModelSource::Vendor => "vendor",
                    ModelSource::Provider => "provider",
                },
            )
            .table("Models", &models);
        let audio: Vec<&ConfiguredModel> =
            entry.models.iter().flat_map(|models| &models.0).filter(|model| model.kind == ModelKind::Audio).collect();
        if !audio.is_empty() {
            let mut table = Table::new(["id", "name"]);
            for model in audio {
                table.row([model.id.as_str(), model.display_name.as_str()]);
            }
            fields.table("Audio models", &table);
        }
        fields.render()
    }
}
