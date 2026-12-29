/** A count belongs to the response, not to the peer. No request, URL,
 * device path or content identifier crosses the diagnostic boundary. */
import { z } from 'zod'

const count = z.int().nonnegative()
export const relayReason = z.enum([
  'none', 'unavailable', 'policy', 'slower', 'no_copy', 'refused', 'busy', 'too_large', 'failed', 'stalled', 'unsupported', 'changed',
])
export type RelayReason = z.infer<typeof relayReason>
export const trafficSchema = z.strictObject({
  type: z.literal('jush-transfer'),
  operation: z.enum(['file', 'blob', 'preview', 'list', 'drives', 'describe', 'text', 'mkdir', 'delete', 'upload', 'search', 'git', 'html', 'plugin']),
  reason: relayReason,
  outcome: z.enum(['complete', 'failed', 'cancelled']),
  first: count.nullable(),
  ms: count,
  direct: count,
  relay: count,
  cache: count,
  moves: count,
  path: z.enum(['direct', 'relay', 'cache', 'mixed']),
})
export type Traffic = z.infer<typeof trafficSchema>
export type Operation = Traffic['operation']
export type Path = Exclude<Traffic['path'], 'mixed'>

export class Transfer {
  private readonly start = performance.now()
  private first: number | null = null
  private previous?: Path
  private moves = 0
  private ended = false
  private readonly bytes = { direct: 0, relay: 0, cache: 0 }
  reason: RelayReason = 'none'

  constructor(private operation: Operation, private report: (traffic: Traffic) => void) {}

  took(path: Path, length: number): void {
    if (this.previous && this.previous !== path)
      this.moves++
    this.previous = path
    this.first ??= Math.round(performance.now() - this.start)
    this.bytes[path] += length
  }

  finish(outcome: Traffic['outcome'], path: Path): void {
    if (this.ended)
      return
    this.ended = true
    this.report({
      type: 'jush-transfer', operation: this.operation, reason: this.reason, outcome,
      first: this.first, ms: Math.round(performance.now() - this.start), ...this.bytes,
      moves: this.moves, path: this.moves ? 'mixed' : this.previous ?? path,
    })
  }
}
