---
status: accepted, superseded in part by 0409
---

# A widget takes comments as a reply does

## Problem

An agent answers with a widget — a chart, a KPI grid, or a comparison table
— in a reply (`<widget id="w1" />`). The user reads a figure inside it, such
as `12,480`, and wants to comment "Is 12,480 net of refunds?" the way they
comment on a sentence of a reply or a previewed Markdown document: select the
words, write the comment under them, see the yellow mark and comment box, and
send it together with other comments in the composer's pill. Today a widget
lives in an opaque-origin sandboxed frame that neither reports its selection
to the page nor paints comment marks, so selecting text inside a widget
offers no comment field. The user has to copy the figure, paste it into the
composer by hand, and explain which widget it came from.

## Decision

Text rendered inside a widget takes comments as a reply and a previewed
Markdown document do: it opens the page's one comment field, waits in the
same draft and composer pill, paints the same yellow highlight inside the
widget, stacks standard comment boxes right below the widget card, and sends
with the same message.

```text
  Orders rose through Q3, led by returning buyers:

  ┌────────────────────────────────────────────────────────┐
  │ Weekly orders                                [▣▣] [⇪] │
  │                                                        │
  │   Total orders: ‾12,480‾ (+14% QoQ)                    │
  │   [chart / table...]                                   │
  └────────────────────────────────────────────────────────┘
  ┌────────────────────────────────────────────────────────┐
  │ 💬 Is 12,480 net of refunds?                     🗑 ✎  │
  └────────────────────────────────────────────────────────┘
  ┌────────────────────────────────────────────────────────┐
  │ (2 Comments ×)  Ask anything…                          │
  └────────────────────────────────────────────────────────┘
```

- **Making one.** Selecting text inside a widget (HTML text or SVG `<text>`)
  opens the page's one comment field under the selected lines once the mouse
  button is released. Typing starts in the field right away while the widget
  keeps its selection; Return saves the comment and focuses the composer,
  ⌘Return (Control-Return) sends it at once, ⌘C while the field is empty
  copies the selected text, and Escape closes the field while leaving the
  selection intact. Selecting in a widget clears any selection in the host
  page or another widget, and vice versa, so the page always has one active
  selection. Right-clicking inside a widget keeps the browser's native
  context menu.
- **Its highlight and box.** Inside the widget frame, only the yellow
  highlight (`::highlight(comment)`, dimmer for sent comments) is painted —
  no box is injected into the widget's DOM. The standard `CommentItem` boxes
  stand outside and directly beneath the widget card in the reply, matching
  how comments on code blocks, tables, display math, and pictures stand
  after their block. Dynamic widgets whose DOM changes (such as switching a
  tab) re-anchor marks by character offset with a nearest-quote fallback: if
  a tab hides the quoted words, the highlight disappears until they return,
  while the box beneath the card and the waiting draft stay intact.
- **The pill and reveal.** The composer's pill counts widget comments
  alongside reply and document comments and steps through them in reading
  order: reply prose comments first (in transcript order), then reply-block
  comments (in transcript order of their reply and their block's position in
  that reply, grouped by block, ordered by offset inside the block), then
  document comments (in order of first comment). Clicking the pill scrolls to
  the comment box beneath the widget — loading an unloaded transcript window
  if needed — flashes the box, and asks the widget to scroll the highlighted
  words into view if the widget scrolls internally.
- **The sent message.** In the user bubble, a run of comments on one widget
  stands under a line with a block icon and the widget's title (such as
  *Weekly orders*); clicking it scrolls to that reply block in the
  transcript, and where no revealer exists (as on a shared page) it stays
  plain text.
- **What the model reads.** The same heading convention as an attachment
  (`` `plan.md` (attachment a7): ``), naming the block's title, tag, and ID
  before each run of comments on it:

  ```text
  > returning buyers

  Break out new vs. returning by month.

  `Weekly orders` (widget w1):

  > 12,480

  Is 12,480 net of refunds?
  ```

- **Replacement and scope.** Editing, regenerating, or switching versions of
  a reply drops waiting comments on that reply's widgets along with comments
  on its prose. On a phone, widgets take no new comments, while comments made
  elsewhere still paint their yellow highlight inside the widget and show
  their box beneath it, matching reply comments. Archived conversations,
  shared conversations, and standalone shared widget pages (`whole: true`)
  neither paint marks nor take comments.

What is not part of this decision: side questions (Ask) on a widget,
comments on images inside a widget, custom right-click menus inside a
widget, and text selection inside `<canvas>` bitmaps (which browsers do not
select as text).

### The design

**Where a comment stands.** `CommentOn` gains a generic `ReplyBlock`
variant, mirroring `ShareTarget::ReplyBlock` so `shared-types` and `web-ui`
never hardcode a specific plugin name:

```rust
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum CommentOn {
    /// A text block of the agent's reply.
    Reply { block_id: BlockId },
    /// A plugin's reply block inside a reply, such as a widget (`<widget id="w1" />`).
    ReplyBlock {
        block_id: BlockId,
        tag: String,
        id: String,
        title: String,
    },
    /// A file of a device, by its absolute path, as Files or another
    /// device's tab previews it.
    File { device: DeviceId, path: String },
    /// An attachment of the conversation, by its number such as `a7`, and
    /// its file's name, previewed from its stored copy.
    Attachment { id: String, name: String },
}
```

`start`, `end`, and `at` are character offsets into the block's own rendered
text. `CommentOn::heading` returns ``Some(format!("`{title}` ({tag} {id}):"))``
for `ReplyBlock`, mirrored by `documentHeading` in `web-ui`. Placing reply
prose comments ahead of `ReplyBlock` comments in `inReadingOrder` ensures a
prose comment (which has no heading) never follows a widget heading in
either the model prompt or the user bubble. `commentsReplaced` checks the
owning reply `block_id` of both `Reply` and `ReplyBlock`.

**Stored data.** Adding an enum variant to `CommentOn` is additive: every
existing stored comment in transcripts, queues, and drafts continues to
deserialize unchanged, with no block format bump or database migration.
Marking `.reply-block` with `data-no-anchor` excludes widget card chrome
(its title row and status note) from reply prose offsets; any existing
comment stored on prose after a widget re-anchors through `anchorNear`. An
older page that does not recognize `reply_block` reloads to the new page, as
for any protocol change.

**One layer owns the boxes.** `AgentMessageList`'s existing `CommentLayer`
draws both `reply` and `reply_block` comments:

- `.reply-block` joins `UNCUT` in `lines.ts` and carries `data-no-anchor` so
  the widget's title row is excluded from the reply's own prose offsets.
- For `reply_block`, `CommentLayer` resolves
  `[data-reply-block="<tag>"][data-reply-block-id="<id>"]` inside the
  reply's `.markdown-body` as the range for `placeRemarks`, which places
  each `CommentItem` immediately after the widget card via the existing
  `<Teleport>` path, while skipping host `CSS.highlights` and picture
  outlines for that comment.
- `revealComment` scrolls and flashes `[data-comment-id="..."]` as today and
  bumps a reveal signal for the comment's reply block so the widget scrolls
  the highlight into view internally.

**Plugin-SDK bridge.** The shell (`web-ui`) owns all comment state, the
floating `SelectionField`, and every `CommentItem`. A plugin page knows
nothing about them and speaks only through a small generic prop passed to a
reply block's component by `StreamedMarkdown` (from `@jush-ai/plugin-sdk`,
alongside `share`):

```ts
export interface ReplyBlockMark {
  id: string
  start: number
  end: number
  quote: string
  sent: boolean
}

export interface ReplyBlockSelection {
  start: number
  end: number
  quote: string
  title: string
  rect: () => DOMRect
  element: Element
  pressing: boolean
  clear: () => void
}

export interface ReplyBlockCommenting {
  readonly marks: ComputedRef<readonly ReplyBlockMark[]>
  readonly revealed: ComputedRef<{ id: string; seq: number } | null>
  consumeReveal: (seq: number) => void
  select: (selection: ReplyBlockSelection | null) => void
  pointer: (down: boolean) => void
}
```

`SelectionFieldHost` adds a reply-block selection slot (`blockSelection`)
alongside `pictureField` and host `selection`, reusing the same
`SelectionField`, `FramedField`, positioning, focus, Escape dismissal, and
single-selection coordination (with each mounted block instance keyed by a
unique `Symbol` so multiple blocks or gallery specimens never collide). A
non-prevented bubble `mousedown` on the host clears a block selection while
controls that call `@mousedown.prevent` (such as the comments pill) preserve
it, matching reply selections. `⌘C` while the field is empty delegates to
`actions.copy()` via the existing `useCopy` clipboard helper.

**Widget frame protocol (`plugin-widget`).**

- `page.rs` extracts `::highlight(comment)`, `::highlight(comment-sent)`,
  and their `[data-theme="light"]` overrides directly from
  `packages/web-ui/src/styles/base.css` (`PRODUCT_THEME`) so highlight colors
  have a single source of truth.
- `bootstrap.js` handles boundary-aware text anchoring (rejecting hidden
  subtrees and non-rendered tags, inserting synthetic spaces across block,
  table-cell, `<br>`, and SVG `<text>` boundaries, and folding case so quotes
  with `text-transform` or cell tabs match DOM text), paints `CSS.highlights`
  (re-anchoring on `MutationObserver` across all attributes plus `change` and
  `toggle` events only while marks are non-empty), scrolls a mark into view
  within the widget's own scrollers on `reveal`, clears selection on
  `clearSelection`, and posts `pointer` (`down: true/false`) and `selection`
  (`start`, `end`, `quote`, line-bounds `rect` in iframe coordinates,
  `pressing`) to the parent — updating `rect` on internal scroll while a
  selection is active.
- `WidgetFrame.vue` enforces the sandbox boundary: incoming `pointer`
  (`down: true`) and new non-null `selection` messages are accepted only
  while the frame is focused (`document.activeElement === frame`) or hovered
  (`:hover`), preventing an untrusted or background widget script from
  forging events to clear host selections or steal keyboard focus. It maps
  iframe-local coordinates into host viewport coordinates clamped to the
  iframe's bounding box, re-sends `marks` whenever the frame reloads (such as
  on theme changes), and flushes pending `reveal` requests once loaded before
  calling `consumeReveal` so they neither drop on late loads nor replay.
- `WidgetBlock.vue` connects `props.comments` to `WidgetFrame` when
  `!whole && state === 'shown'`.

**Gallery.** Regenerate `packages/web-gallery/src/generated/widgets.ts` with
the updated widget bootstrap and base CSS, and add live `widget-waiting` and
`widget-sent` specimens to `GalleryComments.vue` and `SessionSection.vue`.

## Spike

Four browser behaviors across an opaque-origin `HTML_SANDBOX` iframe and
`FramedField`'s same-origin iframe were uncertain and tested directly in
Chromium (`jush browser` on a local fixture):

1. **Dual-iframe selection survival:** Dragging a selection inside the
   sandboxed widget iframe and immediately focusing `FramedField`'s editor
   kept the widget iframe's `Selection` non-collapsed and intact while
   typing into `FramedField`.
2. **`CSS.highlights` in an opaque-origin sandboxed iframe:** Setting
   `CSS.highlights.set('comment', new Highlight(range))` painted the yellow
   tint and underline cleanly on the selected text inside the sandboxed
   iframe.
3. **`⌘C` copy while `FramedField` is empty:** Intercepting `⌘C` in
   `FramedField` when its own selection is collapsed and copying the
   widget's `quote` via `useCopy` (`ClipboardItem` through the Clipboard API)
   wrote the exact quoted text to the system clipboard while keeping focus in
   `FramedField` and leaving the widget selection intact.
4. **Drag coordination:** Forwarding `pointerdown` / `pointerup` alongside
   `selectionchange` from inside the iframe delivered reliable `pressing`
   transitions (`true` during drag, `false` on release) and exact
   iframe-local bounding boxes.

No browser limitations blocked the design.

## Prior art

- **Hypothesis** anchors annotations on arbitrary web pages by character
  position plus quote fallback (`TextPositionSelector` +
  `TextQuoteSelector`) without mutating layout structure when highlights
  can be painted independently; here the widget iframe uses the same
  offset-plus-quote strategy with the CSS Custom Highlight API.
- **Figma**, **Notion**, and **Linear** attach comments on embedded cards
  and blocks outside the embed's own DOM so arbitrary embedded layouts never
  break; Jush follows this by painting only the highlight inside the widget
  frame and placing `CommentItem` beneath the widget card, matching its own
  code-block and table comment placement.

## Alternatives

- **Inject or render `CommentItem` boxes inside the widget iframe.** Rejected
  because the iframe is opaque-origin (Vue components and conversation file
  uploads cannot Teleport across it) and inserting block boxes into
  arbitrary AI-generated charts, grids, and flex layouts would break the
  widget's layout.
- **Popover on clicking a highlighted range inside the widget.** Rejected
  because comments on widgets would hide behind a click instead of staying
  visible and editable like comments on replies and documents, and would
  introduce a second comment UI.
- **Add a `CommentOn::Widget` variant instead of `ReplyBlock`.** Rejected
  because `shared-types` and `web-ui` stay plugin-agnostic (matching
  `ShareTarget::ReplyBlock`).
- **Intercept `contextmenu` inside widgets to show Jush's custom menu.**
  Rejected because selecting text already opens the floating comment field
  automatically, and replacing native right-click would break browser
  actions (Inspect, Save Image, Copy Link) inside interactive widgets.

## Open questions

None; confirmed with the user before writing this record.
