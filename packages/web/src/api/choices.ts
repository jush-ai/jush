import { apiRequest, jsonBody } from './client'
import type { IgnoredChoices } from './generated/web-api'

/** Tells the backend the user ignores a question of a reply, which the composer then counts no more. */
export async function reportIgnoredChoices(conversationId: string, ignored: IgnoredChoices): Promise<void> {
  await apiRequest(`/conversations/${encodeURIComponent(conversationId)}/choices/ignored`, {
    method: 'POST',
    ...jsonBody(ignored),
  })
}
