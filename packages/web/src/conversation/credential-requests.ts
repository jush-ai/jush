import { reactive, watch } from 'vue'
import { defineStore } from 'pinia'
import { codeText, formError, reportError, type ShownError } from '@jush-agent/web-ui/infra/errors'
import { t } from './locales/text'
import type { CredentialRequestAnswer, CredentialRequestView } from '@jush-agent/web-ui/requests/types'
import { ApiError } from '../api/client'
import { answerCredentialRequest } from '../api/credential-requests'
import type { ConversationCredentialRequests, CredentialRequest } from '@jush-agent/protocol'
import { useProduct } from '../state/product'
import { useConversations } from './store'
import { isNewer, type RunRevision } from '../state/revisions'

/** One conversation's credential requests, as its metadata last brought them. */
export interface CredentialRequestsState {
  /** The revision of the answer the page holds; null before the first. */
  held: RunRevision | null
  requests: CredentialRequestView[]
  /** An answer of this page is on its way. */
  answering: boolean
  /** What the backend refused the last values for, shown in the card; null while none was. */
  error: ShownError | null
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
 * Why the values in a credential card do not fit its request, in the page's
 * words: the field without a value; null for an answer the card did not send
 * as it should, which the catalogue's text for the refusal says.
 */
function answerProblem(error: ApiError): string | null {
  const { field } = error.params
  return typeof field === 'string' ? codeText('invalid_answer_missing', { field }) : null
}

/**
 * The conversations' credential requests, as the metadata of each conversation a
 * page shows brings them with their revision: a list newer than the one the page
 * holds replaces it, a count of another run of the backend included.
 *
 * - A list older than the one it holds is dropped.
 * - A decline shows at once and is not read back. One refused goes back to the
 *   requests as they were, and another page's answer reaches this one through the
 *   metadata.
 */
export const useCredentialRequests = defineStore('credentialRequests', () => {
  const product = useProduct()
  const conversations = useConversations()
  const states = reactive(new Map<string, CredentialRequestsState>())

  function stateFor(conversationId: string): CredentialRequestsState {
    if (!states.has(conversationId)) {
      states.set(conversationId, {
        held: null,
        requests: [],
        answering: false,
        error: null,
      })
    }
    return states.get(conversationId)!
  }

  /** Takes an answer newer than the one the page holds, of the backend's run `run`, the one the page holds now unless said. */
  function take(state: CredentialRequestsState, answer: ConversationCredentialRequests, run = product.snapshot?.run ?? null): void {
    const taken = { run, revision: answer.revision }
    if (!isNewer(taken, state.held)) {
      return
    }
    state.held = taken
    state.requests = answer.requests.map(view)
    state.error = null
  }

  /**
   * The requests each followed conversation's metadata brought last, which
   * were taken under the run the page held as they came: the same value
   * seen again, as after the page's next snapshot names another run, is not
   * taken again.
   */
  const brought = new Map<string, ConversationCredentialRequests>()

  /** Takes `requests`, unless it is the value of the conversation's metadata taken last. */
  function bring(conversationId: string, requests: ConversationCredentialRequests): void {
    if (brought.get(conversationId) !== requests) {
      brought.set(conversationId, requests)
      take(stateFor(conversationId), requests, conversations.metadataRunOf(conversationId))
    }
  }

  /** Takes the requests the conversation's metadata brings, once a page shows it, and each newer list it brings from then on. */
  function follow(conversationId: string): void {
    stateFor(conversationId)
    const metadata = conversations.metadataOf(conversationId)
    if (metadata) {
      bring(conversationId, metadata.credentialRequests)
    }
  }

  watch(
    () => [...states.keys()].map((id) => [id, conversations.metadataOf(id)?.credentialRequests] as const),
    (followed) => {
      for (const [id, requests] of followed) {
        if (requests) {
          bring(id, requests)
        }
      }
    },
    { flush: 'sync' },
  )

  /**
   * Answers a request. A decline shows at once; a save's card stays, form and
   * typed values with it, until the backend accepted the values or told what
   * is wrong with them.
   */
  async function answer(conversationId: string, requestId: string, answer: CredentialRequestAnswer): Promise<void> {
    const state = stateFor(conversationId)
    state.answering = true
    state.error = null
    const before = { held: state.held, requests: state.requests }
    const answered = () => {
      state.requests = state.requests.filter((request) => request.id !== requestId)
    }
    if (answer.answer === 'decline') {
      answered()
    }
    try {
      await answerCredentialRequest(conversationId, requestId, answer)
      answered()
    } catch (error) {
      if (error instanceof ApiError) {
        // Another page answered it first: the metadata brings the outcome.
        if (error.code === 'credential_request_not_found') {
          return
        }
        // The values do not suit the request: said under the form, which keeps what was typed.
        if (error.code === 'invalid_answer' || error.code === 'credential_fields_differ') {
          state.error = formError(error, { invalid_answer: answerProblem(error) })
          return
        }
      }
      reportError(t('failures.answerRequest'), error, { site: 'failures.answerRequest', userVisible: true })
      // The request is as it was, unless a newer read came meanwhile.
      if (state.held === before.held) {
        state.requests = before.requests
      }
    } finally {
      state.answering = false
    }
  }

  return { stateFor, follow, answer }
})
