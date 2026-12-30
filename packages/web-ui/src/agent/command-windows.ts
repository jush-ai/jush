import { computed, ref, shallowRef, watch, watchPostEffect, type ComputedRef, type Ref } from 'vue'
import { Activity, CircleStop, SquareTerminal, X } from '@lucide/vue'
import type { ContextMenuGroup } from '../ui/context-menu'
import type { OwnWindow } from '../windows/SessionWindows.vue'
import { t as windowsText } from '../windows/locales/text'
import { deviceTags, type SessionDevice } from '../windows/device-tags'
import { commandKindOf, isTerminalRunning, runningTerminals, terminalStatus, type CommandKind, type TerminalRecord } from './terminals'
import { t } from './locales/text'
import { commandKindAction, type SetTerminalService } from './live-calls'

export interface CommandScreen {
  kind: CommandKind
  target: HTMLElement
  active: TerminalRecord | null
}

/**
 * A conversation's Running and Services windows: each a tab for every running
 * command of its kind, oldest first, and the ended one it shows (`active`),
 * which its Completed list picks (`ended`). An ended command's tab closes, a
 * running one's stays until the command is ended. Each counts its running
 * commands, and is used once the dock holds a command of its kind.
 *
 * With any tab, one is selected, as in a web browser: the command picked
 * while its tab stays, else the oldest, so a window never stands on no tab.
 * A tab is tagged with its command's device among the conversation's
 * `devices` (`deviceTags`): the device its call named, or the primary
 * device for the main agent's call that named none, as its live frames say.
 * A subagent's command that named none runs on that subagent's device, and
 * one the page knows only from the list of ended commands names no device:
 * neither is tagged, rather than tagged wrong.
 */
export function useCommandWindows(
  terminals: () => readonly TerminalRecord[],
  end: (id: string) => void,
  devices: () => readonly SessionDevice[],
  host: {
    setService: () => SetTerminalService | undefined
    focused: (id: string) => boolean
    show: (id: string) => void
    remove: (id: string) => void
  },
): {
  active: Ref<Record<CommandKind, string | null>>
  /** Each window lends its body to the screen of its selected command. */
  targets: Record<CommandKind, Ref<HTMLElement | null>>
  screens: Ref<CommandScreen[]>
  /** The tab the window of `kind` shows. */
  shown: (kind: CommandKind) => string | null
  /** The ended commands of `kind`, newest first, which its Completed list shows. */
  ended: (kind: CommandKind) => TerminalRecord[]
  /** Shows the command `id` in the window of `kind`. */
  pick: (kind: CommandKind, id: string) => void
  windows: ComputedRef<OwnWindow[]>
} {
  const active = ref<Record<CommandKind, string | null>>({ command: null, service: null })

  function sameList(previous: TerminalRecord[] | undefined, next: TerminalRecord[]): TerminalRecord[] {
    return previous && previous.length === next.length && previous.every((item, i) => item === next[i]) ? previous : next
  }

  function sortEnded(items: readonly TerminalRecord[]): TerminalRecord[] {
    const stamped = items.map((terminal) => ({ terminal, at: Date.parse(terminal.endedAt ?? terminal.startedAt) }))
    stamped.sort((a, b) => b.at - a.at)
    return stamped.map((entry) => entry.terminal)
  }

  // Partition terminals without parsing or sorting ended histories; the taskbar
  // reads only running tabs and presence while closed, and ended histories sort
  // lazily when their Completed menus render.
  const partitioned = computed(() => {
    const all = terminals()
    const runningCommand: TerminalRecord[] = []
    const runningService: TerminalRecord[] = []
    for (const terminal of runningTerminals(all)) {
      ;(commandKindOf(terminal) === 'service' ? runningService : runningCommand).push(terminal)
    }
    const endedCommand: TerminalRecord[] = []
    const endedService: TerminalRecord[] = []
    const byId = new Map<string, TerminalRecord>()
    for (const terminal of all) {
      byId.set(terminal.id, terminal)
      if (!isTerminalRunning(terminal.phase))
        (commandKindOf(terminal) === 'service' ? endedService : endedCommand).push(terminal)
    }
    return {
      byId,
      running: { command: runningCommand, service: runningService },
      ended: { command: endedCommand, service: endedService },
    }
  })

  function computeTabs(kind: CommandKind): TerminalRecord[] {
    const running = partitioned.value.running[kind]
    const currentId = active.value[kind]
    const current = currentId ? partitioned.value.byId.get(currentId) : undefined
    return current && !running.includes(current) && commandKindOf(current) === kind ? [...running, current] : running
  }

  const commandTabs = computed<TerminalRecord[]>((previous) => sameList(previous, computeTabs('command')))
  const serviceTabs = computed<TerminalRecord[]>((previous) => sameList(previous, computeTabs('service')))
  // Preserve unsorted ended-list references so live-command updates do not re-sort unchanged histories.
  const rawEndedCommand = computed<TerminalRecord[]>((previous) => sameList(previous, partitioned.value.ended.command))
  const rawEndedService = computed<TerminalRecord[]>((previous) => sameList(previous, partitioned.value.ended.service))
  const commandEnded = computed<TerminalRecord[]>(() => sortEnded(rawEndedCommand.value))
  const serviceEnded = computed<TerminalRecord[]>(() => sortEnded(rawEndedService.value))
  const commandShown = computed(() => {
    const all = commandTabs.value
    return all.some((tab) => tab.id === active.value.command) ? active.value.command : all[0]?.id ?? null
  })
  const serviceShown = computed(() => {
    const all = serviceTabs.value
    return all.some((tab) => tab.id === active.value.service) ? active.value.service : all[0]?.id ?? null
  })

  function tabs(kind: CommandKind): TerminalRecord[] {
    return kind === 'service' ? serviceTabs.value : commandTabs.value
  }

  function shown(kind: CommandKind): string | null {
    return kind === 'service' ? serviceShown.value : commandShown.value
  }

  function ended(kind: CommandKind): TerminalRecord[] {
    return kind === 'service' ? serviceEnded.value : commandEnded.value
  }

  function pick(kind: CommandKind, id: string): void {
    active.value = { ...active.value, [kind]: id }
  }

  function close(kind: CommandKind, id: string): void {
    active.value = { ...active.value, [kind]: tabs(kind).filter((tab) => tab.id !== id).at(-1)?.id ?? null }
  }

  // Follow a command only when the reader is watching that tab. A change
  // from another page must not raise a minimized or unrelated window.
  for (const kind of ['command', 'service'] as const) {
    const source = kind === 'command' ? 'running' : 'services'
    watch(() => tabs(kind).find((tab) => tab.id === shown(kind)), (_, before) => {
      if (!before || commandKindOf(before) === kind || partitioned.value.byId.get(before.id) !== before)
        return
      const destination = commandKindOf(before)
      if (host.focused(source)) {
        pick(destination, before.id)
        host.show(destination === 'command' ? 'running' : 'services')
      }
      if (!tabs(kind).length && !partitioned.value.ended[kind].length)
        host.remove(source)
    })
  }

  // Place both screens together, after the destination window mounts.
  // Otherwise removing the last tab destroys its xterm before it can move.
  const targets = { command: shallowRef<HTMLElement | null>(null), service: shallowRef<HTMLElement | null>(null) }
  const screens = shallowRef<CommandScreen[]>([])
  watchPostEffect(() => {
    const next: CommandScreen[] = []
    for (const kind of ['command', 'service'] as const) {
      const target = targets[kind].value
      if (target)
        next.push({ kind, target, active: tabs(kind).find((tab) => tab.id === shown(kind)) ?? null })
    }
    screens.value = next
  })

  function menu(kind: CommandKind, terminal: TerminalRecord): () => ContextMenuGroup[] {
    return () => {
      const change = commandKindAction(terminal, host.setService())
      return [
        [
          ...(change ? [change] : []),
          { icon: CircleStop, label: t('terminals.endCommand'), disabled: terminal.phase !== 'running' || terminal.stopping === true, run: () => end(terminal.id) },
        ],
        [{ icon: X, label: t('terminals.closeTab'), disabled: terminal.phase === 'running', run: () => close(kind, terminal.id) }],
      ]
    }
  }

  /** The device of `terminal` by its id, a device the conversation does not list by the name its call gave; null when not known. */
  function deviceOf(terminal: TerminalRecord): string | null {
    const known = devices()
    if (terminal.device !== undefined) {
      return known.find((device) => device.name === terminal.device)?.id ?? terminal.device
    }
    const mainAgentLive = terminal.subagentId === undefined && terminal.toolUseId !== undefined
    return mainAgentLive ? known.find((device) => device.primary)?.id ?? null : null
  }

  function window(kind: CommandKind, id: string, icon: typeof Activity, name: string): OwnWindow {
    const count = partitioned.value.running[kind].length
    const shownTabs = tabs(kind)
    const tags = deviceTags(shownTabs.map(deviceOf), devices())
    return {
      id,
      icon,
      name,
      count,
      used: count > 0 || partitioned.value.ended[kind].length > 0,
      // A running command has the accent's steady dot; a service that runs is
      // in its settled state, so Services has none.
      dot: kind === 'command' && count > 0 ? 'steady' : undefined,
      anchors: true,
      tabs: shownTabs.map((terminal, at) => ({
        id: terminal.id,
        title: terminal.title,
        tag: tags[at] ?? null,
        busy: terminal.stopping === true,
        status: terminalStatus(terminal.phase),
        closable: terminal.phase !== 'running',
        menu: menu(kind, terminal),
      })),
      current: shown(kind),
      select: (tab) => pick(kind, tab),
      closeTab: (tab) => close(kind, tab),
    }
  }

  const windows = computed(() => [
    window('command', 'running', SquareTerminal, windowsText('names.running')),
    window('service', 'services', Activity, windowsText('names.services')),
  ])
  return { active, targets, screens, shown, ended, pick, windows }
}
