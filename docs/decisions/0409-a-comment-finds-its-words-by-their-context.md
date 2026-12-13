---
status: accepted
---

# A comment finds its words by their context

Supersedes:

- 0392 (A previewed document takes comments as a reply does), the sentences
  that words that moved are found again by their quote, nearest their old
  place, and that a document that no longer holds them shows neither mark
  nor box.
- 0399 (A widget takes comments), the sentence that a widget's frame
  re-anchors its marks by offset with a nearest-quote fallback.
- 0407 (A Markdown document draws its widgets), the sentences that a block is
  known by its number, and that a widget inserted above a commented one
  takes its comments.
- 0408 (A sent comment leaves the document it was on), the sentence that a
  sent comment whose words the agent rewrote shows nothing on the document
  during an edit.

## Problem

Alex's `plan.md` says *start at 1% of users* twice: once under *Rollout*
and once under *Rollback*. Alex selects the second one and comments
*Rollback should restart at 0.1%, not 1%.* Before Alex sends it, the agent
adds a paragraph at the top of the plan. The comment's mark and box jump to
the sentence under *Rollout*.

A comment keeps its quote and its offsets in the rendered text. When the
offsets no longer hold the quote, the page takes the place that holds the
same words nearest the old offset. The new paragraph is longer than the
distance between the two sentences, so the first one is now nearer. Nothing
tells the two places apart:

- The page keeps no text around the quote.
- The model reads only the quote and the file's name, so even the sent
  comment does not say which sentence Alex meant.
- A comment on a widget that a document draws knows its widget by number
  only. A widget that the agent inserts above it takes its comments.
- Words that the agent edited slightly, such as *1%* changed to *0.1%*,
  are not found at all, and a comment whose words are gone disappears from
  the document while it still waits to be sent.

## Decision

A comment keeps the text just before and after its words, finds them again
by that text, and marks nothing rather than guessing.

- **What a comment keeps.** Up to 32 characters of the rendered text before
  the quote (`prefix`) and after it (`suffix`), as the page renders them
  when the comment is made. A comment on a picture keeps none, and a side
  question keeps none: a reply does not change after the agent answers.
- **Finding the words again.** When the text at the comment's offsets is the
  quote, with the same text around it, the comment stands there. Otherwise
  every place that holds the quote, and every place that holds words close
  to it, is scored. The score weighs how alike the place is to the quote
  (50), the text before it to the prefix (20), and the text after it to the
  suffix (20). The best place stands when it scores at least 0.8 of the
  most, which the quote as it was reaches with a little more than half its
  context around it, or close words with more of it. So close words differ
  from the quote in at most 36% of its characters, and in at most 32. Of
  two places that score the same, the one nearer the old offset stands.
  Otherwise the comment has no place, even where the document still holds
  its words once: they may be another passage's, as when the agent took out
  the commented sentence and the same words stand elsewhere.
- **What the comparison reads.** The text, the quote and its context are
  compared lowercase and without whitespace. The page reads a quote as a
  selection reads: a line break as a space, a paragraph break as a blank
  line, letters in the case a style gives them. It reads the text from its
  nodes. Passages differ in their words, not in their layout.
- **The edges of the text.** An empty prefix says the quote started the
  text, and an empty suffix that it ended it, as for a comment on a
  document's title. A place elsewhere does not have that context. A line
  that the agent adds above the title therefore changes the title's
  context, as a rewritten sentence before other words does.
- **A comment without context**, as one stored before this decision, has
  only its words: it stands where they still stand as they were, nearest
  its old place, and never on close words.
- **A document's comment that has no place** stands at the start of the
  document. Its box says that the quoted text changed and what it was, and
  it has Edit and Delete. The pill steps to it as it steps to the others:

  ```text
  ┌─────────────────────────────────────────────────────────────┐
  │ (c) Quoted text changed: "pause the rollout over weekends"  │
  │     Say who turns it back on on Monday.       Delete  Edit  │
  └─────────────────────────────────────────────────────────────┘
  # Rollout
  The new upload path ships behind a flag. …
  ```

  *Quoted text changed*, not *No longer in the document*: the words may
  still be there with all the text around them rewritten.

  A sent comment that an open edit holds stands there too, with Delete.
- **A comment on a block that a document draws** finds the block by its
  title: of the document's blocks of its tag, the one with the comment's
  title, nearest the comment's number. A block without a title of its own
  is named by its number, *Widget 2*, so the comment stands in the block of
  its number when that block has no title. Otherwise the comment stands at
  the start of the document. A waiting comment takes its block's new number
  when the page places it, so the model reads where the block stands, and
  the next change starts from there.
- **Words inside a widget's frame** are found again the same way. For each
  text the frame shows, it asks its page where the marks' words stand, and
  the page answers with the same matcher that it uses for its own text,
  from the quote and context it holds itself: the frame runs the widget's
  own scripts, which may say anything. Until the answer comes, the marks
  stay as they were. The page keeps at most 32 characters of the context
  that a frame sends with a selection.
- **What the model reads.** Each quote in bold, among the text around it:

  ```text
  `device:<id>/Users/alex/docs/plan.md`:

  > turn the flag off, fix it, then **start at 1% of users** again.

  Rollback should restart at 0.1%, not 1%.
  ```

  A comment that kept no context reads as before, the quote alone.

### The design

`Comment` gains two strings, empty where nothing stood around the quote:

```rust
#[serde(default, skip_serializing_if = "String::is_empty")]
#[garde(skip)]
pub prefix: String,
#[serde(default, skip_serializing_if = "String::is_empty")]
#[garde(skip)]
pub suffix: String,
```

`comments_content` writes the quote in bold between them (`in_context`), and
the page's twin `commentsMessage` does the same for Copy Message
(`inContext`).

`web-ui`'s `agent/comments/match-quote.ts` owns the matching:

```ts
export const QUOTE_CONTEXT = 32
export function quoteContext(text: string, start: number, end: number): { prefix: string, suffix: string }
export function contextHolds(text: string, match: QuoteMatch, context: QuoteContext): boolean
export function matchQuote(text: string, quote: string, context?: QuoteContext): QuoteMatch | null
```

It searches for close words with `approx-string-match` (MIT), the
bit-parallel approximate search that Hypothesis uses. The search returns
only the places with the fewest errors, so `matchQuote` hides each level it
found and searches again, until no place left can score as high as the
best. `anchorNear` goes. `CommentLayer` finds each comment's words through
it, keeps what it found for each text until the text changes, and marks a
document's comments that have no place as `lost`. `lines.ts` puts a lost
remark's place at the start of its text.

For blocks, a page's `ReplyBlock` gains `title(facts)`. A document's
render writes each drawn block's title in `data-source-block-title`, which
the sanitizer strips from the document's own markup. `ReplyCommenting`
gains `move(id, on)`, by which the layer gives a waiting comment its
block's number. `ReplyBlockMark` and `ReplyBlockSelection` gain `prefix`
and `suffix`. The widget's frame reads `QUOTE_CONTEXT` from its name, with
the appearance, before its page loads. It sends the text around a
selection, and `find` with the text it shows and each mark's ID and old
place; `WidgetFrame` answers `found` with `matchQuote`. The plugin SDK
exports `matchQuote` and `QUOTE_CONTEXT`.

Stored comments without context read as before: the quote alone guides
the search, and the model reads the quote alone. An older page sends no
context and a newer backend takes that. A newer page meets an older
backend only until it reloads, which the release's version check asks
for.

## Spike

A probe ran the matcher on the plan from the problem and on a 1.1 MB
document:

| Case | Result |
| --- | --- |
| A paragraph added above | The *Rollback* sentence |
| That sentence then edited to *0.1%* | The edited sentence |
| Edited to *0.1%*, with *start at 2% of users* elsewhere | The edited sentence |
| The commented sentence gone, one copy left | No place |
| Three copies, the commented one gone | No place |
| The sentence's neighbors rewritten, its words unique | No place |
| A commented title renamed, its words left in the body | No place |
| A quote across 60 line breaks, a paragraph added above | The quote |
| A comment without context, only *start at 5% of users* left | No place |

The text around an unrelated copy scores about 0.2 of a match, and the
quote with such context scores 0.65 in all; around the right place, it
scores 1. The first case with no place and the last cannot be told apart
by the text around the words, which differs in both. Taking unique words
as the comment's own would keep the last case's mark, and move the first
one's to another passage: the drift this decision removes. Allowing 256
errors, as Hypothesis does, took 3.4 seconds for a 150-character quote in
the large document; 32 took 30 milliseconds.

A quote of a common word is the costly case: *the* stands 12,000 times in a
0.19 MB document, and each place's context must be weighed when the
commented sentence is gone. Measuring each side's likeness only where it
can still lift the place to the score it needs, and hiding the places
found in one pass, took that from 2.3 seconds to 0.1 seconds.

## Prior art

- **Hypothesis**
  ([`match-quote.ts`](https://github.com/hypothesis/client/blob/main/src/annotator/anchoring/match-quote.ts))
  keeps a note's quote with 32 characters on each side
  (`TextQuoteSelector`) and its position. It scores candidates with the
  same weights, the position as a tiebreaker, and lists notes it cannot
  anchor in a separate *Orphans* tab. It takes the best candidate whenever
  the quote matches with at most half its characters wrong, weighs only the
  exact places when there are any, and counts a missing prefix or suffix as
  a full match. Jush requires the score of 0.8, weighs close words beside
  exact ones, reads a missing prefix or suffix as the edge of the text, and
  lists the comments that have no place in the document itself.
- The **W3C Web Annotation Data Model**
  ([TextQuoteSelector](https://www.w3.org/TR/annotation-model/#text-quote-selector))
  defines the same `prefix` and `suffix`.

## Alternatives

- **Source line numbers** for the model. They change with every edit above
  the comment, and the rendered text has no lines.
- **The nearest place, as before, with the context only for the model.**
  The mark would still drift.
- **Hypothesis's rule without a threshold.** It marks other words where the
  comment's are gone.

## Open questions

None. Two limits remain:

- Two blocks of the same tag and title are told apart by their number. A
  block that the agent adds above both while the document is not open can
  move a comment from one to the other.
- The pill steps through a document's comments in the order their words
  stood in when each was made. A lost comment stands at the start of the
  document, but the pill reaches it in that order.
