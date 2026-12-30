import { computed, shallowRef, watch, type ComputedRef } from 'vue'
import type { PoolAgentView } from '@jush-ai/web-ui/agent/agent-links'
import type { PoolHistoryEntry } from '../api/generated/web-api'

/** A project's pool: another workflow of the project has another. */
export interface PoolKey {
  projectId: string
  workflowId: string
  historyCount: number
}

/**
 * Only old numeric links can need a history read. The roster includes
 * all collisions with current members. A number absent there can name
 * several ended workers; never prefer one just because it ended later.
 */
export function usePoolWorkers(
  pool: () => PoolKey | null,
  listed: () => readonly PoolAgentView[] | undefined,
  loadHistory: (projectId: string) => Promise<PoolHistoryEntry[]>,
): { workers: ComputedRef<readonly PoolAgentView[]>; find: (number: number) => void } {
  const ended = shallowRef<readonly PoolAgentView[]>([])
  const scope = () => {
    const at = pool()
    return at && `${at.projectId}/${at.workflowId}/${at.historyCount}`
  }
  let generation = 0
  let requested = false
  watch([scope, listed], () => {
    generation++
    requested = false
    ended.value = []
  }, { flush: 'sync' })

  const workers = computed(() => {
    const current = listed() ?? []
    const ids = new Set(current.map((worker) => worker.conversationId))
    return [...current, ...ended.value.filter((worker) => !ids.has(worker.conversationId))]
  })

  function find(number: number): void {
    const at = pool()
    const current = listed()
    if (!at || !current || requested || current.some((worker) => worker.number === number)) {
      return
    }
    requested = true
    const read = generation
    void loadHistory(at.projectId).then((entries) => {
      if (generation === read) {
        ended.value = entries.map(endedWorker)
      }
    }, () => {
      if (generation === read) {
        requested = false
      }
    })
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
