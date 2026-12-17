import { inject, provide, type InjectionKey } from 'vue'
import type { ConversationBoard } from './types'

/**
 * The conversation's live task board as embedded `<board />` blocks in replies
 * read it: the current board state and an optional action to open the full Task
 * Board window. Absent on read-only surfaces such as shared conversations.
 */
export interface MessageBoardContext {
  board: ConversationBoard | null
  open?: () => void
}

const key: InjectionKey<() => MessageBoardContext | undefined> = Symbol('message-board')

/** Supplies the conversation's live task board to replies rendered below. */
export function provideMessageBoard(read: () => MessageBoardContext | undefined): void {
  provide(key, read)
}

/** Reads the conversation's live task board from the enclosing session, or none. */
export function useMessageBoard(): () => MessageBoardContext | undefined {
  return inject(key, () => undefined)
}
