//! The preferences of the user's pages: one value for a page, in two places.
//! The core keeps what it acts on (`crates/core/src/settings.rs`), and the
//! server's own database the rest (`crates/backend-product-store`).
//!
//! The browser's time zone and languages are both: the server keeps what the
//! browser reported, and has the core run commands in it.

use jush_backend_product_store::ProductStore;
use jush_core::settings::{self, LocaleError};
use jush_core::Core;
use jush_core_store::StorageError;
use jush_core_store::store::CoreStore;
use jush_core_sync::Part;
use jush_web_api_protocol::settings::PreferencesPatch;
use jush_web_api_protocol::web_preferences::{PagePreferences, PagePreferencesPatch, WebPreferences, WebPreferencesPatch};

use crate::list::ConversationList;

/// Why a change of the preferences was not made.
#[derive(Debug, thiserror::Error)]
pub enum PreferencesError {
    #[error(transparent)]
    Locale(#[from] LocaleError),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// The preferences now, from the core's store `core` and the server's own
/// `product`.
pub async fn page_preferences(core: &CoreStore, product: &ProductStore) -> Result<PagePreferences, StorageError> {
    Ok(PagePreferences {
        core: core.preferences().await?,
        web: product.preferences().await?,
    })
}

/// Applies `patch`, each field where it is kept, and answers the preferences
/// then. A locale that names no time zone the core knows, or a malformed
/// language tag, changes nothing.
pub async fn patch_page_preferences(core: &Core, patch: PagePreferencesPatch) -> Result<PagePreferences, PreferencesError> {
    let PagePreferencesPatch { core: mut acted, mut web } = patch;
    if let Some(reported) = &mut web.locale {
        let known = settings::canonical("locale", reported.clone().command_locale())?;
        reported.time_zone = known.time_zone.clone();
        reported.languages = known.languages.clone();
        acted.command_locale = Some(Some(known));
    }
    let acted_on = acted != PreferencesPatch::default();
    let acted = settings::check(acted)?;
    let product = ConversationList::of(core).store();
    // The core first: a stop between the two writes leaves the browser's
    // report unsaved, so its page reports again. Each write tells the pages,
    // also when the other fails.
    if acted_on {
        core.store().patch_preferences(move |saved| settings::merge(saved, acted)).await?;
        core.mark(Part::Preferences);
    }
    if web != WebPreferencesPatch::default() {
        product.patch_preferences(move |saved| merge(saved, web)).await?;
        core.mark(Part::Preferences);
    }
    Ok(page_preferences(core.store(), product).await?)
}

/// `preferences` with `patch` applied:
///
/// - A field the patch holds replaces the saved one.
/// - An appearance changes key by key.
/// - A `null` shortcut removes that override; a set's change leaves the other
///   set as it is.
/// - Everything the patch leaves out stays.
fn merge(mut preferences: WebPreferences, patch: WebPreferencesPatch) -> WebPreferences {
    if let Some(appearance) = patch.appearance {
        let saved = &mut preferences.appearance;
        saved.theme = appearance.theme.or(saved.theme);
        saved.tone = appearance.tone.or(saved.tone);
        saved.accent = appearance.accent.or(saved.accent);
        saved.font_size = appearance.font_size.or(saved.font_size);
    }
    if let Some(sets) = patch.shortcuts {
        for (change, saved) in [
            (sets.mac, &mut preferences.shortcuts.mac),
            (sets.pc, &mut preferences.shortcuts.pc),
        ] {
            let Some(change) = change else { continue };
            for (change, override_) in [
                (change.new, &mut saved.new),
                (change.sidebar, &mut saved.sidebar),
                (change.settings, &mut saved.settings),
                (change.search, &mut saved.search),
                (change.search_files, &mut saved.search_files),
                (change.find, &mut saved.find),
                (change.workspace1, &mut saved.workspace1),
                (change.workspace2, &mut saved.workspace2),
                (change.workspace3, &mut saved.workspace3),
                (change.workspace4, &mut saved.workspace4),
                (change.workspace5, &mut saved.workspace5),
                (change.workspace6, &mut saved.workspace6),
                (change.workspace7, &mut saved.workspace7),
                (change.workspace8, &mut saved.workspace8),
                (change.workspace9, &mut saved.workspace9),
            ] {
                if let Some(keys) = change {
                    *override_ = keys;
                }
            }
        }
    }
    preferences.last_model = patch.last_model.or(preferences.last_model);
    preferences.last_project_device = patch.last_project_device.or(preferences.last_project_device);
    preferences.language = patch.language.or(preferences.language);
    preferences.locale = patch.locale.or(preferences.locale);
    preferences.send_while_running = patch.send_while_running.or(preferences.send_while_running);
    preferences.enter_on_phone = patch.enter_on_phone.or(preferences.enter_on_phone);
    preferences.show_unexpected_errors = patch.show_unexpected_errors.or(preferences.show_unexpected_errors);
    preferences.multi_account_warned = patch.multi_account_warned.or(preferences.multi_account_warned);
    preferences.suggested_replies = patch.suggested_replies.or(preferences.suggested_replies);
    preferences.output_speed = patch.output_speed.or(preferences.output_speed);
    preferences.taskbar_pins = patch.taskbar_pins.or(preferences.taskbar_pins);
    preferences.file_tree = patch.file_tree.or(preferences.file_tree);
    preferences
}
