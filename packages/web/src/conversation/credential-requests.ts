import { reactive } from 'vue'
import { defineStore } from 'pinia'
import { errorCode, reportError, shownError, type ShownError } from '@jush-agent/web-ui/infra/errors'
import type { StateFeed } from '@jush-agent/web-ui/plugins/page'
import type { CredentialRequestAnswer, CredentialRequestView } from '@jush-agent/web-ui/requests/types'
import { PLUGIN, conversationRequestsSchema, type CredentialRequest, type RequestAnswer } from '@jush-agent/plugin-credentials'
import { usePluginStates } from '../plugins/states'
import { callCredentials } from '../settings/credentials'
import { t } from './locales/text'

/** One conversation's credential requests as the card shows them. */
export interface CredentialRequestsState {
  requests: CredentialRequestView[]
  /** An answer of this page is on its way. */
  answering: boolean
  /** What the plugin refused the last values for, shown in the card; null while it refused none. */
  error: ShownError | null
}

/** What the page holds of one conversation's requests. */
interface Held {
  /** The plugin's conversation state, read by revision while the page follows it; null before. */
  feed: StateFeed | null
  /** The requests this page answered, which leave the card before the plugin's state says so. */
  answered: Set<string>
  answering: boolean
  /** What the plugin refused the last values of a request for, and that request's id. */
  error: { request: string, shown: ShownError } | null
}

/** The request as the card shows it. */
function view(request: CredentialRequest): CredentialRequestView {
  return {
    id: request.id,
    name: request.name,
    reason: request.reason,
    fields: request.fields,
    keep: request.keep,
    renewal: request.renewal,
  }
}

/**
 * The conversations' credential requests: the credentials plugin's
 * conversation state, which the page reads by revision for each conversation
 * it shows (`usePluginStates`).
 *
 * - A decline shows at once. One refused goes back to the requests as they
 *   were, and another page's answer reaches this one through the state.
 * - A save's card stays, form and typed values with it, until the plugin
 *   accepted the values or told what is wrong with them.
 */
export const useCredentialRequests = defineStore('credentialRequests', () => {
  const states = usePluginStates()
  const held = reactive(new Map<string, Held>())

  function heldFor(conversationId: string): Held {
    if (!held.has(conversationId)) {
      held.set(conversationId, { feed: null, answered: new Set(), answering: false, error: null })
    }
    // The map's own (reactive) view of the entry, never the plain object it was made from.
    return held.get(conversationId)!
  }

  /** Reads the conversation's requests once a page shows it, and each newer state from then on. */
  function follow(conversationId: string): void {
    const entry = heldFor(conversationId)
    entry.feed ??= states.follow(PLUGIN, conversationId)
  }

  function stateFor(conversationId: string): CredentialRequestsState {
    const entry = heldFor(conversationId)
    const read = conversationRequestsSchema.safeParse(entry.feed?.value())
    const requests = read.success ? read.data.requests.filter((request) => !entry.answered.has(request.id)).map(view) : []
    // A refusal belongs to its request: once that request is gone, the next one starts clean.
    const error = entry.error !== null && requests.some((request) => request.id === entry.error?.request) ? entry.error.shown : null
    return { requests, answering: entry.answering, error }
  }

  /**
   * Answers a request. A decline shows at once; a save's card stays until
   * the plugin accepted the values or told what is wrong with them.
   */
  async function answer(conversationId: string, requestId: string, answer: CredentialRequestAnswer): Promise<void> {
    const entry = heldFor(conversationId)
    entry.answering = true
    entry.error = null
    if (answer.answer === 'decline') {
      entry.answered.add(requestId)
    }
    const params: RequestAnswer = answer.answer === 'save'
      ? { answer: 'save', request: requestId, values: answer.values }
      : { answer: 'decline', request: requestId }
    try {
      await callCredentials('answer', params, { conversation: conversationId, device: null })
      entry.answered.add(requestId)
    } catch (error) {
      const code = errorCode(error)
      // Another page answered it first: the state brings the outcome.
      if (code === 'credential_request_not_found') {
        return
      }
      entry.answered.delete(requestId)
      // The values do not suit the request: said under the form, which keeps what was typed.
      if (code === 'invalid_answer' || code === 'credential_fields_differ') {
        entry.error = { request: requestId, shown: shownError(error) }
        return
      }
      reportError(t('failures.answerRequest'), error, { site: 'failures.answerRequest', userVisible: true })
    } finally {
      entry.answering = false
    }
  }

  return { stateFor, follow, answer }
})
