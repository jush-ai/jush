//! The command context (`crates/command-protocol/src/invocation.rs`): what every
//! declared command of a job or a user stream knows beyond its arguments.
//! The backend is its only source and builds it when the work starts.

use jush_command_protocol::{
    ColorScheme, CommandCaller, CommandContext, CommandLocale,
    DEVICE_SCOPE_PREFIX, PROVIDER_SCOPE_PREFIX,
};
use jush_web_api_protocol::ids::{ConversationId, DeviceId, ProviderId, UserId};

use jush_backend_database::StorageError;
use jush_backend_database::control::ControlService;

/// The locale commands receive until the user's browser reports one.
pub fn default_locale(share_local_time: bool) -> CommandLocale {
    CommandLocale {
        time_zone: "UTC".into(),
        languages: vec!["en-US".into()],
        share_local_time,
    }
}

/// The context of work `caller` starts for `conversation`, whose owner is
/// `user`: the user's reported locale, or the default before one.
pub async fn command_context(
    control: &ControlService,
    user: &UserId,
    conversation: &ConversationId,
    caller: CommandCaller,
) -> Result<CommandContext, StorageError> {
    context(control, user, conversation.to_string(), caller).await
}

/// The context of `user`'s work for the provider entry `provider` that
/// belongs to no conversation, such as installing its CLI
/// (`crates/command-package-subscription-cli/src/lib.rs`): it names the entry.
pub async fn provider_context(
    control: &ControlService,
    user: &UserId,
    provider: &ProviderId,
) -> Result<CommandContext, StorageError> {
    context(
        control,
        user,
        format!("{PROVIDER_SCOPE_PREFIX}{provider}"),
        CommandCaller::User {},
    )
    .await
}

/// The context of what `user` asks of their device `device` outside any
/// conversation: it names the device.
pub async fn device_context(
    control: &ControlService,
    user: &UserId,
    device: &DeviceId,
) -> Result<CommandContext, StorageError> {
    context(control, user, format!("{DEVICE_SCOPE_PREFIX}{device}"), CommandCaller::User {}).await
}

async fn context(
    control: &ControlService,
    user: &UserId,
    scope: String,
    caller: CommandCaller,
) -> Result<CommandContext, StorageError> {
    let Reported {
        locale,
        color_scheme,
    } = reported(control, user).await?;
    Ok(CommandContext {
        conversation: scope,
        caller,
        locale,
        color_scheme,
        settings: control.command_settings(user.clone()).await?,
    })
}

/// The color scheme commands receive until the user's page reports one.
pub const DEFAULT_COLOR_SCHEME: ColorScheme = ColorScheme::Light;

/// What `user`'s commands receive of what their page reported: its
/// browser's locale, with whether the user shares their local time, and the
/// color scheme it shows.
pub struct Reported {
    pub locale: CommandLocale,
    pub color_scheme: ColorScheme,
}

/// What `user`'s page last reported, each part the default before one.
pub async fn reported(control: &ControlService, user: &UserId) -> Result<Reported, StorageError> {
    let preferences = control.preferences(user.clone()).await?;
    let share_local_time = preferences.shares_local_time();
    Ok(Reported {
        locale: match preferences.locale {
            Some(locale) => locale.command_locale(share_local_time),
            None => default_locale(share_local_time),
        },
        color_scheme: preferences.color_scheme.unwrap_or(DEFAULT_COLOR_SCHEME),
    })
}
