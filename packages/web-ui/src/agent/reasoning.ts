import type { Component } from 'vue'
import { Battery, BatteryCharging, BatteryFull, BatteryLow, BatteryMedium, Gauge, Infinity as InfinityIcon } from '@lucide/vue'
import { upperFirst } from '@jush-agent/utils'
import { find, t } from './locales/text'
import type { ModelInfo } from '../transport/protocol'
import { firstEffort, offersPersistent, PERSISTENT_EFFORT, THINKING_OFF } from './model-selection'
import type { TitleText } from '../ui/ui-text'

export interface ReasoningOption {
  label: TitleText
  /** The effort the option chooses: one the model lists, or thinking off. */
  effort: string
  /** A charge that rises with the effort, as a level meter does. */
  icon: Component
  /** Draws a menu divider above this option, separating Persistent from fixed efforts. */
  divided?: boolean
}

const EFFORT_ICONS: Record<string, Component> = {
  [THINKING_OFF]: Battery,
  minimal: BatteryLow,
  low: BatteryLow,
  medium: BatteryMedium,
  high: BatteryFull,
  xhigh: BatteryCharging,
  max: BatteryCharging,
  persistent: InfinityIcon,
}

export interface ReasoningState {
  /**
   * Off, when the model can turn thinking off, the fixed efforts the model
   * lists, and (when offered and permitted) Persistent separated at the bottom:
   * only choices whose effect the user can tell
   * (`packages/web-ui/src/agent/model-selection.ts`).
   */
  options: ReasoningOption[]
  /** The effort settings that name none hold on this model: its first fixed effort. */
  firstEffort: string
}

/**
 * The charge of an effort, or of thinking off; an effort the table does not
 * name reads as a plain gauge.
 */
export function effortIcon(effort: string): Component {
  return EFFORT_ICONS[effort] ?? Gauge
}

/** An effort as the model menu names it: `high` is High. */
export function effortWord(effort: string): TitleText {
  return find(`models.effort.${effort}`) ?? upperFirst(effort)
}

export function buildReasoningState(
  model: ModelInfo | null | undefined,
  options?: { withoutPersistent?: boolean },
): ReasoningState | null {
  const first = model ? firstEffort(model) : null
  if (!model?.reasoning || first === null)
    return null
  const fixedEfforts = model.reasoning.efforts.filter((effort) => effort !== PERSISTENT_EFFORT)
  const effortOptions = fixedEfforts.map((effort): ReasoningOption => ({
    label: effortWord(effort),
    effort,
    icon: effortIcon(effort),
  }))
  const list: ReasoningOption[] = model.reasoning.canDisable
    ? [{ label: t('models.off'), effort: THINKING_OFF, icon: effortIcon(THINKING_OFF) }, ...effortOptions]
    : [...effortOptions]
  if (!options?.withoutPersistent && offersPersistent(model)) {
    list.push({
      label: effortWord(PERSISTENT_EFFORT),
      effort: PERSISTENT_EFFORT,
      icon: effortIcon(PERSISTENT_EFFORT),
      divided: list.length > 0,
    })
  }
  if (list.length === 0)
    return null
  return { options: list, firstEffort: first }
}

/**
 * The option the effort `effort` shows: its own; else, for none or one the
 * model does not offer, the option of the model's first fixed effort, which a
 * send turns it into.
 */
export function reasoningOptionIndex(state: ReasoningState, effort: string | null): number {
  const selected = state.options.findIndex((option) => option.effort === effort)
  if (selected >= 0)
    return selected
  return state.options.findIndex((option) => option.effort === state.firstEffort)
}

export function reasoningOptionLabel(state: ReasoningState, effort: string | null): string {
  return state.options[reasoningOptionIndex(state, effort)]?.label ?? ''
}

