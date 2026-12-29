//! The core's preferences: the check a locale passes before it is saved, and
//! how a patch merges into what is saved.

use jush_web_api_protocol::settings::SavedLocale;
use jush_web_api_protocol::settings::{ContextLimitChange, ContextLimits, Preferences, PreferencesPatch};
use icu_locale::{Locale, LocaleCanonicalizer};
use icu_time::zone::iana::IanaParserExtended;

/// A patch whose locale, when it has one, names a time zone the backend
/// knows, in its IANA spelling, and holds each language once as its
/// canonical BCP 47 tag, in the order it was given.
#[derive(Debug)]
pub struct CheckedPatch(PreferencesPatch);

/// Why a locale is refused. Each names the field, as a refused body
/// does.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LocaleError {
    #[error("{field}.timeZone: {zone:?} is not a time zone the backend knows")]
    UnknownTimeZone { field: &'static str, zone: String },
    #[error("{field}.languages[{index}]: {tag:?} is not a BCP 47 language tag")]
    MalformedTag {
        field: &'static str,
        index: usize,
        tag: String,
    },
}

pub fn check(mut patch: PreferencesPatch) -> Result<CheckedPatch, LocaleError> {
    if let Some(Some(locale)) = patch.command_locale {
        patch.command_locale = Some(Some(canonical("commandLocale", locale)?));
    }
    Ok(CheckedPatch(patch))
}

/// `locale` with its time zone checked against ICU4X's IANA names, which ignore
/// case, and its tags canonicalized as a web browser's
/// `Intl.getCanonicalLocales` does; a refusal names `field`.
///
/// For example, `zh-cn` becomes `zh-CN`, `iw` becomes `he`, and a tag that
/// repeats an earlier one goes.
pub fn canonical(field: &'static str, locale: SavedLocale) -> Result<SavedLocale, LocaleError> {
    let zone = IanaParserExtended::new().parse(&locale.time_zone);
    if zone.time_zone.is_unknown() {
        return Err(LocaleError::UnknownTimeZone {
            field,
            zone: locale.time_zone,
        });
    }
    let canonicalizer = LocaleCanonicalizer::new_extended();
    let mut languages: Vec<String> = Vec::with_capacity(locale.languages.len());
    for (index, tag) in locale.languages.iter().enumerate() {
        let mut parsed = Locale::try_from_str(tag).map_err(|_| LocaleError::MalformedTag {
            field,
            index,
            tag: tag.clone(),
        })?;
        canonicalizer.canonicalize(&mut parsed);
        let canonical = parsed.to_string();
        if !languages.contains(&canonical) {
            languages.push(canonical);
        }
    }
    Ok(SavedLocale {
        time_zone: zone.normalized.to_owned(),
        languages,
    })
}

/// `preferences` with `patch` applied:
///
/// - A field the patch holds replaces the saved one. The lists of hidden
///   entries and models replace it whole.
/// - A `null` small model goes back to Automatic, and a `null` command
///   locale to UTC and English.
/// - A context limit changes that one model's.
/// - Everything the patch leaves out stays.
pub fn merge(mut preferences: Preferences, CheckedPatch(patch): CheckedPatch) -> Preferences {
    if let Some(command_locale) = patch.command_locale {
        preferences.command_locale = command_locale;
    }
    preferences.share_local_time = patch.share_local_time.or(preferences.share_local_time);
    preferences.color_scheme = patch.color_scheme.or(preferences.color_scheme);
    preferences.resume_at_retry = patch.resume_at_retry.or(preferences.resume_at_retry);
    preferences.resume_after_restart = patch.resume_after_restart.or(preferences.resume_after_restart);
    preferences.compact_idle = patch.compact_idle.or(preferences.compact_idle);
    preferences.idle_compaction_lifetime = patch
        .idle_compaction_lifetime
        .or(preferences.idle_compaction_lifetime);
    preferences.idle_compaction_context = patch
        .idle_compaction_context
        .or(preferences.idle_compaction_context);
    if let Some(hidden) = patch.hidden_providers {
        preferences.hidden_providers = hidden;
    }
    if let Some(hidden) = patch.hidden_models {
        preferences.hidden_models = hidden;
    }
    if let Some(small_model) = patch.small_model {
        preferences.small_model = small_model;
    }
    preferences.small_model_same_provider = patch
        .small_model_same_provider
        .or(preferences.small_model_same_provider);
    if let Some(change) = patch.context_limit {
        set_context_limit(&mut preferences.context_limits, change);
    }
    preferences
}

/// Stores the limit `change` names for its model, or removes the model's
/// limit, and with it its entry's map once that is empty, so a model the
/// user returned to its full window has no stored limit.
fn set_context_limit(limits: &mut ContextLimits, change: ContextLimitChange) {
    let ContextLimitChange {
        provider_id,
        model_id,
        tokens,
    } = change;
    match tokens {
        Some(tokens) => {
            limits
                .entry(provider_id)
                .or_default()
                .insert(model_id, tokens);
        }
        None => {
            let Some(models) = limits.get_mut(&provider_id) else {
                return;
            };
            models.remove(&model_id);
            if models.is_empty() {
                limits.remove(&provider_id);
            }
        }
    }
}
