---
status: accepted
---

# A preview opens at its line

Supersedes: 0391 (A document opens in its preview), the sentence that
Preview shows the document from its start, for Markdown.

## Problem

A reply links `handbook.md` at line 1200. A click opens the file in Files,
in Preview as 0391 decided, and Preview shows the document from its start:
the address says `line=1200`, but nothing on screen moves. The reader has
to find the passage by hand, or choose Source and read it as Markdown. In a
long document the link reads as broken.

A second click on the same link, after the reader scrolled away, does
nothing in Source either: the File view shows that file at that line
already, so the `file` intent leaves its data as it is. A file of another
device does nothing on a second link at all, even to another line: its tab
is selected again as it was.

## Decision

- A Markdown document's Preview opens at the line it was opened at. The
  element that shows the line is brought into view where every reveal
  places its block, and marked for a moment, as a search result is.
  - The element is the last block that starts on or before the line: a
    heading, a paragraph, a list item, a table row, a quote, a drawn block
    or a raw HTML block. A line inside a paragraph marks the paragraph,
    whose rendering keeps no source lines.
  - A line inside a code block marks that line of the code.
  - A line inside a closed `<details>` opens it, as a browser's find does.
  - A line before the first block, such as one of a comment the document
    opens with, shows the document's start.
- Preview shows the line when it first shows the document and whenever the
  line changes, a link to the file without a line in between included.
- The line stays where it was brought while the document settles: images,
  drawn blocks and formulas that take their room above it, a render that
  draws the document anew, and a window put away and shown again. It stays
  until the reader scrolls, presses a key or a pointer in the document, or
  the file's text changes, as a browser keeps a page's fragment in view
  while the page loads. A new text of the document, as the agent writes it,
  leaves the scroll where the reader left it.
- A second link to the line a file's view shows brings it into view and
  marks it again, in Preview and in Source, as a browser scrolls again to
  the fragment of a link it shows already. The same holds for a file of
  another device, and a link to another line of it moves its tab there.
- SVG and HTML still show from their start: their rendering keeps no lines.
  Source shows the line as before.

The design:

- The document renderer writes each block's first source line on its
  element, `data-source-line`, from marked's tokens: each token's raw text
  is found in the text it was lexed from, after the token before it, and
  its line is the newlines before it there. Lines are counted before any
  extension changes a token. A list item and a table row, which marked
  renders without its parser, take theirs in their own renderers; a code
  block's `<code>` takes the line its code starts on.
- The renderer writes the attribute with a key that each render makes anew,
  and the sanitizer keeps only those, so a document's own `data-source-line`
  is dropped.
- `MarkdownDocument` takes `line` as `CodeEditor` does, and exposes
  `revealLine(line)`; `FileContent.revealLine` reaches whichever of the two
  shows the file. It holds the line, and brings it back into view each time
  the document is drawn anew or changes size, until the reader moves it.
- A reveal measures the window it scrolls in at its drawn scale, so a
  window still growing into place scrolls as far as it will stand. Source
  takes CodeMirror's scale, at which CodeMirror's heights are drawn, and
  brings the line into view again once the window stands.
- The `file` and `deviceFile` intents ask a view that already shows the
  line for a one-time `reveal` on its data. The view shows the line again
  and clears `reveal`, as it clears `tree` and `search`. The address never
  holds it, and the browser's history takes no step for it.
- A kind that keys its tabs gives the tab it selects again the data it
  shows for the request from that tab's (`IntentOutcome.updated`), as the
  pinned File view takes its data now.

## Spike

- Lines from marked's tokens: a document with a heading, a paragraph over
  two lines, a tight and a loose list, a nested list, a quote holding a
  list, a table, a fenced and an indented code block, a `<details>` block
  and Windows line breaks. Each block's first line matched the source,
  nested ones included. Counting raw text alone put a quote's lazy line a
  line early, since marked joins a quote's pieces without their line break;
  finding each token's raw text in its quote's text puts it right.
- Cost: lines add about a quarter to marked's parse, 201 ms against 162 ms
  for a 3.9 MB document.
- A window still growing into place: a reveal measured in its scaled
  rectangles landed 44 px short; measured at its drawn scale, it lands
  where the rule places it.
- Source in a window shown again by the link: measured before the window
  had a height and in its scaled rectangles, line 65 landed 52 px above the
  view's top. When CodeMirror next measured the window at full size, it
  took the change of its heights for text grown above and scrolled 54 px
  further. Measured at CodeMirror's scale and placed again once the window
  stands, it lands 324 px from the top, where the rule places it.

## Prior art

- VS Code's Markdown preview
  ([`markdownEngine.ts`](https://github.com/microsoft/vscode/blob/main/extensions/markdown-language-features/src/markdownEngine.ts),
  [`scroll-sync.ts`](https://github.com/microsoft/vscode/blob/main/extensions/markdown-language-features/preview-src/scroll-sync.ts))
  writes `data-line` on the element of every block token that has a source
  map, and scrolls to the last element that starts on or before the line,
  in proportion inside a code block. Jush takes the same mapping. It marks
  what it brings into view, and marks a code block's line itself, since a
  link names one place rather than following an editor's scroll.
- GitHub shows a link to a line of a Markdown file as plain text
  (`?plain=1`). Jush keeps Preview, which 0391 made the view a document
  opens in, and shows the line there.
- Browsers scroll to a fragment each time a link to it is followed, and
  their find opens a closed `<details>` that holds what it found.

## Alternatives

- Open a link to a line in Source: the view would switch by itself, which
  0391 removed.
- Scroll in proportion to the line's place in the text: headings, images,
  tables and drawn blocks take room out of proportion to their lines, so a
  long document lands screens away.
- Find the line's words in the rendering: Markdown's marks and soft breaks
  make them differ, and words written twice land on the first.

## Open questions

None.
