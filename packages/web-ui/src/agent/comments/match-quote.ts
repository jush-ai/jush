import search from 'approx-string-match'

/**
 * Finds a comment's words again in text that changed after the comment was
 * made, as a document the agent edits does, the way Hypothesis finds a
 * note's quote again in a page that changed: by the quote and the words
 * around it, never by the quote's place alone.
 *
 * Every place that holds the quote is a candidate, and every place that
 * holds words close to it. Each scores how alike it is to the quote, and the
 * text before and after it to the comment's `prefix` and `suffix`. The best
 * stands when its score shows it is the comment's; between two that score
 * the same, the one nearer the quote's old place stands. Otherwise there is
 * no place, even where the text still holds the quote's words once: they may
 * be another passage's, as when the agent took out the comment's and the same
 * words stand elsewhere, and a guess would mark words the comment is not
 * about.
 *
 * The text, the quote and its context are compared lowercase and without
 * their whitespace: a quote is read as the page reads a selection, a line's
 * break as a space, a paragraph's as a blank line, a letter in the case a
 * style gives it, while the text is read from its nodes. Passages differ in
 * their words, not in how the page lays them out.
 *
 * An empty `prefix` says the quote started the text, and an empty `suffix`
 * that it ended it, as a comment on a document's title keeps: a place
 * elsewhere does not have that context. A comment with neither, as one kept
 * before comments kept their context, has only its words to go by: it stands
 * where they still stand as they were, the nearest its old place, and
 * nowhere close words stand.
 */

/**
 * How many characters of the text before and after a quote a comment keeps:
 * enough to tell apart the places that hold the same words, as a sentence's
 * neighbors do, and few enough that the model reads them at a glance and
 * scoring them stays quick.
 */
export const QUOTE_CONTEXT = 32

/** What stood around a quote when the comment was made. */
export interface QuoteContext {
  /** The text just before the quote, up to `QUOTE_CONTEXT` characters; empty where the quote started the text. */
  prefix?: string
  /** The text just after the quote; empty where the quote ended the text. */
  suffix?: string
  /** Where the quote started in the text, which breaks a tie. */
  hint?: number
}

/** Where a quote stands in a text: its characters `start` to `end`. */
export interface QuoteMatch {
  start: number
  end: number
}

/** How much each part of a candidate counts toward its score. */
const WEIGHTS = { quote: 50, prefix: 20, suffix: 20 }

const TOTAL = WEIGHTS.quote + WEIGHTS.prefix + WEIGHTS.suffix

/**
 * The score a candidate needs: the quote as it was with more than half its
 * context still around it, or close words with more of it. Below it, a
 * candidate is as likely another passage as the comment's.
 */
const ACCEPTED = 0.8

/**
 * The share of a quote's characters a candidate may differ in and still
 * reach `ACCEPTED`, with all of its context around it.
 */
const MOST_CHANGED = 1 - (ACCEPTED * TOTAL - WEIGHTS.prefix - WEIGHTS.suffix) / WEIGHTS.quote

/**
 * The most characters a candidate may differ from the quote by, besides
 * `MOST_CHANGED` of a shorter quote's: the search takes time in proportion
 * to the text's length for each 32 of them, one machine word, so a long
 * quote in a long document is searched in milliseconds rather than seconds;
 * a passage changed in more of its characters is rewritten, not edited.
 */
const MOST_ERRORS = 32

/** The highest score a candidate that differs from a quote of `length` characters in `errors` of them can reach. */
function bound(errors: number, length: number): number {
  return (WEIGHTS.quote * (1 - errors / length) + WEIGHTS.prefix + WEIGHTS.suffix) / TOTAL
}

/** `text` lowercase, each character in its place: one whose lowercase is longer, as İ's, stays as it is. */
function lowercase(text: string): string {
  const lower = text.toLowerCase()
  if (lower.length === text.length)
    return lower
  let out = ''
  for (const each of text) {
    const low = each.toLowerCase()
    out += low.length === each.length ? low : each
  }
  return out
}

/** `text` as the matcher compares it: lowercase, without its whitespace. */
function fold(text: string): string {
  return lowercase(text).replace(/\s+/g, '')
}

/** A text folded (`fold`), with the place in the text of each of its characters. */
interface Folded {
  text: string
  at: Uint32Array
}

function foldPlaces(text: string): Folded {
  const at = new Uint32Array(text.length)
  const parts: string[] = []
  let length = 0
  for (const run of lowercase(text).matchAll(/\S+/g)) {
    parts.push(run[0])
    for (let each = 0; each < run[0].length; each++)
      at[length++] = run.index + each
  }
  return { text: parts.join(''), at: at.subarray(0, length) }
}

/** The text last folded, which the next comment on the same text searches. */
let lastFolded: { text: string, folded: Folded } | null = null

function folded(text: string): Folded {
  if (lastFolded?.text !== text)
    lastFolded = { text, folded: foldPlaces(text) }
  return lastFolded.folded
}

/** The characters `start` to `end` of a folded text, and how many of them differ from the quote. */
interface Candidate {
  start: number
  end: number
  errors: number
}

/**
 * The share of `wanted`'s characters that `text` holds as they are, from 0
 * to 1; null where it is below `least`, which the search tells at a small
 * part of the cost of telling how far below.
 */
function likeness(text: string, wanted: string, least: number): number | null {
  if (text === wanted)
    return 1
  const errors = Math.floor(wanted.length * (1 - Math.max(0, least)))
  if (errors === 0)
    return null
  const [best] = search(text, wanted, errors)
  return best ? 1 - best.errors / wanted.length : null
}

/** Each place `text` holds `quote` as it is. */
function occurrences(text: string, quote: string): Candidate[] {
  const found = []
  for (let at = text.indexOf(quote); at >= 0; at = text.indexOf(quote, at + 1))
    found.push({ start: at, end: at + quote.length, errors: 0 })
  return found
}

/** A candidate's place in the text, its score, and how far it stands from the quote's old place. */
interface Scored extends QuoteMatch {
  score: number
  distance: number
}

/** The better of `best` and `each`: the higher score, then the nearer the old place. */
function better(best: Scored | null, each: Scored): Scored {
  return !best || each.score > best.score || (each.score === best.score && each.distance < best.distance) ? each : best
}

/** `text` with the characters of each of `spans` replaced by one no quote holds, in one pass. */
function masked(text: string, spans: readonly Candidate[]): string {
  const parts: string[] = []
  let from = 0
  for (const { start, end } of [...spans].sort((a, b) => a.start - b.start)) {
    if (end <= from)
      continue
    const at = Math.max(start, from)
    parts.push(text.slice(from, at), '\u0000'.repeat(end - at))
    from = end
  }
  parts.push(text.slice(from))
  return parts.join('')
}

/**
 * Whether `text` still holds, around its characters `match.start` to
 * `match.end`, the text `context` kept around the quote: the quote has not
 * moved, and needs no search.
 */
export function contextHolds(text: string, match: QuoteMatch, context: QuoteContext): boolean {
  const { prefix = '', suffix = '' } = context
  return text.slice(Math.max(0, match.start - prefix.length), match.start) === prefix
    && text.slice(match.end, match.end + suffix.length) === suffix
}

/** Where `quote` stands in `text`, found by it and by `context`; null where the text no longer holds it. */
export function matchQuote(text: string, quote: string, context: QuoteContext = {}): QuoteMatch | null {
  const words = fold(quote)
  if (words.length === 0)
    return null
  const prefix = fold(context.prefix ?? '')
  const suffix = fold(context.suffix ?? '')
  const kept = prefix.length > 0 || suffix.length > 0
  const { text: inText, at } = folded(text)
  // How much of the text before and after `start` to `end` is the
  // context's, where it is `least` or more.
  const before = (start: number, least: number) => !kept ? 1 : prefix ? likeness(inText.slice(Math.max(0, start - prefix.length), start), prefix, least) : Number(start === 0)
  const after = (end: number, least: number) => !kept ? 1 : suffix ? likeness(inText.slice(end, end + suffix.length), suffix, least) : Number(end === inText.length)
  // The better of `best` and a candidate, which is scored only where it can
  // reach the best's score or `ACCEPTED`. Each side is first measured only
  // where it holds as much as both would need to hold alike: most places of
  // a common word fall short on both, and are passed over at a small part of
  // the cost of measuring them.
  const weigh = (best: Scored | null, { start, end, errors }: Candidate): Scored | null => {
    const need = (best?.score ?? ACCEPTED) * TOTAL - WEIGHTS.quote * (1 - errors / words.length)
    const even = need / (WEIGHTS.prefix + WEIGHTS.suffix)
    let first = before(start, even)
    let second = after(end, even)
    if (first === null && second === null)
      return best
    first ??= before(start, (need - WEIGHTS.suffix * second!) / WEIGHTS.prefix)
    second ??= after(end, (need - WEIGHTS.prefix * first!) / WEIGHTS.suffix)
    if (first === null || second === null)
      return best
    const place = { start: at[start], end: at[end - 1] + 1 }
    const score = (WEIGHTS.quote * (1 - errors / words.length) + WEIGHTS.prefix * first + WEIGHTS.suffix * second) / TOTAL
    return score >= ACCEPTED ? better(best, { ...place, score, distance: context.hint === undefined ? 0 : Math.abs(place.start - context.hint) }) : best
  }
  let found = occurrences(inText, words)
  let best = found.reduce(weigh, null)
  // The places that hold words close to the quote, as the comment's words
  // the agent edited, a level of errors at a time: the search finds only
  // those with the fewest, so each level found is hidden before the next is
  // searched, until no place left could score as high as the best.
  const most = kept ? Math.min(MOST_ERRORS, Math.floor(words.length * MOST_CHANGED)) : 0
  let fewest = 1
  let rest = inText
  while (fewest <= most && bound(fewest, words.length) >= (best?.score ?? ACCEPTED)) {
    rest = masked(rest, found)
    found = search(rest, words, most)
    if (found.length === 0)
      break
    fewest = found[0].errors + 1
    best = found.reduce(weigh, best)
  }
  return best && { start: best.start, end: best.end }
}

/**
 * The text before and after the characters `start` to `end` of `text`, as
 * a comment keeps them, `QUOTE_CONTEXT` characters each at most, never half
 * of a character a surrogate pair writes.
 */
export function quoteContext(text: string, start: number, end: number): { prefix: string, suffix: string } {
  let from = Math.max(0, start - QUOTE_CONTEXT)
  if (from > 0 && isLowSurrogate(text.charCodeAt(from)))
    from += 1
  let to = Math.min(text.length, end + QUOTE_CONTEXT)
  if (to < text.length && isLowSurrogate(text.charCodeAt(to)))
    to -= 1
  return { prefix: text.slice(from, start), suffix: text.slice(end, to) }
}

function isLowSurrogate(code: number): boolean {
  return code >= 0xDC00 && code <= 0xDFFF
}
