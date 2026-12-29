import type { TranscriptReveal } from '@jush-agent/web-ui/agent/history'
import { parseScopedCommandId } from '@jush-agent/web-ui/agent/terminals'
import { errorMessage } from '@jush-agent/web-ui/infra/errors'
import { isAbortError } from '@jush-agent/utils'
import { apiRequest, readResponse } from '../api/client'
import { commandOriginSchema, endedOutputSchema } from '@jush-agent/protocol'
import type { Conversation } from '../state/types'
import { readNodeBlocks } from '../state/offline'
import { createHistoryReads } from './history-reads'

/**
 * The reads of conversations' history: a conversation's root is live while its
 * stream is open, as `live` says, and a subagent while it runs. A page before
 * a window comes from the disk copy of `userId`'s when it holds it.
 */
export function createConversationHistoryReads(
  signal: () => AbortSignal,
  live: (conversation: Conversation) => boolean,
  userId: () => string | null,
) {
  const reads = createHistoryReads<Conversation>(
    signal,
    (conversation, node) => node === null
      ? live(conversation)
      : conversation.subagents.find((agent) => agent.id === node)?.phase === 'running'
        || conversation.sides.find((side) => side.id === node)?.sessionPhase === 'running',
    (conversation, node) => {
      if (node !== null && conversation.subagents.some((agent) => agent.id === node)) {
        return `/conversations/${encodeURIComponent(node)}/agents/${encodeURIComponent(node)}`
      }
      return `/conversations/${encodeURIComponent(conversation.id)}/agents/${encodeURIComponent(node ?? conversation.id)}`
    },
    async (conversation, node, end, edge) => {
      const user = userId()
      return user ? readNodeBlocks(user, node ?? conversation.id, end, edge) : null
    },
  )
  return {
    ...reads,
    /** Where the call that started the command `id` lies (accepting scoped `<subagentId>:<commandId>`). */
    async findCommand(conversation: Conversation, id: string): Promise<TranscriptReveal> {
      const { subagentId, commandId } = parseScopedCommandId(id)
      const targetConversation = subagentId ?? conversation.id
      const response = await apiRequest(
        `/conversations/${encodeURIComponent(targetConversation)}/commands/${encodeURIComponent(commandId)}`,
        { signal: signal() },
      )
      const call = await readResponse(response, commandOriginSchema)
      return {
        node: subagentId ?? (call.node === conversation.id ? null : call.node),
        blockId: call.blockId,
      }
    },
    /**
     * Reads the output of the ended command `id` into the conversation's
     * `endedOutputs`, which says meanwhile that it reads, and after a failure
     * why; a read the page gave up leaves it unread.
     */
    async readEndedOutput(conversation: Conversation, id: string): Promise<void> {
      const { subagentId, commandId } = parseScopedCommandId(id)
      const targetConversation = subagentId ?? conversation.id
      conversation.endedOutputs[id] = { state: 'reading' }
      try {
        const response = await apiRequest(
          `/conversations/${encodeURIComponent(targetConversation)}/commands/${encodeURIComponent(commandId)}/output`,
          { signal: signal() },
        )
        conversation.endedOutputs[id] = await readResponse(response, endedOutputSchema)
      } catch (error) {
        conversation.endedOutputs[id] = isAbortError(error)
          ? { state: 'unread' }
          : { state: 'failed', message: errorMessage(error) }
      }
    },
  }
}

export type HistoryReads = ReturnType<typeof createConversationHistoryReads>
