import { inject, provide, type InjectionKey } from 'vue'
import type { CommentOn } from '@jush-ai/protocol'
import type { CommentPlace, ReplyCommenting, ShownComment } from './comments'

/**
 * Comments on the Markdown documents a conversation's windows preview, which
 * the transcript's comments share their draft, their pill and their message
 * with.
 *
 * ```text
 *   ChatSession ── provideConversationComments ──┬── AgentMessageList (props)
 *                                                 └── a window's tab
 *                                                       provideCommentedDocument
 *                                                       └── MarkdownDocument
 *                                                             └── CommentLayer
 * ```
 *
 * The conversation's page provides its comments; a tab that previews a
 * document says what the document is. A document whose page or host provides
 * neither, as a gallery's still specimen or a file in Changes, takes none.
 */

/** The comments of the conversation a page shows, as its documents take them. */
export interface ConversationComments {
  commenting: ReplyCommenting
  /** The comments the conversation's messages sent, which show dimmer and take no edit. */
  sent: readonly ShownComment[]
  /** The device the conversation runs on, whose files Files shows; null while it is not known. */
  device: string | null
  /**
   * The comment the pill last asked to show on a document, a new value each
   * time; the document's view shows it in Preview, the one view that draws
   * comments.
   */
  revealing: { comment: CommentPlace } | null
}

const conversationCommentsKey: InjectionKey<() => ConversationComments | null> = Symbol('conversation-comments')

/** Gives the views below the conversation's comments, as they are when read; null where the page takes none. */
export function provideConversationComments(comments: () => ConversationComments | null): void {
  provide(conversationCommentsKey, comments)
}

/** The comments of the conversation shown, as they are when read; null where none is. */
export function useConversationComments(): () => ConversationComments | null {
  return inject(conversationCommentsKey, () => null)
}

/**
 * What a tab's document is, which its comments name: a file of a device, the
 * conversation's own when `device` is absent, by the path the view shows; or
 * an attachment, by its number and name.
 */
export type CommentedDocument =
  | { kind: 'file'; device?: string }
  | { kind: 'attachment'; id: string; name: string }

const commentedDocumentKey: InjectionKey<() => CommentedDocument> = Symbol('commented-document')

/** Says what the document the views below preview is, as it is when read. */
export function provideCommentedDocument(document: () => CommentedDocument): void {
  provide(commentedDocumentKey, document)
}

/**
 * What a previewed document at `path` stands on, which its comments name; null
 * where the page or the host takes no comments, or while the conversation's
 * device is not known.
 */
export function useDocumentOn(): (path: string) => CommentOn | null {
  const comments = useConversationComments()
  const document = inject(commentedDocumentKey, null)
  return (path) => {
    const conversation = comments()
    const shown = document?.()
    if (!conversation || !shown)
      return null
    if (shown.kind === 'attachment')
      return { kind: 'attachment', id: shown.id, name: shown.name }
    const device = shown.device ?? conversation.device
    return device === null ? null : { kind: 'file', device, path }
  }
}
