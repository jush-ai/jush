import { inject, provide, type InjectionKey } from 'vue'
import { Activity, SquareTerminal } from '@lucide/vue'
import type { TerminalRecord } from './terminals'
import { t } from './locales/text'

/**
 * The command a `shell` call started, by the call's tool-use id, in the
 * transcript a list shows: while the call runs, its live output shows under
 * it, and while the command runs, also after the call returned, its row
 * shimmers.
 */
export type LiveCallLookup = (toolUseId: string) => TerminalRecord | undefined

const liveCallsKey: InjectionKey<LiveCallLookup> = Symbol('live-calls')

export type SetTerminalService = (id: string, service: boolean) => void
const serviceKey: InjectionKey<() => SetTerminalService | undefined> = Symbol('terminal-service')

/** The expanded call and the tab menu offer the same destination. Capture
 * it when the menu opens: a later frame must not reverse the user's choice.
 */
export function commandKindAction(terminal: TerminalRecord | undefined, set: SetTerminalService | undefined) {
  if (!set || terminal?.phase !== 'running' || terminal.stopping || terminal.waitingFor !== undefined
      || terminal.subagentId !== undefined) {
    return undefined
  }
  const service = !terminal.service
  return {
    icon: service ? Activity : SquareTerminal,
    label: service ? t('terminals.toService') : t('terminals.toBackground'),
    run: () => set(terminal.id, service),
  }
}

export function useTerminalService(): () => SetTerminalService | undefined {
  return inject(serviceKey, () => undefined)
}

/**
 * Gives the transcript below its calls' commands; the Agents window gives a
 * subagent's transcript its own.
 */
export function provideLiveCalls(lookup: LiveCallLookup, service: () => SetTerminalService | undefined = () => undefined): void {
  provide(liveCallsKey, lookup)
  provide(serviceKey, service)
}

export function useLiveCalls(): LiveCallLookup {
  return inject(liveCallsKey, () => undefined)
}
