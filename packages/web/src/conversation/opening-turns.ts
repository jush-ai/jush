import { ref, shallowReactive, watchEffect } from 'vue'

/**
 * How soon a connection is needed: `now`, for what is on screen or a message on
 * its way; `next`, for what belongs to what is on screen; or `later`.
 */
export type OpeningNeed = 'now' | 'next' | 'later'

export interface OpeningTurns {
  /**
   * Waits until a connection may open; `need` says at each moment how soon it
   * is needed. Answers what ends its turn, to be called once it opened or
   * failed. Rejects with the reason of `signal` when that aborts first.
   */
  take(need: () => OpeningNeed, signal: AbortSignal): Promise<() => void>
}

/**
 * The longest a turn holds the others back: one whose reads bring no answer
 * would otherwise keep every connection behind it from opening.
 */
const LONGEST_TURN_MS = 5_000

interface WaitingTurn {
  need: () => OpeningNeed
  begin: (end: () => void) => void
}

/**
 * The turns in which the page opens the lanes of its conversations and their
 * subagents, with the reads that come before each.
 *
 * The page holds dozens of them, and all ask in the same moment as it loads or
 * as the backend is back after a restart, which has its own work then. The one
 * the user looks at would wait among them. So:
 *
 * - One needed now opens at once, also when that begins while it waits, as when
 *   the user shows it.
 * - The others open one at a time, each once the one before it opened, failed or
 *   took too long: first those needed next, then in the order they asked.
 */
export function createOpeningTurns(): OpeningTurns {
  const waiting = shallowReactive<WaitingTurn[]>([])
  const opening = ref(0)

  function begin(turn: WaitingTurn): void {
    waiting.splice(waiting.indexOf(turn), 1)
    opening.value += 1
    let ended = false
    const end = () => {
      if (!ended) {
        ended = true
        clearTimeout(timer)
        opening.value -= 1
      }
    }
    const timer = setTimeout(end, LONGEST_TURN_MS)
    turn.begin(end)
  }

  // Runs once all that ask in the same moment have asked.
  watchEffect(() => {
    for (const turn of waiting.filter((each) => each.need() === 'now')) {
      begin(turn)
    }
    const next = waiting.find((each) => each.need() === 'next') ?? waiting[0]
    if (opening.value === 0 && next) {
      begin(next)
    }
  })

  return {
    take(need, signal) {
      return new Promise((resolve, reject) => {
        signal.throwIfAborted()
        const turn: WaitingTurn = {
          need,
          begin: (end) => {
            signal.removeEventListener('abort', leave)
            resolve(end)
          },
        }
        const leave = () => {
          waiting.splice(waiting.indexOf(turn), 1)
          reject(signal.reason)
        }
        signal.addEventListener('abort', leave, { once: true })
        waiting.push(turn)
      })
    },
  }
}
