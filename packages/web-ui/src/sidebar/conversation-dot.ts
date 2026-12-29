import type { StatusDotTone } from '../ui/StatusDot.vue'
import { isRunning, statusTone, type ConversationStatus } from '../agent/conversation-status'
import type { SidebarConversation, UnreadEnd } from './types'

/**
 * The tone of a conversation's sidebar dot, which the row and the browser tab both
 * read:
 *
 * - Yellow while a command waits unread for the user's answer, over every other mark.
 * - The accent while it runs.
 * - Green or red by what makes it unread, until it is read: how the latest turn the
 *   user is to hear of ended, or a notification its agent sent, which is green.
 * - None for a settled row.
 */
export function conversationDotTone(
  conversation: Pick<SidebarConversation, 'status' | 'needsYou' | 'unread'>,
): StatusDotTone | null {
  if (conversation.needsYou)
    return 'attention'
  if (isRunning(conversation.status))
    return statusTone(conversation.status)
  return conversation.unread === null ? null : statusTone(UNREAD_STATUS[conversation.unread])
}

/** The status whose tone each unread end wears. */
const UNREAD_STATUS: Record<UnreadEnd, ConversationStatus> = { answered: 'done', failed: 'error' }

/** The dots that say something is new, the most urgent first. */
export const NEWS_TONES = ['danger', 'attention', 'success'] as const
export type NewsTone = (typeof NEWS_TONES)[number]

/** What a dot that stands for several conversations reads of each. */
export type DotSource = Pick<SidebarConversation, 'status' | 'needsYou' | 'unread' | 'pool'>

/**
 * The conversation whose dot stands for `conversations` where their rows do not
 * show: under a folded label, on a folded project's row, on another
 * workspace's tile.
 *
 * - The one with the most urgent news, red, then yellow, then green.
 * - The first listed among equals; null while none has news, however many
 *   run: a dot there says that going there is worth it.
 * - Pool worker conversations are excluded so background pool work never
 *   produces unread badges on projects, groups or workspaces.
 *
 * The open conversation shows its own row, so it lends none.
 */
export function groupDot<C extends { id: string } & DotSource>(
  conversations: readonly C[],
  openId: string | null,
): C | null {
  let found: C | null = null
  let rank = Number.POSITIVE_INFINITY
  for (const conversation of conversations) {
    if (conversation.id === openId || conversation.pool)
      continue
    const at = groupDotRank(conversation)
    if (at < rank) {
      found = conversation
      rank = at
    }
  }
  return found
}

/** How urgent a conversation's news is where it stands for others; none counts for nothing. */
function groupDotRank(conversation: DotSource): number {
  const news = NEWS_TONES.indexOf(conversationDotTone(conversation) as NewsTone)
  return news >= 0 ? news : Number.POSITIVE_INFINITY
}
