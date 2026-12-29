/**
 * A conversation's side questions: a question about a passage of an answer,
 * which its own agent answers beside the conversation.
 */
import { randomUUID } from 'node:crypto'
import { sideQuestionAnswerSchema, type AskRequest, type SideQuestionAnswer } from '@jush-agent/protocol'
import type { ConversationEvent } from './events'
import { content, type Input, type MessageOptions } from './input'
import { segment, type CoreRoutes } from './routes'

/**
 * A side question to ask: its passage and its question, its `labels`, and
 * the work it continues as `assignmentId`, as a message names them
 * (`MessageOptions`); the SDK makes its id unless named.
 */
export type SideQuestionAsk = Omit<AskRequest, 'id' | 'question'> & { id?: string; question: Input }

export interface SideQuestions {
  /** The transcript and live events of the question `side`. */
  events(side: string): AsyncGenerator<ConversationEvent, void, undefined>
  ask(question: SideQuestionAsk): Promise<SideQuestionAnswer>
  /**
   * Asks the side question `side` more, which takes it once however often it
   * is sent under `messageId`, which the conversation's messages share;
   * `options` names its labels and the work it continues, as a message's.
   */
  followUp(side: string, input: Input, messageId?: string, options?: MessageOptions): Promise<void>
  retry(side: string): Promise<void>
  stop(side: string): Promise<void>
  /** Folds the side question `side`, or unfolds it. */
  fold(side: string, folded: boolean): Promise<SideQuestionAnswer>
  remove(side: string): Promise<void>
}

export function sideQuestions(routes: CoreRoutes, id: string, events: SideQuestions['events']): SideQuestions {
  const base = `/conversations/${segment(id)}/side-questions`
  const one = (side: string) => `${base}/${segment(side)}`
  return {
    events,
    ask: (question) => routes.json('POST', base, sideQuestionAnswerSchema, {
      ...question,
      id: question.id ?? randomUUID(),
      question: content(question.question),
    }),
    followUp: (side, input, messageId = randomUUID(), options = {}) =>
      routes.send('POST', `${one(side)}/messages`, {
        id: messageId,
        content: content(input),
        labels: options.labels,
        assignmentId: options.assignmentId,
      }),
    retry: (side) => routes.send('POST', `${one(side)}/retry`),
    stop: (side) => routes.send('POST', `${one(side)}/stop`),
    fold: (side, folded) => routes.json('PATCH', one(side), sideQuestionAnswerSchema, { folded }),
    remove: (side) => routes.send('DELETE', one(side)),
  }
}
