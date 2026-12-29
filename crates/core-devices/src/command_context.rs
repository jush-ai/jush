//! The command context (`crates/command-protocol/src/invocation.rs`): what every
//! declared command of a job or a user stream knows beyond its arguments.
//! The backend is its only source and builds it when the work starts.

use jush_command_protocol::{
    BrowserProfile, ColorScheme, CommandCaller, CommandContext, CommandLocale,
    DEVICE_SCOPE_PREFIX, PROVIDER_SCOPE_PREFIX,
};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProviderId};

use jush_core_store::StorageError;
use jush_core_store::store::CoreStore;

/// The locale commands receive while the preferences hold none.
pub fn default_locale(share_local_time: bool) -> CommandLocale {
    CommandLocale {
        time_zone: "UTC".into(),
        share_local_time,
        languages: vec!["en-US".into()],
    }
}

/// The context of work `caller` starts for `conversation`: the locale a
/// program set, else the reported one, else the default, and the browser
/// profile the conversation names.
pub async fn command_context(
    store: &CoreStore,
    conversation: &ConversationId,
    caller: CommandCaller,
) -> Result<CommandContext, StorageError> {
    let mut context = context(store, conversation.to_string(), caller).await?;
    context.browser_profile = store.conversation(conversation.clone()).await?.map(|record| BrowserProfile {
        name: record.browser_profile.map(|profile| profile.into_string()),
        revision: record.browser_profile_revision,
    });
    Ok(context)
}

/// The context of work for the provider entry `provider` that
/// belongs to no conversation, such as installing its CLI
/// (`crates/command-package-subscription-cli/src/lib.rs`): it names the entry.
pub async fn provider_context(
    store: &CoreStore,
    provider: &ProviderId,
) -> Result<CommandContext, StorageError> {
    context(
        store,
        format!("{PROVIDER_SCOPE_PREFIX}{provider}"),
        CommandCaller::User {},
    )
    .await
}

/// The context of the owner's script on a device, which belongs to no
/// conversation (`crates/core-device-access/src/scripts.rs`): it names the
/// device's scope.
pub async fn device_context(store: &CoreStore, device: &DeviceId) -> Result<CommandContext, StorageError> {
    context(store, format!("{DEVICE_SCOPE_PREFIX}{device}"), CommandCaller::User {}).await
}

async fn context(
    store: &CoreStore,
    scope: String,
    caller: CommandCaller,
) -> Result<CommandContext, StorageError> {
    let Reported {
        locale,
        color_scheme,
    } = reported(store).await?;
    Ok(CommandContext {
        conversation: scope,
        caller,
        locale,
        color_scheme,
        browser_profile: None,
        settings: store.command_settings().await?,
    })
}

/// The color scheme commands receive until the user's page reports one.
pub const DEFAULT_COLOR_SCHEME: ColorScheme = ColorScheme::Light;

/// What commands receive of the user's preferences: the locale, and the color
/// scheme the user's page shows.
pub struct Reported {
    pub locale: CommandLocale,
    pub color_scheme: ColorScheme,
}

/// What the preferences say now, each part the default before one is saved.
pub async fn reported(store: &CoreStore) -> Result<Reported, StorageError> {
    let preferences = store.preferences().await?;
    let share_local_time = preferences.shares_local_time();
    Ok(Reported {
        locale: match preferences.command_locale {
            Some(locale) => CommandLocale { time_zone: locale.time_zone, languages: locale.languages, share_local_time },
            None => default_locale(share_local_time),
        },
        color_scheme: preferences.color_scheme.unwrap_or(DEFAULT_COLOR_SCHEME),
    })
}
