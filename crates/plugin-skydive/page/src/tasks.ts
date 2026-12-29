/**
 * A window's controls and its stream over the plugin: each control is a page
 * method that runs the operation the agent's command of the same meaning
 * runs.
 */
import type { z } from 'zod'
import { PluginCallError, type ConversationPlugin, type DeviceDownload, type OpenUserStream } from '@jush-agent/plugin-sdk'
import {
  controlReasonSchema,
  taskSchema,
  type ControlReason,
  type SendInput,
  type StopInput,
  type Task,
} from './generated/plugin'
import { t } from './locales/text'

/** A refused call, in the words the page shows for it, never the runner's own error text. */
export class SkydiveError extends Error {
  constructor(readonly reason: ControlReason | null, message: string) {
    super(message)
  }

  static of(error: unknown): SkydiveError {
    if (error instanceof PluginCallError) {
      const reason = controlReasonSchema.safeParse(error.reason)
      if (reason.success) {
        return new SkydiveError(reason.data, t(`reasons.${reason.data}`))
      }
      const status = error.answer.type === 'status' ? String(error.answer.status) : error.answer.type
      return new SkydiveError(null, t('status', { status }))
    }
    return new SkydiveError(null, error instanceof Error ? error.message : String(error))
  }
}

export interface SkydiveApi {
  /** Tells `task` `text`, as `jush skydive send` does: one that stopped goes on. */
  send(task: string, text: string): Promise<Task>
  /** Stops `task`, as `jush skydive stop` does. */
  stop(task: string): Promise<Task>
  stream: OpenUserStream
  /** What the runner downloads of the plugin's package now, read reactively. */
  downloading(): readonly DeviceDownload[]
}

export function skydiveApi(plugin: ConversationPlugin): SkydiveApi {
  async function call<T>(method: string, params: object, answer: z.ZodType<T>): Promise<T> {
    try {
      return await plugin.call(method, params, answer)
    } catch (error) {
      throw SkydiveError.of(error)
    }
  }
  return {
    send: (id, text) => call('send', { id, text } satisfies SendInput, taskSchema),
    stop: (id) => call('stop', { id } satisfies StopInput, taskSchema),
    stream: plugin.stream('skydive'),
    downloading: () => plugin.downloading.value,
  }
}
