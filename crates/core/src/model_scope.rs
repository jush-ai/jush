//! Provider entries, their current catalogs and the user's model choices.

use jush_core_store::StorageError;
use jush_provider_registry::entry::ProviderEntry;
use jush_web_api_protocol::ids::ProviderId;
use jush_web_api_protocol::providers::{Availability, CatalogProvider};
use jush_web_api_protocol::settings::Preferences;

use super::Core;

/// The user's provider entries with their catalogs, and the preferences
/// that hide some of them, read together.
pub struct Scope {
    pub entries: Vec<ProviderEntry>,
    pub catalog: Vec<CatalogProvider>,
    pub preferences: Preferences,
}

impl Scope {
    /// Whether the menu offers the entry of `catalog`: the user has it on
    /// and its models can be used now.
    fn offers(&self, catalog: &CatalogProvider) -> bool {
        !self.preferences.hides_provider(&catalog.provider_id)
            && matches!(catalog.availability, Availability::Available {})
    }

    /// The catalog of `entry`, read with the entries.
    pub fn catalog_of(&self, entry: &ProviderEntry) -> Option<&CatalogProvider> {
        self.catalog
            .iter()
            .find(|catalog| catalog.provider_id == entry.id)
    }

    /// The models the menu offers, by their ids after the entry that offers
    /// them, for an agent that named none of them.
    fn offered(&self) -> String {
        let entries: Vec<String> = self
            .entries
            .iter()
            .filter_map(|entry| {
                let catalog = self.catalog_of(entry).filter(|catalog| self.offers(catalog))?;
                let models: Vec<&str> = catalog
                    .models
                    .iter()
                    .map(|listed| listed.model.id.as_str())
                    .filter(|model| !self.preferences.hides_model(&entry.id, model))
                    .collect();
                (!models.is_empty()).then(|| format!("{} offers {}", entry.label, models.join(", ")))
            })
            .collect();
        if entries.is_empty() {
            "no entry offers a model now".to_owned()
        } else {
            entries.join("; ")
        }
    }

    fn entry(&self, catalog: &CatalogProvider) -> Option<&ProviderEntry> {
        self.entries
            .iter()
            .find(|entry| entry.id == catalog.provider_id)
    }
}

impl Core {
    /// The user's provider entries, their catalogs and preferences now.
    pub async fn scope(&self) -> Result<Scope, StorageError> {
        let services = self.services();
        let entries = self.provider_entries().await?;
        let catalog = services.provider_registry.model_catalog(&entries, false).await;
        let preferences = self.store().preferences().await?;
        Ok(Scope {
            entries,
            catalog,
            preferences,
        })
    }

    /// The provider entries in the user's scope, in the user's order.
    pub async fn provider_entries(&self) -> Result<Vec<ProviderEntry>, StorageError> {
        self.services().vault.entries_for(self.user()).await
    }
}

/// The entry `named`, by its name or its id, that a caller may take
/// `model` of: one the user has on, whose model `model` the user has on.
pub fn named_entry(
    scope: &Scope,
    named: &str,
    model: &str,
) -> Result<ProviderId, String> {
    let entry = crate::provider_settings::named(&scope.entries, named)?;
    if scope.preferences.hides_provider(&entry.id) {
        return Err(hidden_entry(&entry.label));
    }
    if scope.preferences.hides_model(&entry.id, model) {
        return Err(hidden_model(model, &entry.label));
    }
    Ok(entry.id.clone())
}

/// The first of the user's entries, in their order, whose models the menu
/// offers `model` of.
pub fn first_offering(scope: &Scope, model: &str) -> Option<ProviderId> {
    scope.entries.iter().find_map(|entry| {
        let catalog = scope.catalog_of(entry)?;
        let offers = scope.offers(catalog)
            && !scope.preferences.hides_model(&catalog.provider_id, model)
            && catalog.models.iter().any(|listed| listed.model.id == model);
        offers.then(|| entry.id.clone())
    })
}

/// The one entry of the menu that offers `model`.
pub fn offering_entry(
    scope: &Scope,
    model: &str,
) -> Result<ProviderId, String> {
    let listing: Vec<&CatalogProvider> = scope
        .catalog
        .iter()
        .filter(|catalog| catalog.models.iter().any(|listed| listed.model.id == model))
        .collect();
    let offered: Vec<&CatalogProvider> = listing
        .iter()
        .copied()
        .filter(|catalog| {
            scope.offers(catalog) && !scope.preferences.hides_model(&catalog.provider_id, model)
        })
        .collect();
    match offered.as_slice() {
        [catalog] => Ok(catalog.provider_id.clone()),
        [] => {
            let label = |catalog: &CatalogProvider| {
                scope
                    .entry(catalog)
                    .map_or_else(|| catalog.display_name.clone(), |entry| entry.label.clone())
            };
            // The model the user turned off in an entry that is on says
            // more than an entry turned off as a whole.
            let hides = |catalog: &CatalogProvider| {
                scope.preferences.hides_provider(&catalog.provider_id)
            };
            if let Some(catalog) = listing.iter().find(|catalog| {
                !hides(catalog) && scope.preferences.hides_model(&catalog.provider_id, model)
            }) {
                return Err(hidden_model(model, &label(catalog)));
            }
            if let Some(catalog) = listing.iter().find(|catalog| hides(catalog)) {
                return Err(hidden_entry(&label(catalog)));
            }
            if !listing.is_empty() {
                let entries: Vec<String> = listing.iter().map(|catalog| label(catalog)).collect();
                return Err(format!(
                    "model \"{model}\" is offered only by provider entries that cannot run now: {}; {}",
                    entries.join(", "),
                    scope.offered()
                ));
            }
            Err(format!("no provider entry offers the model \"{model}\"; {}", scope.offered()))
        }
        several => {
            let entries: Vec<String> = several
                .iter()
                .map(|catalog| match scope.entry(catalog) {
                    Some(entry) => format!("{} ({})", entry.label, entry.id),
                    None => catalog.provider_id.as_str().to_owned(),
                })
                .collect();
            Err(format!(
                "several provider entries offer the model \"{model}\": {}; name one with --provider",
                entries.join(", ")
            ))
        }
    }
}

/// Why a caller cannot take a model of an entry the user turned off.
fn hidden_entry(entry: &str) -> String {
    format!(
        "the provider entry \"{entry}\" is turned off; choose a model of another, or ask the user to turn the entry on"
    )
}

/// Why a caller cannot take a model the user turned off.
fn hidden_model(model: &str, entry: &str) -> String {
    format!(
        "the model \"{model}\" of \"{entry}\" is turned off; choose another, or ask the user to turn it on"
    )
}
