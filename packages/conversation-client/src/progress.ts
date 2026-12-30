/**
 * Command bases belong to one ordered lane, not to the transcript. A read
 * can overtake the lane, and an unfollow can cross frames still in flight.
 * Only the lane itself advances or releases its bases.
 */
import type { ShellStatus } from '@jush-ai/protocol'
import type { ServerFrameOf } from './events'

type Base = Pick<ShellStatus, 'blockId' | 'toolUseId' | 'title' | 'script' | 'service' | 'device' | 'tail'>
type Output = ServerFrameOf<'shell_output'>

export class CommandTails {
  private readonly nodes = new Map<string, Map<string, Base>>()

  clear(): void {
    this.nodes.clear()
  }

  forget(node: string): void {
    this.nodes.delete(node)
  }

  /** A progress frame without its base is a broken stream, never partial output. */
  take(frame: Output | ServerFrameOf<'shell_progress'>): Output | null {
    const { node } = frame
    const { commandId } = frame.status
    let commands = this.nodes.get(node)
    let status: ShellStatus
    if (frame.type === 'shell_output') {
      status = frame.status
    } else {
      const base = commands?.get(commandId)
      const { keep, append, ...state } = frame.status
      if (!base || keep > base.tail.length) {
        return null
      }
      status = { ...base, ...state, tail: base.tail.slice(base.tail.length - keep) + append }
    }
    if (status.status === 'running') {
      if (!commands) {
        commands = new Map()
        this.nodes.set(node, commands)
      }
      // Never carry waitingFor or stopping over from a previous state.
      const { blockId, toolUseId, title, script, service, device, tail } = status
      commands.set(commandId, { blockId, toolUseId, title, script, service, device, tail })
    } else if (commands?.delete(commandId) && commands.size === 0) {
      this.forget(node)
    }
    return { type: 'shell_output', node, status }
  }
}
