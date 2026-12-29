import type { Component } from 'vue'
import type { ModelInfo, ModelServiceTier, ProviderInfo } from '../transport/protocol'
import type { TitleText } from '../ui/ui-text'
import { contextLimitOptions, contextOptionLabels, type ContextLimitOption } from './context-limit'
import { fastServiceTier, isFastMode } from './fast-mode'
import {
  composerModel,
  PERSISTENT_EFFORT,
  type ModelSettings,
  type SelectedModel,
} from './model-selection'
import { buildReasoningState, effortWord, reasoningOptionIndex, reasoningOptionLabel } from './reasoning'

/**
 * What the model menu offers for `settings`: each row it shows, null for one it
 * leaves out.
 */
export interface ModelMenuRows {
  /** The available model the settings name, even if its saved effort is gone. */
  selected: SelectedModel | null
  /**
   * The choice of no model of its own at the top, chosen while the settings
   * are none: Parent's Model of a subagent profile, Automatic of the small
   * model.
   */
  standIn: { selected: boolean } | null
  /** Fast Mode, for a model with a Fast tier. */
  fast: { tier: ModelServiceTier; on: boolean } | null
  /**
   * Reasoning, for a model that lists efforts: Off when it can turn thinking
   * off, each fixed effort, and Persistent below a divider when offered.
   */
  reasoning: {
    value: string
    options: { label: TitleText; effort: string; icon: Component; divided?: boolean; selected: boolean }[]
  } | null
  /**
   * Context, for a model whose window offers limits: the full window, then each
   * limit.
   */
  context: {
    value: string
    options: { label: string; window: number; tokens: number | null; selected: boolean }[]
  } | null
  /**
   * Model: the models of each usable provider, the chosen one marked, and
   * those of an incomplete entry too, which cannot be chosen: `unchoosable`
   * is the reason, shown on each dimmed row.
   */
  model: {
    value: string
    groups: {
      provider: ProviderInfo
      unchoosable: string | null
      models: { model: ModelInfo; selected: boolean }[]
    }[]
  }
}

/**
 * The Context row: each option labelled, the applied `limit`'s checked, and
 * the row's value as its checked option reads.
 */
function contextRow(options: ContextLimitOption[], limit: number | null) {
  const labels = contextOptionLabels(options)
  const marked = options.map((option, index) => ({
    ...option,
    label: labels[index],
    selected: limit === option.tokens,
  }))
  return { value: marked.find((option) => option.selected)?.label ?? '', options: marked }
}

/**
 * The rows of the model menu: one derivation for the composer, the profile
 * editor and the small model's menu, so the stand-in at the top, Parent's Model
 * or Automatic, is the only row another menu adds. /
 */
export function modelMenuRows(
  providers: readonly ProviderInfo[],
  models: Record<string, ModelInfo[]>,
  settings: ModelSettings | null | undefined,
  standIn: boolean,
): ModelMenuRows {
  const standInChosen = standIn && !settings
  const choice = settings?.providerId && settings.modelId ? composerModel(providers, models, settings) : null
  const reset = choice?.kind === 'effort-unavailable'
  const selected = choice && (choice.kind === 'ready' || reset) ? choice.selected : null
  const model = selected?.model ?? null
  const effort = settings?.thinkingEffort ?? null

  const tier = fastServiceTier(model)
  const reasoning = buildReasoningState(model)
  const reasoningIndex = reasoning && !reset ? reasoningOptionIndex(reasoning, effort) : -1
  const limit = model?.contextLimit ?? null
  const contextOptions = model ? contextLimitOptions(model, limit) : []

  return {
    selected,
    standIn: standIn ? { selected: standInChosen } : null,
    fast: tier ? { tier, on: isFastMode(model, settings?.serviceTierId) } : null,
    reasoning: reasoning
      ? {
          value: reset ? effortWord(PERSISTENT_EFFORT) : reasoningOptionLabel(reasoning, effort),
          options: reasoning.options.map((option, index) => ({ ...option, selected: index === reasoningIndex })),
        }
      : null,
    context: contextOptions.length
      ? contextRow(contextOptions, limit)
      : null,
    model: {
      // A choice the menu cannot send with still names itself, as the
      // composer's chip does; settings that name no model show none.
      value: choice?.label ?? '',
      groups: providers
        .filter((provider) => (provider.isAvailable || provider.setupReason !== undefined) && (models[provider.id]?.length ?? 0) > 0)
        .map((provider) => ({
          provider,
          unchoosable: provider.isAvailable ? null : provider.setupReason ?? null,
          models: (models[provider.id] ?? []).map((candidate) => ({
            model: candidate,
            // Selecting this same model again restores its current default.
            selected: !reset && selected?.providerId === provider.id && selected.modelId === candidate.id,
          })),
        })),
    },
  }
}
