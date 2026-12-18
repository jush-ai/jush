import { getCurrentScope, onScopeDispose, readonly, ref, watch, type Ref } from 'vue'
import { pageVisibility } from '../transport/liveness'

/**
 * The page's one clock: every live time, a running command's elapsed time or
 * a relative time such as "3 minutes ago", reads the same `now`, which one
 * timer moves each second while the page is visible and any reader holds
 * it. On return, every row shows the time now, before the next tick.
 */
const now = ref(Date.now())
let timer: ReturnType<typeof setInterval> | undefined
let readers = 0

function tick(): void {
  now.value = Date.now()
}

function updateClock(): void {
  if (readers > 0 && pageVisibility.value === 'visible') {
    tick()
    timer ??= setInterval(tick, 1000)
  } else {
    clearInterval(timer)
    timer = undefined
  }
}

watch(pageVisibility, updateClock, { flush: 'sync' })

/**
 * Starts reading the clock: the first reader starts the timer. Answers the
 * release, which is safe to call again; the last release stops the timer.
 */
export function holdClock(): () => void {
  readers += 1
  updateClock()
  let held = true
  return () => {
    if (!held) {
      return
    }
    held = false
    readers -= 1
    if (readers === 0)
      updateClock()
  }
}

/**
 * The clock's `now` in milliseconds as of its last tick; it moves only while
 * some reader holds the clock.
 */
export const clockNow: Readonly<Ref<number>> = readonly(now)

/**
 * The clock's `now` in milliseconds, held until the calling scope is disposed.
 */
export function useClock(): Readonly<Ref<number>> {
  if (getCurrentScope()) {
    onScopeDispose(holdClock())
  }
  return clockNow
}
