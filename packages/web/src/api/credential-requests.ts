import { apiRequest, jsonBody } from './client'
import { credentialRequestAnswerSchema, type CredentialRequestAnswer } from '@jush-agent/protocol'

/**
 * Answers the conversation's credential request `requestId`: a save carries
 * the credential's values, kept as the request says.
 */
export async function answerCredentialRequest(
  conversationId: string,
  requestId: string,
  answer: CredentialRequestAnswer,
): Promise<void> {
  const body = credentialRequestAnswerSchema.parse(answer)
  await apiRequest(
    `/conversations/${encodeURIComponent(conversationId)}/credential-requests/${encodeURIComponent(requestId)}`,
    { method: 'POST', ...jsonBody(body) },
  )
}
