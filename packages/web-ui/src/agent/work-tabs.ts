import { closeTabs } from './tab-close'
import { dataChanges } from './work-changes'
import type { BoundTabKind } from './tab-kinds/kind'
import { intentKind, type AnyPluginPage, type TabKind } from '../plugins/page'
import type { IntentRequest } from '../plugins/intents'

/**
 * A tab of the work: a fact, `{ id, kind, device, data }`. What its content
 * is doing is never written here, and `data` means something only to the
 * tab's kind.
 */
export interface WorkTab {
  id: string
  kind: string
  /**
   * The device whose thing it shows, such as a browser's tab or a file of an
   * attached device; absent for a tab that follows the conversation's
   * primary device.
   */
  device?: string
  data: unknown
}

/**
 * What the work shows: what the page selected, and the tabs in their
 * order, which the backend keeps.
 */
export interface TabsState {
  /**
   * The tabs' and pinned kinds' ids the page selected, the newest last
   * (`selectTab`).
   */
  history: readonly string[]
  tabs: readonly WorkTab[]
}

/**
 * The pinned tabs' data, by kind, as the page keeps it in memory: a kind that
 * has none yet shows its first data.
 */
export type PinnedTabs = Readonly<Record<string, unknown>>

export function pinnedData(pinned: PinnedTabs, kind: Pick<BoundTabKind, 'kind' | 'pinned'>): unknown {
  return Object.hasOwn(pinned, kind.kind) ? pinned[kind.kind] : kind.pinned?.data()
}

/**
 * A conversation's work as a page shows it: its tabs and selection, and
 * its pinned tabs' data.
 */
export interface ShownWork {
  tabsState: TabsState
  pinned: PinnedTabs
}

/**
 * What opening an intent does: the kind's window comes to the front on its tab, which
 * takes the selection, its data `pinned` then holds for a pinned kind, or a
 * tab `created` for it.
 */
export interface IntentOutcome {
  selection: string
  pinned: PinnedTabs
  created: WorkTab | null
  /** A tab the strip holds that takes new data, as its kind shows the request. */
  updated: { id: string, data: unknown } | null
}

/**
 * What opening `request` does: the first kind of a page the user has on that
 * opens it shows the data it returns, in its pinned tab or in a tab it creates.
 * `inFront` is the tab of the work's window in front, as the windows say.
 *
 * - When the tab in front is that kind's and the kind, which alone
 *   knows what its data means, would show the same data for the request, the
 *   tab stays as it is, its data the same value, so a second click on a pill or
 *   a link leaves the work showing it.
 * - A kind that keys its tabs selects the tab whose data has the request's key,
 *   where the strip holds one, as a second click on an attachment's card shows
 *   its tab again, and gives it the data the kind shows for the request from
 *   the tab's, as a link to another line of a device's file shown moves its
 *   tab to that line.
 *
 * Null when no kind opens the intent.
 */
export function openIntent(
  shown: ShownWork,
  pages: readonly AnyPluginPage[],
  enabled: (plugin: string) => boolean,
  request: IntentRequest,
  inFront: string | null,
): IntentOutcome | null {
  const kind = intentKind(pages, enabled, request.intent)
  if (!kind) {
    return null
  }
  const { pinned } = shown
  if (!kind.pinned) {
    const tab = shown.tabsState.tabs.find((candidate) => candidate.id === inFront && candidate.kind === kind.kind)
    const parsed = tab ? kind.schema.safeParse(tab.data) : null
    if (tab && parsed?.success && sameData(parsed.data, opened(kind, request, parsed.data))) {
      return { selection: tab.id, pinned, created: null, updated: null }
    }
    const data = opened(kind, request, null)
    const same = keyedTab(kind, shown.tabsState.tabs, data)
    if (same) {
      const held = kind.schema.safeParse(same.data)
      const next = held.success ? opened(kind, request, held.data) : data
      const updated = held.success && sameData(held.data, next) ? null : { id: same.id, data: next }
      return { selection: same.id, pinned, created: null, updated }
    }
    const device = kind.deviceOf?.(data)
    const created = { id: crypto.randomUUID(), kind: kind.kind, ...(device === undefined ? {} : { device }), data }
    return { selection: created.id, pinned, created, updated: null }
  }
  const stored = Object.hasOwn(pinned, kind.kind) ? kind.schema.safeParse(pinned[kind.kind]) : null
  const current = stored?.success ? stored.data : null
  const data = opened(kind, request, current)
  if (inFront === kind.kind && current !== null && sameData(current, data)) {
    return { selection: inFront, pinned, created: null, updated: null }
  }
  return { selection: kind.kind, pinned: { ...pinned, [kind.kind]: data }, created: null, updated: null }
}

/**
 * The tab of `kind` among `tabs` whose data has the key of `data`, when the
 * kind keys its tabs.
 */
function keyedTab(kind: TabKind<unknown>, tabs: readonly WorkTab[], data: unknown): WorkTab | null {
  const { key } = kind
  if (!key) {
    return null
  }
  const wanted = key(data)
  return tabs.find((tab) => {
    if (tab.kind !== kind.kind) {
      return false
    }
    const parsed = kind.schema.safeParse(tab.data)
    return parsed.success && key(parsed.data) === wanted
  }) ?? null
}

/**
 * Whether a kind's data `next` changes nothing of `current`, field by field.
 */
function sameData(current: unknown, next: unknown): boolean {
  return next !== null && typeof next === 'object' && Object.keys(dataChanges(current, { ...next })).length === 0
}

/** The data `kind`'s tab shows for `request`, from what it shows now. */
function opened(kind: TabKind<unknown>, request: IntentRequest, current: unknown): unknown {
  switch (request.intent) {
    case 'file':
      return kind.intents?.file?.(request.payload, current)
    case 'deviceFile':
      return kind.intents?.deviceFile?.(request.payload, current)
    case 'edit':
      return kind.intents?.edit?.(request.payload, current)
    case 'commit':
      return kind.intents?.commit?.(request.payload, current)
    case 'branch':
      return kind.intents?.branch?.(request.payload, current)
    case 'web':
      return kind.intents?.web?.(request.payload, current)
    case 'attachment':
      return kind.intents?.attachment?.(request.payload, current)
    case 'media':
      return kind.intents?.media?.(request.payload, current)
  }
}

/**
 * The state after `ids` close: they leave the tabs and the history, so the
 * windows show what was selected before.
 */
export function removeTabs(state: TabsState, ids: readonly string[]): TabsState {
  return closeTabs(state.tabs, state.history, ids)
}

/**
 * Each tab's highest count of the times something asked that the user see
 * it, as the page last applied it, by tab id; it stands beside the page's
 * selection history.
 */
export type AppliedShows = Readonly<Record<string, number>>

/**
 * The tabs whose kind counts more showings than the page applied, in the
 * work's order, and the record once they are applied: each one's window
 * comes to the front on it, so the last of them shows. Tabs the work no
 * longer has leave the record. Null when no tab asks; the record then stays
 * as it is.
 */
export function pendingShows(
  tabs: readonly WorkTab[],
  pages: readonly AnyPluginPage[],
  enabled: (plugin: string) => boolean,
  applied: AppliedShows,
): { shown: string[]; applied: AppliedShows } | null {
  const kinds = pages.filter((page) => enabled(page.plugin)).flatMap((page) => page.kinds ?? [])
  const counts = tabs.flatMap((tab) => {
    const kind = kinds.find((candidate) => candidate.kind === tab.kind)
    const data = kind?.shows ? kind.schema.safeParse(tab.data) : null
    return kind?.shows && data?.success ? [[tab.id, kind.shows(data.data)] as const] : []
  })
  const shown = counts.filter(([id, count]) => count > (applied[id] ?? 0)).map(([id]) => id)
  if (shown.length === 0) {
    return null
  }
  const present = new Set(tabs.map((tab) => tab.id))
  const kept = Object.entries(applied).filter(([id]) => present.has(id))
  const raised = counts.filter(([id]) => shown.includes(id))
  return { shown, applied: { ...Object.fromEntries(kept), ...Object.fromEntries(raised) } }
}

/**
 * The tabs and pinned kinds whose contents the work keeps on the page: each
 * one once shown, in the order first shown, until it leaves the work
 * (`present` lists the ids it has). The selection joins at the end.
 */
export function keptContents(
  kept: readonly string[],
  selection: string | null,
  present: readonly string[],
): readonly string[] {
  const staying = kept.filter((id) => present.includes(id))
  if (selection !== null && present.includes(selection) && !staying.includes(selection)) {
    return [...staying, selection]
  }
  return staying.length === kept.length ? kept : staying
}
