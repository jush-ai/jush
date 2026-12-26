import { computed, shallowRef, watch, type ComputedRef } from 'vue'
import type { PoolAgentView } from '@jush-ai/web-ui/agent/agent-links'
import type { PoolHistoryEntry } from '../api/generated/web-api'

/** A project's pool: another workflow of the project has another. */
export interface PoolKey {
  projectId: string
  workflowId: string
}

/**
 * The pool workers a conversation's messages and board find: those its
 * metadata lists, which run or are on the board, and ended ones that a message
 * links.
 *
 * A pool keeps every worker it ever had, so the metadata never lists them all:
 * a link to one it lacks reads the pool's history, once for all that are asked
 * for together. A linked worker that ends, and so leaves the metadata, stays as
 * it was last until the history says how it ended, so its link never breaks.
 *
 * `listed` is undefined until the metadata is known; nothing is read before.
 */
export function usePoolWorkers(
  pool: () => PoolKey | null,
  listed: () => readonly PoolAgentView[] | undefined,
  loadHistory: (projectId: string) => Promise<PoolHistoryEntry[]>,
): { workers: ComputedRef<readonly PoolAgentView[]>; find: (number: number) => void } {
  // Shallow: every link looks through thousands of these.
  const ended = shallowRef<readonly PoolAgentView[]>([])
  /** The workers last listed, by number; plain, since links read it as they render. */
  let shown: ReadonlyMap<number, PoolAgentView> | undefined
  /** The numbers links named, and those of them the history was asked for. */
  const linked = new Set<number>()
  const asked = new Set<number>()
  /** The numbers the next read is for. */
  const waiting = new Set<number>()
  let reading = false

  const byNumber = (workers: readonly PoolAgentView[] | undefined) =>
    workers && new Map(workers.map((worker) => [worker.number, worker]))
  const keyOf = () => {
    const at = pool()
    return at && `${at.projectId}/${at.workflowId}`
  }

  watch(keyOf, () => {
    linked.clear()
    asked.clear()
    waiting.clear()
    shown = byNumber(listed())
    ended.value = []
  })
  watch(listed, (workers) => {
    const next = byNumber(workers)
    if (!next) {
      return
    }
    // One that runs again may end another way.
    for (const number of next.keys()) {
      asked.delete(number)
    }
    const left = [...shown ?? []].filter(([number]) => !next.has(number) && linked.has(number))
    shown = next
    if (left.length > 0) {
      const numbers = new Set(left.map(([number]) => number))
      ended.value = [...ended.value.filter((worker) => !numbers.has(worker.number)), ...left.map(([, worker]) => worker)]
      numbers.forEach(ask)
    }
  }, { immediate: true })

  const workers = computed(() => {
    const now = listed() ?? []
    const numbers = new Set(now.map((worker) => worker.number))
    return [...now, ...ended.value.filter((worker) => !numbers.has(worker.number))]
  })

  function ask(number: number): void {
    asked.add(number)
    waiting.add(number)
    if (!reading) {
      reading = true
      // After the render that asks, so its other links ask in the same read.
      queueMicrotask(() => void read())
    }
  }

  async function read(): Promise<void> {
    while (waiting.size > 0) {
      const numbers = [...waiting]
      waiting.clear()
      const at = pool()
      const key = keyOf()
      if (!at) {
        break
      }
      try {
        const entries = await loadHistory(at.projectId)
        if (keyOf() === key) {
          // One that ended since is in the next read.
          const later = ended.value.filter((worker) => waiting.has(worker.number))
          ended.value = [...entries.filter((entry) => !waiting.has(entry.number)).map(endedWorker), ...later]
        }
      }
      catch {
        // The next render of the links asks again.
        if (keyOf() === key) {
          numbers.forEach((number) => asked.delete(number))
        }
      }
    }
    reading = false
  }

  /** A link names worker `number`, as it renders. */
  function find(number: number): void {
    linked.add(number)
    if (shown && !shown.has(number) && !asked.has(number)) {
      ask(number)
    }
  }

  return { workers, find }
}

function endedWorker(entry: PoolHistoryEntry): PoolAgentView {
  return {
    number: entry.number,
    conversationId: entry.conversationId,
    title: entry.title,
    ...(entry.profile === undefined ? {} : { profile: entry.profile }),
    running: false,
    working: false,
    outcome: entry.outcome,
    startedAt: entry.startedAt,
    endedAt: entry.endedAt,
  }
}
