// The source line each block of a rendered Markdown document starts on, kept
// on its element (`SOURCE_LINE_ATTRIBUTE`), so a link to a line of the file
// finds the element that shows it, as VS Code's preview finds one by its
// `data-line`.
//
// marked keeps no lines, but every token keeps its raw text, found in the
// text it was lexed from after the token before it: a block starts on that
// text's first line plus the newlines before its raw text there. The lines
// are counted once the lexer is done (`processAllTokens`), before an
// extension changes a token, as an alert drops its marker. The parser writes
// a block's line on the first element its HTML opens, whichever renderer
// wrote it; a list item and a table row, which marked renders without its
// parser, write theirs in their own renderers.
//
// The attribute holds the render's key until the sanitizer keeps it
// (`keptSourceLine`), so a document's own `data-source-line` is dropped.
import { Parser, type MarkedExtension, type Token, type Tokens } from 'marked'

export const SOURCE_LINE_ATTRIBUTE = 'data-source-line'

/** The first line of each block token of the render in progress, from 1. */
let lines = new WeakMap<object, number>()
/** The text the render in progress lexes, its line breaks as the lexer reads them. */
let source = ''
/** What only the render in progress writes, which a document cannot know. */
let key = ''
/** The table the render in progress writes, and the rows it has written. */
let table: { line: number, rows: number } | null = null

/**
 * The tokens whose HTML is no element of their own: a tight list item's text,
 * which its item holds, and its task's box. An element they open, such as a
 * link at an item's start, is part of the item.
 */
const NO_BLOCK = new Set(['text', 'checkbox', 'space', 'def'])

function newlines(text: string): number {
  let found = 0
  for (let at = text.indexOf('\n'); at !== -1; at = text.indexOf('\n', at + 1))
    found += 1
  return found
}

/**
 * Calls `found` with each of `parts` and the line it starts on, in `text`,
 * which starts on `line`. Each part is looked for after the one before it,
 * past nothing but blank space: a quote's lexer joins the pieces it lexed
 * apart without the line break between them, so counting their raw text
 * alone would put the rest a line early. A part not found there is counted
 * from where the one before it ended.
 */
function eachLine<T extends { raw: string }>(parts: readonly T[], text: string, line: number, found: (part: T, line: number) => void): void {
  let at = 0
  let counted = line
  for (const part of parts) {
    let start = at
    while (!text.startsWith(part.raw, start) && /\s/.test(text.charAt(start)))
      start += 1
    if (text.startsWith(part.raw, start)) {
      counted += newlines(text.slice(at, start))
      at = start
    }
    found(part, counted)
    counted += newlines(part.raw)
    at += part.raw.length
  }
}

/** Records the line of each of `tokens`, lexed from `text`, which starts on `line`, and of the blocks they hold. */
function count(tokens: readonly Token[], text: string, line: number): void {
  eachLine(tokens, text, line, (token, at) => {
    lines.set(token, at)
    if (token.type === 'blockquote') {
      const quote = token as Tokens.Blockquote
      count(quote.tokens, quote.text, at)
    } else if (token.type === 'list') {
      eachLine((token as Tokens.List).items, token.raw, at, (item, itemAt) => {
        lines.set(item, itemAt)
        count(item.tokens, item.text, itemAt)
      })
    }
  })
}

function attribute(line: number | undefined): string {
  return line === undefined ? '' : ` ${SOURCE_LINE_ATTRIBUTE}="${key}:${line}"`
}

/** `html` with the token's line on the first element it opens, and a code block's on its code. */
function withLine(html: string, token: Token): string {
  const line = lines.get(token)
  if (line === undefined || NO_BLOCK.has(token.type))
    return html
  const opened = html.replace(/^\s*<[A-Za-z][\w-]*/, (tag) => tag + attribute(line))
  if (token.type !== 'code')
    return opened
  // The code starts on the line after a fence, and on the block's own when indented.
  const code = (token as Tokens.Code).codeBlockStyle === 'indented' ? line : line + 1
  return opened.replace(/<code\b/, (tag) => tag + attribute(code))
}

class SourceLineParser extends Parser {
  override parse(tokens: Token[]): string {
    let html = ''
    for (const token of tokens) {
      if (token.type === 'table')
        table = { line: lines.get(token) ?? 0, rows: 0 }
      html += withLine(super.parse([token]), token)
    }
    return html
  }
}

/**
 * Writes each block's source line on its element, with a key the next render
 * changes. A reader that takes it has the sanitizer keep the attribute only
 * through `keptSourceLine`.
 */
export const sourceLines: MarkedExtension = {
  hooks: {
    preprocess(markdown) {
      // The lexer reads every line break as `\n`.
      source = markdown.replace(/\r\n?/g, '\n')
      return markdown
    },
    processAllTokens(tokens) {
      if (this.block) {
        lines = new WeakMap()
        key = crypto.randomUUID()
        count(tokens, source, 1)
      }
      return tokens
    },
    provideParser() {
      return this.block ? (tokens, options) => new SourceLineParser(options).parse(tokens) : Parser.parseInline
    },
  },
  renderer: {
    listitem(item) {
      return `<li${attribute(lines.get(item))}>${this.parser.parse(item.tokens)}</li>\n`
    },
    tablerow({ text }) {
      // A table's head is its first line; its rows start below the line under the head.
      const line = table && table.line > 0 ? table.line + (table.rows === 0 ? 0 : table.rows + 1) : undefined
      if (table)
        table.rows += 1
      return `<tr${attribute(line)}>\n${text}</tr>\n`
    },
  },
}

/**
 * The line an attribute `SOURCE_LINE_ATTRIBUTE` holds, when the render in
 * progress wrote it; null for any other, which the sanitizer drops.
 */
export function keptSourceLine(value: string): string | null {
  const [written, line] = value.split(':')
  return key !== '' && written === key && line !== undefined && /^[1-9]\d*$/.test(line) ? line : null
}

/**
 * Where line `line` of the source shows under `root`: the last element that
 * starts on or before it, and when that is a code block's code, the line of
 * the code it is, from 0. Null when no element starts by then, as for a line
 * of a comment the document opens with.
 */
export function sourceLineAt(root: Element, line: number): { element: HTMLElement, codeLine: number | null } | null {
  let found: HTMLElement | null = null
  let start = 0
  for (const element of root.querySelectorAll<HTMLElement>(`[${SOURCE_LINE_ATTRIBUTE}]`)) {
    const at = Number(element.getAttribute(SOURCE_LINE_ATTRIBUTE))
    if (at <= line) {
      found = element
      start = at
    }
  }
  if (!found)
    return null
  // A code block's code, not an HTML block that opens with `<code>`.
  if (!found.matches('.code-block > pre > code'))
    return { element: found, codeLine: null }
  const codeLines = (found.textContent ?? '').replace(/\n$/, '').split('\n').length
  return line - start < codeLines
    ? { element: found, codeLine: line - start }
    : { element: found.closest<HTMLElement>(`.code-block, pre`) ?? found, codeLine: null }
}
