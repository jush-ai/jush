/**
 * A task board block: a line whose whole content, after the Markdown that
 * places it (a list item's marker, a quote's `>`), is the tag `<board />`,
 * the space before `/>` optional, as a credential block is its tag's
 * (`credential-block.ts`).
 */
export const BOARD_TAG = String.raw`<board ?\/>[ \t]*`

/** The tag starting a block, up to three spaces in, with its line's end. */
const AT_START = new RegExp(String.raw`^ {0,3}${BOARD_TAG}(?:\n|$)`)

/** A later line of the text that is the tag, up to three spaces in. */
const A_LATER_LINE = new RegExp(String.raw`\n {0,3}${BOARD_TAG}(?:\n|$)`)

/** The board block that starts `src`, its whole line; null when none does. */
export function boardBlockAt(src: string): { raw: string } | null {
  const found = AT_START.exec(src)
  return found ? { raw: found[0] } : null
}

/**
 * Where the first line of `src` after its first that is a board block starts,
 * which ends the paragraph before it; undefined when none is.
 */
export function boardBlockStart(src: string): number | undefined {
  const found = A_LATER_LINE.exec(src)
  return found ? found.index + 1 : undefined
}
