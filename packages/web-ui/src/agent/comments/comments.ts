import { inject, provide, type InjectionKey } from 'vue'
import type { HeldTranscript } from '../../transport/protocol'
import { z } from 'zod'
import { messageCommentSchema, type CommentOn, type DocumentBlock, type MediaSource, type MessageComment } from '@jush-ai/protocol'
import { replyBlockOffset } from '../../markdown/reply-block'
import { ATTACHMENT_MARK } from '../../markdown/user-markdown'
import type { PasteHost } from '../message-input/copied-message'
import { contentMessage, type MessageCapsule, type TransferContext } from '../message-editor/capsules'

/**
 * Comments on rendered text: a reply's words or pictures, or a Markdown
 * document's words in its preview. A comment is a message beside the
 * composer's, with the place it stands on (`CommentOn`): the composer's draft
 * holds its own message and the comments waiting with it, each written the
 * same way, its files uploaded the same way, and Send sends them together as
 * one message, the comments before the text. The reply shows the marks of the
 * waiting and the sent ones, a sent one dimmer; a document shows the waiting
 * ones, and the sent ones only while an open edit can take them out.
 */

/**
 * A message as the page writes it, the composer's or a comment's: its
 * Markdown with an attachment mark where each file's capsule stands, and the
 * ids of its files among the conversation's, in the order of their marks.
 */
export const draftMessageSchema = z.object({
  text: z.string(),
  fileIds: z.array(z.string()),
})
export type DraftMessage = z.infer<typeof draftMessageSchema>

/** A comment waiting in the draft: where it stands, and its message. */
export const waitingCommentSchema = messageCommentSchema.omit({ content: true }).extend({
  content: draftMessageSchema,
})
export type WaitingComment = z.infer<typeof waitingCommentSchema>

/** Where a comment stands: the words or the picture it quotes, and what they are in. */
export type CommentAnchor = Omit<MessageComment, 'content' | 'id'>

/** Rendered text that takes comments: what it is, and its `.markdown-body`. */
export interface CommentedText {
  on: CommentOn
  text: HTMLElement
}

/** A comment's place on the reply's text block `blockId`. */
export function onReply(blockId: string): CommentOn {
  return { kind: 'reply', blockId }
}

/** A comment's place on a plugin reply block inside reply `blockId`. */
export function onReplyBlock(blockId: string, tag: string, id: string, title: string): CommentOn {
  return { kind: 'reply_block', blockId, tag, id, title }
}

/** A comment's place on the block `block` that the document `on` names draws from its source. */
export function onDocumentBlock(on: CommentOn, block: DocumentBlock): CommentOn {
  return on.kind === 'file' || on.kind === 'attachment' ? { ...on, block } : on
}

/** The block a document draws that a comment on `on` stands in; null for one on the document's own text or a reply. */
export function documentBlockOf(on: CommentOn): DocumentBlock | null {
  return on.kind === 'file' || on.kind === 'attachment' ? on.block ?? null : null
}

/** Whether `a` and `b` are the same reply's block, reply block, or document, or the same block of a document. */
export function sameOn(a: CommentOn, b: CommentOn): boolean {
  if (a.kind === 'reply_block')
    return b.kind === 'reply_block' && a.blockId === b.blockId && a.tag === b.tag && a.id === b.id && a.title === b.title
  if (!sameDocument(a, b))
    return false
  const block = documentBlockOf(a)
  const other = documentBlockOf(b)
  return block === null || other === null
    ? block === other
    : block.tag === other.tag && block.number === other.number && block.title === other.title
}

/** Whether `a` and `b` stand on the same reply's text block, or in the same document, its blocks' text included. */
export function sameDocument(a: CommentOn, b: CommentOn): boolean {
  switch (a.kind) {
    case 'reply':
      return b.kind === 'reply' && a.blockId === b.blockId
    case 'reply_block':
      return sameOn(a, b)
    case 'choices':
      return b.kind === 'choices' && a.blockId === b.blockId && a.number === b.number
    case 'file':
      return b.kind === 'file' && a.device === b.device && a.path === b.path
    case 'attachment':
      return b.kind === 'attachment' && a.id === b.id && a.name === b.name
  }
}

/**
 * The reply's text block a comment belongs to (directly on the reply, on a
 * reply block inside it or on its choices); null for a comment on a file or
 * attachment.
 */
export function replyOf(on: CommentOn): string | null {
  return on.kind === 'file' || on.kind === 'attachment' ? null : on.blockId
}

/** Whether a comment answers a reply's question (`choices.ts`), rather than remarks on its words. */
export function isAnswer(comment: Pick<CommentPlace, 'on'>): boolean {
  return comment.on.kind === 'choices'
}

/**
 * A comment the transcript marks: one waiting in the draft, or one a message
 * sent.
 */
export interface MarkedComment extends ShownComment {
  sent: boolean
}

/**
 * The files of the messages a conversation's page writes, the composer's and
 * its comments': a comment's editor takes files the way the composer does,
 * among the conversation's.
 */
export interface MessageFiles {
  /** Takes picked, pasted or dropped files, uploading each; answers their capsules. */
  add: (files: File[]) => MessageCapsule[]
  /** The capsule of each file of `ids` the conversation holds, in their order. */
  capsules: (ids: readonly string[]) => MessageCapsule[]
  /** The transfers of those files, which their capsules show. */
  transfers: TransferContext
  /** How a copied message pasted into the editor brings its files back. */
  paste: PasteHost
  /**
   * The files that `editor`, an open editor or a message on its way, holds
   * now, which stay whatever else lets files go; null once it is closed or
   * sent, which lets each file it took go that no message holds.
   */
  hold: (editor: string, ids: readonly string[] | null) => void
}

/**
 * What the transcript's host does with the comments waiting in its draft;
 * absent where a transcript takes none, as a share's page or a subagent's.
 */
export interface ReplyCommenting {
  /** The comments waiting in the draft, in the order they were saved. */
  waiting: readonly WaitingComment[]
  /** The files the comments and their editors hold. */
  files: MessageFiles
  /** Saves a new comment, which waits from then on. */
  add: (comment: WaitingComment) => void
  /**
   * Steer: sends a message holding `comment` alone at once, as the
   * composer's send would, steering or waiting while the agent works. It leaves
   * the waiting comments and the typed draft as they are. Absent where nothing
   * sends, as a gallery's still specimen.
   */
  sendNow?: (comment: WaitingComment) => void
  /** Changes the message of the waiting comment `id`. */
  edit: (id: string, content: DraftMessage) => void
  /**
   * Changes what the waiting comment `id` stands on to `on`: the number of
   * the block of a document it stands in, which the agent's edit above it
   * changed, so the model reads where the block stands when it is sent.
   */
  move: (id: string, on: CommentOn) => void
  /** Removes the waiting comment `id`. */
  remove: (id: string) => void
  /**
   * The edit of a sent message that is open: its comments, which the reply's
   * boxes show in place of those the message sent, and Delete on them, absent
   * while the edit is sent.
   */
  edited?: EditedComments | null
}

/** The comments an open edit of a sent message holds (`ReplyCommenting.edited`). */
export interface EditedComments {
  /** The edited message's block. */
  blockId: string
  comments: readonly MessageComment[]
  remove?: (id: string) => void
}

/**
 * The ids of the comments among `comments` on the block `blockId` and the
 * replies after it on the conversation's path, which Regenerate or an edit of
 * the message `blockId`, or a switch to another version of the block,
 * replaces. A comment whose reply `history` does not hold is not among them:
 * where its reply stands is not known. A comment on a document stays.
 */
export function commentsReplaced(history: HeldTranscript, comments: readonly CommentPlace[], blockId: string): string[] {
  const place = (id: string): number | null => {
    for (const window of history.windows) {
      const at = window.blocks.findIndex((block) => block.id === id)
      if (at >= 0)
        return window.start + at
    }
    return null
  }
  const target = place(blockId)
  if (target === null)
    return []
  return comments.flatMap((comment) => {
    const reply = replyOf(comment.on)
    const at = reply === null ? null : place(reply)
    return at !== null && at >= target ? [comment.id] : []
  })
}

/** Where a comment stands: its id, and the reply's block or the document it is on. */
export interface CommentPlace {
  id: string
  on: CommentOn
}

/** Brings a comment's box into view and marks it (`CountPill.vue`). */
export type CommentRevealer = (comment: CommentPlace) => void

const commentRevealerKey: InjectionKey<CommentRevealer> = Symbol('comment-revealer')

/** Gives the comments pill below the way to show a comment's box. */
export function provideCommentRevealer(revealer: CommentRevealer): void {
  provide(commentRevealerKey, revealer)
}

/** The way to show a comment's box; none where no conversation is shown. */
export function useCommentRevealer(): CommentRevealer | null {
  return inject(commentRevealerKey, null)
}

/** Whether a message says something: words, or a file. */
export function saysSomething(message: DraftMessage): boolean {
  return message.fileIds.length > 0 || message.text.replaceAll(ATTACHMENT_MARK, '').trim() !== ''
}

/**
 * The comments a sent message holds, as its `user` or `steer` block keeps them;
 * none for any other block.
 */
export function sentComments(block: { type: string; comments?: readonly MessageComment[] }): readonly MessageComment[] {
  return block.type === 'user' || block.type === 'steer' ? block.comments ?? [] : []
}

/**
 * The comments the conversation's messages sent, those still on their way or
 * waiting for the agent included, which mark the replies they stand on
 * dimmer: each once, as a message the session took is also the page's until
 * the transcript holds it. An open edit of a sent message shows the comments
 * it holds in place of those the message sent.
 */
export function sentByMessages(messages: {
  /** The transcript's blocks the page holds. */
  blocks: readonly { id: string; type: string; comments?: readonly MessageComment[] }[]
  edited: EditedComments | null
  /** The messages waiting for the agent: steers and the queue. */
  waiting: readonly { comments?: readonly MessageComment[] }[]
  /** The messages on their way, as the page shows them. */
  submitting: readonly { comments?: readonly ShownComment[] }[]
}): ShownComment[] {
  const { blocks, edited, waiting, submitting } = messages
  const all = [
    ...blocks.flatMap((block) => (block.id === edited?.blockId ? [] : sentComments(block))).map(shownComment),
    // Whether the page holds the edited message or not: its boxes stand on
    // what its comments quote.
    ...(edited?.comments ?? []).map(shownComment),
    ...waiting.flatMap((message) => message.comments ?? []).map(shownComment),
    ...submitting.flatMap((message) => message.comments ?? []),
  ]
  return all.filter((comment, index) => all.findIndex((each) => each.id === comment.id) === index)
}

/**
 * A comment as a message's bubble shows it: its quote, and its message as
 * Markdown with a capsule for each file.
 */
export interface ShownComment extends Omit<MessageComment, 'content'> {
  markdown: string
  attachments: readonly MessageCapsule[]
}

/** A sent comment as its bubble shows it. */
export function shownComment({ content, ...comment }: MessageComment): ShownComment {
  const { markdown, capsules } = contentMessage(content)
  return { ...comment, markdown, attachments: capsules }
}

/** What a comment says: the options an answer picked, several as a list, then its own message. */
export function commentWords({ picked = [], markdown }: Pick<ShownComment, 'picked' | 'markdown'>): string {
  const options = picked.length > 1 ? picked.map((option) => `- ${option}`).join('\n') : picked[0] ?? ''
  return [options, markdown].filter((part) => part !== '').join('\n\n')
}

/**
 * `comments` as one message before a message's own, as the model reads them:
 * each quoted text as a `>` quote, in bold among the text around it
 * (`inContext`), or each quoted picture as its capsule, then the comment's
 * message, a blank line between each, and a line that names the document
 * before a run of comments on one (`documentHeading`).
 * The page's twin of the backend's `comments_content`, by which Copy Message
 * and Send to Conversation take a message's comments, their files as files.
 */
export function commentsMessage(comments: readonly ShownComment[]): { markdown: string; capsules: MessageCapsule[] } {
  const parts: string[] = []
  const capsules: MessageCapsule[] = []
  let previous: CommentOn | null = null
  for (const comment of comments) {
    const heading = previous && sameOn(previous, comment.on) ? null : documentHeading(comment.on)
    if (heading !== null)
      parts.push(heading)
    previous = comment.on
    if (comment.picture) {
      const picture = contentMessage([{ type: 'image', source: comment.picture }])
      parts.push(picture.markdown)
      capsules.push(...picture.capsules)
    } else {
      parts.push(markdownQuote(inContext(comment)))
    }
    parts.push(commentWords(comment))
    capsules.push(...comment.attachments)
  }
  return { markdown: parts.filter((part) => part !== '').join('\n\n'), capsules }
}

/**
 * The line that names the reply block or document `on` before the comments on
 * it, the page's twin of the backend's `CommentOn::heading`: a reply block as
 * `` `Weekly orders` (widget w1): ``, a file as `` `device:<id>/abs/path`: ``,
 * a Windows path as `device:<id>/C:/Users/…`, an attachment as
 * `` `plan.md` (attachment a7): ``, a document's block before its document
 * as ``The `jush-widget` block 2, `Weekly orders`, of `plan.md` (attachment a7):``;
 * null for a reply and its choices.
 */
export function documentHeading(on: CommentOn): string | null {
  let document: string
  switch (on.kind) {
    case 'reply':
    case 'choices':
      return null
    case 'reply_block':
      return `\`${on.title}\` (${on.tag} ${on.id}):`
    case 'file':
      document = on.path.startsWith('/')
        ? `\`device:${on.device}${on.path}\``
        : `\`device:${on.device}/${on.path.replaceAll('\\', '/')}\``
      break
    case 'attachment':
      document = `\`${on.name}\` (attachment ${on.id})`
      break
  }
  const block = on.block
  return block ? `The \`jush-${block.tag}\` block ${block.number}, \`${block.title}\`, of ${document}:` : `${document}:`
}

/**
 * The words a comment quotes in bold among the text around them, as
 * `fix it, then **start at 1% of users** again.`; the quote alone for a
 * comment that kept no text around it. The page's twin of the backend's
 * `in_context`, which trims the whitespace Rust's `char::is_whitespace`
 * names, the Unicode `White_Space` property.
 */
function inContext({ quote, prefix = '', suffix = '' }: Pick<MessageComment, 'quote' | 'prefix' | 'suffix'>): string {
  const before = prefix.replace(/^\p{White_Space}+/u, '')
  const after = suffix.replace(/\p{White_Space}+$/u, '')
  return before === '' && after === '' ? quote : `${before}**${quote}**${after}`
}

/** `text` as a Markdown quote, each line after `> `, an empty one as `>`: the page's twin of the backend's `markdown_quote`. */
function markdownQuote(text: string): string {
  const lines = text.split('\n').map((line) => line.replace(/\r$/, ''))
  // As Rust's `str::lines`: a final line break ends the last line and starts
  // none.
  if (lines.at(-1) === '')
    lines.pop()
  return lines.map((line) => (line === '' ? '>' : `> ${line}`)).join('\n')
}

/** A transcript block passed to `inReadingOrder`: an ID, or a block with its text for reply-block positions. */
export type OrderedTranscriptBlock = string | { id: string; text?: string }

/**
 * `comments` in the order the conversation reads: comments on a reply's prose
 * and answers to its choices first, by the place of their reply among
 * `blocks` (unloaded replies after them);
 * then reply-block comments (such as widgets), by their reply's place and then
 * by the block's position in that reply's text (falling back to first-comment
 * order when the reply's text is absent); then document comments, each
 * document in the order its first comment has among `comments`, its own
 * text's first and then its blocks', those of a tag together, by their place
 * among that tag's blocks. On one reply, block, or document, by where each
 * stands in its reading order, words and pictures together (`at`); a picture
 * comes before the words right after it.
 */
export function inReadingOrder<T extends CommentAnchor>(comments: readonly T[], blocks: readonly OrderedTranscriptBlock[]): T[] {
  const place = new Map<string, number>()
  const textByBlock = new Map<string, string>()
  blocks.forEach((entry, index) => {
    const id = typeof entry === 'string' ? entry : entry.id
    place.set(id, index)
    if (typeof entry !== 'string' && typeof entry.text === 'string')
      textByBlock.set(id, entry.text)
  })
  const replyBlocks: CommentOn[] = []
  const documents: CommentOn[] = []
  /** The tags of the documents' blocks, in the order of their first comments. */
  const blockTags: string[] = []
  const key = (comment: T): [number, number, number, number] => {
    if (comment.on.kind === 'reply' || comment.on.kind === 'choices')
      return [0, place.get(comment.on.blockId) ?? blocks.length, 0, 0]
    if (comment.on.kind === 'reply_block') {
      let seen = replyBlocks.findIndex((on) => sameOn(on, comment.on))
      if (seen < 0)
        seen = replyBlocks.push(comment.on) - 1
      const text = textByBlock.get(comment.on.blockId)
      const offset = text !== undefined ? replyBlockOffset(text, comment.on.tag, comment.on.id) : null
      return [1, place.get(comment.on.blockId) ?? blocks.length, offset ?? Number.MAX_SAFE_INTEGER, seen]
    }
    let at = documents.findIndex((on) => sameDocument(on, comment.on))
    if (at < 0)
      at = documents.push(comment.on) - 1
    const block = documentBlockOf(comment.on)
    let tag = block ? blockTags.indexOf(block.tag) : -1
    if (block && tag < 0)
      tag = blockTags.push(block.tag) - 1
    return [2, at, tag, block?.number ?? 0]
  }
  const words = (comment: T) => (comment.picture ? 0 : 1)
  return comments
    .map((comment) => ({ comment, key: key(comment) }))
    .sort((a, b) =>
      a.key[0] - b.key[0]
      || a.key[1] - b.key[1]
      || a.key[2] - b.key[2]
      || a.key[3] - b.key[3]
      || a.comment.at - b.comment.at
      || words(a.comment) - words(b.comment))
    .map(({ comment }) => comment)
}
