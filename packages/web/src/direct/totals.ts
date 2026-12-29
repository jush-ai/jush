/** Batch the page's traffic by operation, not by resource. A gallery of
 * a hundred pictures should cost one log line, not a hundred requests. */
import { TRANSFER_IDLE_MS } from '@jush-ai/protocol'
import { pageLog } from '@jush-ai/web-ui/infra/log'
import type { Traffic } from './traffic'

type Totals = Pick<Traffic, 'operation' | 'path' | 'reason' | 'outcome'> & {
  count: number; first_count: number; first_ms: number; ms: number
  direct_bytes: number; relay_bytes: number; cache_bytes: number; moves: number
}
const groups = new Map<string, Totals>()
let timer: ReturnType<typeof setTimeout> | undefined

export function recordTraffic(item: Traffic): void {
  const { operation, path, reason, outcome } = item
  const key = `${operation}:${path}:${reason}:${outcome}`
  const total = groups.get(key) ?? {
    operation, path, reason, outcome, count: 0, first_count: 0, first_ms: 0, ms: 0,
    direct_bytes: 0, relay_bytes: 0, cache_bytes: 0, moves: 0,
  }
  total.count++
  if (item.first !== null) {
    total.first_count++
    total.first_ms += item.first
  }
  total.ms += item.ms
  total.direct_bytes += item.direct
  total.relay_bytes += item.relay
  total.cache_bytes += item.cache
  total.moves += item.moves
  groups.set(key, total)
  if (timer === undefined && typeof window !== 'undefined')
    timer = setTimeout(flushTraffic, TRANSFER_IDLE_MS)
}

export function flushTraffic(): void {
  clearTimeout(timer)
  timer = undefined
  for (const total of groups.values())
    pageLog.info('device_transfers.measured', total)
  groups.clear()
}
