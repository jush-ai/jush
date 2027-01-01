/**
 * A choices block: the options a reply offers after a question, which the user
 * answers by a click.
 *
 * ```html
 * <choices>
 * <option>Delete it</option>
 * <option>Keep it for now</option>
 * </choices>
 * ```
 *
 * It starts a line, as an attachment block does (`attachment-block.ts`), and
 * holds only options, each on one line with some words; `<choices multiple>`
 * takes several picks. One that never closes or holds no option is the text it
 * is. The backend follows the same rule to know what a reply asks
 * (`offered_choices` in `crates/backend-database/src/shares.rs`).
 */
const CHOICES_TAG = String.raw`<choices( multiple)?>((?:\s*<option>(?!\s*<\/option>)(?:(?!<\/option>)[^\n])+<\/option>)+)\s*<\/choices>[ \t]*`

/** The block starting a text, up to three spaces in, with its last line's end. */
const AT_START = new RegExp(String.raw`^ {0,3}${CHOICES_TAG}(?:\n|$)`)

/** A later line of the text that starts a block, up to three spaces in. */
const A_LATER_LINE = new RegExp(String.raw`\n {0,3}${CHOICES_TAG}(?:\n|$)`)

const OPTION = /<option>([^\n]*?)<\/option>/g

/** Each line of a choices block, which shows none of its characters as the text they are. */
export const CHOICES_LINES: readonly string[] = [
  String.raw`^[ \t]*<choices(?: multiple)?>[ \t]*$`,
  String.raw`^[ \t]*<option>.*<\/option>[ \t]*$`,
  String.raw`^[ \t]*<\/choices>[ \t]*$`,
]

/** What a choices block offers. */
export interface OfferedChoices {
  options: string[]
  /** Several options can be picked. */
  multiple: boolean
}

/** The choices block that starts `src`, whole, with what it offers; null when none does. */
export function choicesBlockAt(src: string): { raw: string } & OfferedChoices | null {
  const found = AT_START.exec(src)
  return found
    ? {
        raw: found[0],
        multiple: found[1] !== undefined,
        options: [...found[2]!.matchAll(OPTION)].map((option) => option[1]!.trim()),
      }
    : null
}

/**
 * Where the first line of `src` after its first that starts a choices block
 * starts, which ends the paragraph before it; undefined when none does.
 */
export function choicesBlockStart(src: string): number | undefined {
  const found = A_LATER_LINE.exec(src)
  return found ? found.index + 1 : undefined
}

/** Whether `text` is the start of a choices block, not yet whole. */
function startsChoices(text: string): boolean {
  const opening = ['<choices>', '<choices multiple>'].find((tag) => text.startsWith(tag))
  if (!opening)
    return '<choices multiple>'.startsWith(text) || '<choices>'.startsWith(text)
  let rest = text.slice(opening.length)
  for (;;) {
    rest = rest.replace(/^[\s>]+/, '')
    if ('<option>'.startsWith(rest) || (rest !== '</choices>' && '</choices>'.startsWith(rest)))
      return true
    if (!rest.startsWith('<option>'))
      return false
    const end = rest.indexOf('</option>')
    if (end < 0)
      return !rest.includes('\n')
    rest = rest.slice(end + '</option>'.length)
  }
}

/**
 * Where the choices block a text written so far ends in starts, before the
 * list marker or quote that only it stands in, or -1: until it closes, its tags
 * would show as text and then go.
 */
export function openChoicesAt(text: string): number {
  const named = text.lastIndexOf('<choices')
  const at = named >= 0 ? named : text.indexOf('<', text.lastIndexOf('\n') + 1)
  if (at < 0)
    return -1
  const line = text.lastIndexOf('\n', at) + 1
  return /^[ \t]*(?:(?:>|[-*+]|\d+[.)])[ \t]*)*$/.test(text.slice(line, at)) && startsChoices(text.slice(at)) ? line : -1
}
