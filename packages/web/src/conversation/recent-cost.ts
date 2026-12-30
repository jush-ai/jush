import { shallowReactive, shallowRef, watch, type ShallowRef } from 'vue'
import { isAbortError } from '@jush-ai/utils'
import type { CostWindow, RecentCost } from '../api/generated/web-api'
import type { Conversation } from '../state/types'

/** How often a watched window is read again with no new call. */
export const RECENT_COST_READ_MS = 60_000

/** What a watch of a window needs of the product. */
export interface RecentCostSource {
  read(conversationId: string, window: CostWindow, signal: AbortSignal): Promise<RecentCost>
  /** Reports a failed read; never called for one that was ended. */
  failed(error: unknown): void
}

interface WatchedWindow {
  cards: number
  end(): void
  answer: ShallowRef<RecentCost | null>
}

/**
 * Cards for the same conversation and window share a read until the last
 * card closes. A member's number is local to its present home, not a key
 * for calls it made before the move.
 */
export function createRecentCostWatch(source: RecentCostSource) {
  const watches = shallowReactive(new Map<Conversation, Map<string, WatchedWindow>>())

  function begin(conversation: Conversation, window: CostWindow, node: string | null): WatchedWindow {
    const answer = shallowRef<RecentCost | null>(null)
    const controller = new AbortController()
    let started = 0
    let taken = 0
    const read = () => {
      const mine = ++started
      source.read(node ?? conversation.id, window, controller.signal).then(
        (result) => {
          if (!controller.signal.aborted && mine > taken) {
            taken = mine
            answer.value = result
          }
        },
        (error: unknown) => {
          if (!isAbortError(error) && !controller.signal.aborted)
            source.failed(error)
        },
      )
    }
    read()
    const timer = setInterval(read, RECENT_COST_READ_MS)
    const stopFollowing = watch(
      () => JSON.stringify(node === null ? [
        conversation.cost,
        conversation.metadata.shown.value?.subagentCosts,
        conversation.metadata.shown.value?.otherCost,
      ] : conversation.subagents.find((agent) => agent.id === node)?.cost),
      read,
    )
    return {
      cards: 0,
      answer,
      end() {
        clearInterval(timer)
        stopFollowing()
        controller.abort()
      },
    }
  }

  function recentCost(conversation: Conversation, window: CostWindow, node: string | null): RecentCost | null {
    return watches.get(conversation)?.get(`${window}:${node ?? conversation.id}`)?.answer.value ?? null
  }

  function watchRecentCost(conversation: Conversation, window: CostWindow, node: string | null): () => void {
    const windows = watches.get(conversation) ?? shallowReactive(new Map<string, WatchedWindow>())
    watches.set(conversation, windows)
    const key = `${window}:${node ?? conversation.id}`
    const watching = windows.get(key) ?? begin(conversation, window, node)
    windows.set(key, watching)
    watching.cards += 1
    let stopped = false
    return () => {
      if (stopped)
        return
      stopped = true
      if (--watching.cards === 0) {
        watching.end()
        windows.delete(key)
        if (windows.size === 0)
          watches.delete(conversation)
      }
    }
  }

  return { recentCost, watchRecentCost }
}
