---
status: accepted, superseded in part by 0408 and 0409
---

# A previewed document takes comments as a reply does

## Problem

The agent writes `plan.md` and the user opens it in Files to read it. They
want to say "10% is too much here" about one sentence of it, as they can
about a sentence of a reply: select it, write a comment under it, and send
it with the others. In Files the selection offers Copy alone, so they copy
the sentence, paste it into the composer as a quote and write after it. The
comment has no mark in the document, no box under its line, no place in the
composer's *2 Comments* pill, and the next file they comment on starts the
same way again.

## Decision

A Markdown document in Preview takes comments exactly as a reply's text
does: in Files, in a file of another device, and in an attachment's tab. It
is the same comment, drawn by the same code, waiting in the same draft and
sent in the same message.

```text
 Conversation                        │ plan.md                  Preview|Source
 ──────────────────────────────────  │ ──────────────────────────────────────
 I wrote the plan to plan.md. The    │ # Rollout
 upload runs under ‾the same‾        │ Internal accounts first, ‾then 10%‾
 ‾timeout‾ as every other call.      │ ‾of users in week two‾, and all after.
 ┌────────────────────────────────┐  │ ┌──────────────────────────────────┐
 │ Give uploads their own timeout │  │ │ 10% is too much: start at 1%.    │
 └────────────────────────────────┘  │ └──────────────────────────────────┘
 ┌────────────────────────────────┐  │ ## Rollback
 │ (2 Comments ×)  Ask anything…  │  │
 └────────────────────────────────┘  │
```

- **Making one.** Selecting words of the rendered document opens the page's
  one comment field under them; Return saves the comment, and the composer
  takes the focus. Source, the code editor, takes none, nor does a document
  too large to render, which shows in the editor.
- **Its mark and box.** The words are marked yellow and the box stands under
  the line they end on, with Edit and Delete, as on a reply. A sent comment
  stays marked dimmer while the document still holds the words it quotes.
  Words that moved, as after the agent added a line above them, are found
  again by their quote, nearest their old place, as Hypothesis finds a
  note's quote again. A document that no longer holds them shows neither
  mark nor box; the comment still waits and is sent with its quote.
  Comments wait while their document is closed. While the reader writes on
  a document, its words selected for the field or a box's editor open, it
  keeps the text it shows, so a change of the file takes nothing they typed;
  the new text shows once they are done.
- **The pill.** *2 Comments* counts the waiting comments wherever they
  stand. A click steps through them in reading order: the replies' in the
  transcript's order, then each document's, the documents in the order of
  their first comment, each by its place. A comment on a document that is
  not open opens it, in Preview, then shows its box. × removes them all.
- **The sent message.** The bubble shows each comment's quote and words as
  today. Comments on a document stand under the document's name, a file link
  as a reply draws one, which opens it; a run of comments on one document
  shows its name once.
- **What the model reads.** The same, with a line naming the document before
  each run of comments on it: a file as a link to a device's file names it,
  `device:<id>/<path>`, or an attachment by its name and ID:

  ```text
  > the same timeout

  Give uploads their own timeout.

  `device:d41f/Users/alex/shop/plan.md`:

  > then 10% of users in week two

  10% is too much: start at 1%.
  ```

  The first comment is on a reply, which names nothing, as today; the second
  is on the document. A file's line names its device even when it is the
  conversation's own: the transcript does not record which device that is,
  and a move changes it, so a line that left the device out would point to
  another device's file after a move. An attachment's reads
  `` `plan.md` (attachment a7): ``.
- A phone takes no comment on a document, as on a reply.

What is not part of it: a comment on a picture in a document, a side
question on a document, and comments on a file in Changes.

### The design

**Where a comment stands.** A comment now names what it stands on in `on`,
in place of `blockId`; everything else it holds (`start`, `end`, `at`,
`quote`, `picture`, `content`) stays as it is:

```rust
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum CommentOn {
    /// A text block of the agent's reply.
    Reply { block_id: BlockId },
    /// A file of a device, as Files or another device's tab shows it.
    File { device: DeviceId, path: String },
    /// An attachment of the conversation, shown from its stored copy.
    Attachment { id: String, name: String },
}
```

The offsets count the rendered document's text as they count a reply's.
`comments_content` writes the run's heading line, and the page's
`commentsMessage`, its twin, does the same. Regenerate and an edit replace
only comments on replies (`commentsReplaced`).

**Stored data.** The transcript's user and steer blocks, the queued
messages in the nodes' states, the backend's drafts and the page's own
draft database (its waiting comments, its messages on their way and its
edit in progress) hold comments with `blockId`. Each is rewritten as
`on: { kind: "reply", blockId }`: the blocks' format goes to 21, and a
release reads format 20 by the same rewrite; the conversation and control
schemas each take a step; the page's draft database goes to version 9. A
page older than the backend sends comments the backend refuses, and reloads
to the new page, as for every change of the frames.

**One layer that draws comments on rendered text.** `ReplyComments` today
both finds the replies and draws on them. It becomes `CommentLayer`, which
draws the places under the lines, the marks, the outlines and Copy without
the boxes for the comments its host says it draws, on the text its host
finds for each. The transcript's list gives it the comments on replies and
finds a reply's text by its block, as now, with the side questions;
`MarkdownDocument` gives it the comments on its document and its article.
Both teleport the same `CommentItem`.

**One provider for the conversation.** `ChatSession` owns what every view
under it, the windows' tabs among them, reads of the comments:

- the waiting comments and what to do with them (`ReplyCommenting`), and
  the comments the messages sent, which it computes once from the history it
  holds, for the list and the documents alike;
- the conversation's device, which a file of Files is on;
- the revealer the pill calls, which, for a document's comment, opens the
  document as its link or its card opens it (the `file`, `deviceFile` or
  `attachment` intent), then waits for the box to appear and marks it, as
  the list marks a search's row.

Each layer offers its own Comment for a selection of its text: the list
gives its replies the tools it gives them today, which take the text and
what it is (`CommentedText`) in place of a reply's block, and a document's
preview offers its layer's directly.

A document's host says what it is, for the views under it: the File view's
tab a file of the conversation's device, another device's tab a file of
that device, the attachment's tab its ID and name. `MarkdownDocument` reads
it with the path it shows; a document whose host names none, as Changes'
preview, takes no comments.

## Spike

None. The anchors, the places under lines, the marks and the field already
take any element's rendered text; only `ReplyComments` and the selection
tools name a reply.

## Prior art

- **Hypothesis**, the open-source annotator of web pages and PDFs, anchors a
  note by its quote and its position in the page's text
  (`TextQuoteSelector`, `TextPositionSelector`) and shows no highlight for a
  note whose quote the page no longer holds: what Jush's anchors do on
  replies and now on documents.
- **Cursor** and **VS Code**'s chat take a file's selection into the
  composer as a pill (*Add to Chat*), but on the source only and with no mark
  in the file.
- **GitHub** comments on a Markdown file's lines in a diff, never on its
  rendering.

Jush departs from all three by taking comments on the rendered document, as
it does on the rendered reply, with one pill for both.

## Alternatives

- **A second comment kind for documents**, beside the reply's: two
  implementations of one purpose, which the project forbids, and two pills.
- **Keeping `blockId` and adding an optional `file`**: one comment would
  name its place in two fields, one of them meaningless for each kind.
- **Comments on Source**, in the editor: the editor's text is not what the
  reader selected in Preview, and CodeMirror needs its own marks and widgets.

## Open questions

None.
