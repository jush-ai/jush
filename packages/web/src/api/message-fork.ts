import type { MessageForkRequest } from '@jush-agent/web-ui/agent/message-fork'
import { apiRequest, jsonBody, readResponse } from './client'
import type { ForkRequest } from '@jush-agent/protocol'
import { conversationAnswers } from './listed'

export async function forkConversation(sourceId: string, request: MessageForkRequest, signal: AbortSignal) {
  const response = await apiRequest(`/conversations/${encodeURIComponent(sourceId)}/fork`, {
    method: 'POST', signal, ...jsonBody(request satisfies ForkRequest),
  })
  const result = await readResponse(response, conversationAnswers().fork)
  signal.throwIfAborted()
  return result
}
