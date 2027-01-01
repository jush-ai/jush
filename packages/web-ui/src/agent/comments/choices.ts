import { inject, provide, type InjectionKey } from 'vue'
import { CHOICES_ATTRIBUTE } from '../../markdown/render'
import { anchorOf, offsetBefore } from './anchors'
import type { CommentAnchor, CommentPlace, DraftMessage, MessageFiles, ShownComment, WaitingComment } from './comments'

/**
 * A reply's questions with choices: the options under each, which the user
 * answers by a click, or in their own words.
 *
 * An answer is a comment that stands on its choices and quotes their question,
 * so it waits in the draft, is sent, shown and edited as a comment is. What is
 * asked and not answered comes from the backend, since the page holds only a
 * part of a long conversation; the answers in the draft and on their way are
 * the page's to take off.
 */

/** A question by its place: the choices `number`, from 1, of a reply's text block. */
export interface ChoicesPlace {
  blockId: string
  number: number
}

/** A question of an ended turn that no sent message answers. */
export interface UnansweredChoices extends ChoicesPlace {
  /** The user ignored it: it is not counted, and can still be answered. */
  ignored: boolean
}

/** What the transcript's host does with the questions; absent where a transcript takes no answer. */
export interface ReplyChoosing {
  unanswered: readonly UnansweredChoices[]
  /** Those that wait for the user's pick, in reading order, which the chip over the composer counts. */
  open: readonly CommentPlace[]
  /**
   * Keeps `answer` in the draft, in place of one to the same question, and
   * sends the message when it was the last one open, unless the message
   * `waits` for the user, who may still add to an answer.
   */
  answer: (answer: WaitingComment, waits: boolean) => void
  ignore: (place: ChoicesPlace) => void
}

/** Whether `on` is the question at `place`. */
export function standsOnChoices(on: CommentPlace['on'], place: ChoicesPlace): boolean {
  return on.kind === 'choices' && on.blockId === place.blockId && on.number === place.number
}

/** The questions that are counted: those not ignored that none of `answers` answers. */
export function openChoices(unanswered: readonly UnansweredChoices[], answers: readonly CommentPlace[]): CommentPlace[] {
  return unanswered
    .filter((place) => !place.ignored && !answers.some(({ on }) => standsOnChoices(on, place)))
    .map(({ blockId, number }) => ({ id: `${blockId}:${number}`, on: { kind: 'choices', blockId, number } }))
}

/**
 * How a question shows now:
 *
 * - `locked`: its turn still runs, or the transcript takes no answer.
 * - `open`: it takes an answer, and may hold one that waits in the draft.
 * - `sent`: a message answered it.
 */
export interface ChoicesState {
  phase: 'locked' | 'open' | 'sent'
  ignored: boolean
  /** The answer it holds. */
  answer: ShownComment | null
  /** The waiting answer's own words, to edit. */
  content: DraftMessage | null
}

/**
 * A question's open field for the user's own words. The words belong to the
 * answer as they are written, so the field shows the answer's.
 */
export interface ChoicesField {
  /** What it holds while the question has no answer, as after Undo. */
  left: DraftMessage
  /** It has a send button, so its words are unfinished until that is used. */
  sends: boolean
}

/** What a question's options do in the transcript they stand in. */
export interface ChoicesSource {
  state: (place: ChoicesPlace) => ChoicesState
  /** The files an answer's words take; null where the transcript takes no answer. */
  files: () => MessageFiles | null
  /**
   * Makes `answer` the question's. `sends` says that the user is done with it,
   * so it sends the message when it leaves no question open.
   */
  answer: (place: ChoicesPlace, asked: AskedAnchor, answer: Pick<WaitingComment, 'picked' | 'content'>, sends: boolean) => void
  /** Takes its answer back, and goes on with `field`, or none. */
  takeBack: (place: ChoicesPlace, field: ChoicesField | null) => void
  /** Ignores the question, which closes its field. */
  ignore: (place: ChoicesPlace) => void
  /** What its open field holds; null while it is closed. */
  writing: (place: ChoicesPlace) => DraftMessage | null
  /**
   * Opens the question's field, or closes it. The host keeps it, since a
   * question scrolled away is not drawn.
   */
  showField: (place: ChoicesPlace, field: ChoicesField | null) => void
}

const choicesKey: InjectionKey<ChoicesSource> = Symbol('choices')

/** The conversation's surface gives its transcript what its questions show and do. */
export function provideChoices(source: ChoicesSource): void {
  provide(choicesKey, source)
}

/** What the transcript's questions show and do; null outside one. */
export function useChoices(): ChoicesSource | null {
  return inject(choicesKey, null)
}

/** Where a question stands in its reply, and its words. */
export type AskedAnchor = Pick<CommentAnchor, 'start' | 'end' | 'at' | 'quote'>

/**
 * What the choices at `place` ask, in the reply's rendered text `root`: the
 * block right before them, or the words before them in a list item whose text
 * has no block of its own. Choices with nothing before them quote their options.
 */
export function askedAt(root: HTMLElement, place: HTMLElement, options: readonly string[]): AskedAnchor {
  const range = document.createRange()
  range.setEndBefore(place)
  let first: Node | null = null
  for (let node = place.previousSibling; node; node = node.previousSibling) {
    if (node instanceof HTMLElement && getComputedStyle(node).display !== 'inline') {
      if (!first && !node.hasAttribute(CHOICES_ATTRIBUTE)) {
        range.selectNodeContents(node)
        first = node
      }
      break
    }
    if (node.textContent?.trim()) {
      range.setStartBefore(node)
      first = node
    }
  }
  const at = offsetBefore(root, place)
  const anchor = first && anchorOf(root, range)
  const quote = anchor ? range.toString().trim() : ''
  return anchor && quote
    ? { start: anchor.start, end: anchor.end, at, quote }
    : { start: at, end: at + 1, at, quote: options.join(' / ') }
}
