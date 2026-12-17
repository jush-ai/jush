import { onScopeDispose, shallowReactive, watch } from 'vue'
import { CHROME_ENTER_MS } from '../ui/chrome-enter'
import { keptComputed } from '../infra/keep-same'
import type { MessageListBlock } from './pending-steers'
import { drawnAsFunctionalBlock } from './row-key'

/**
 * A row or an open run's step enters as it joins a live list. A null scope
 * means the list is not live: opening, catching up, reading an older window,
 * or folded. A new scope always starts with its rows already in place.
 */
export function useChromeEntrance<Row extends MessageListBlock>(
  rows: () => readonly Row[],
  keyOf: (row: Row) => string,
  liveScope: () => string | null,
  kind: 'rows' | 'steps' = 'rows',
): (key: string) => boolean {
  const keys = keptComputed(() => liveScope() === null ? [] : rows().map((row) => row.type === 'history_edge' ? null : keyOf(row)))
  const entering = shallowReactive(new Map<string, ReturnType<typeof setTimeout>>())

  function clear(): void {
    for (const timer of new Set(entering.values()))
      clearTimeout(timer)
    entering.clear()
  }
  onScopeDispose(clear)

  watch([liveScope, keys], ([scope, now], [previous, before]) => {
    if (scope === null || scope !== previous) {
      clear()
      return
    }
    const held = new Set(before)
    // The loading indicator can stay ahead of an entire page of older rows.
    // Only the first retained content row tells where that page ends. New
    // work can arrive before a queued message, not just at the very end.
    held.delete(null)
    const first = now.findIndex((key) => held.has(key))
    if (held.size && first < 0) {
      clear()
      return
    }
    // Parallel calls join an open run in their original order, so the
    // first call to start can finish last and join before the others.
    const from = kind === 'steps' ? 0 : first + 1
    const current = rows()
    const joined: string[] = []
    for (let i = from; i < now.length; i += 1) {
      const key = now[i]
      if (key == null || held.has(key))
        continue
      const row = current[i]!
      const block = row.type === 'work_group' ? row.steps[0]! : row
      if (drawnAsFunctionalBlock(row) && !('light' in block && block.light))
        joined.push(key)
    }
    if (joined.length === 0)
      return
    // One update can bring several steps. Expire the batch together, without
    // copying a growing set per step or remembering every row ever visited.
    const timer = setTimeout(() => {
      for (const key of joined) {
        if (entering.get(key) === timer)
          entering.delete(key)
      }
    }, CHROME_ENTER_MS)
    for (const key of joined)
      entering.set(key, timer)
  })
  return (key) => entering.has(key)
}
