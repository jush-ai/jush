---
status: accepted, superseded in part by 0409
---

# A sent comment leaves the document it was on

Supersedes: 0392 (A previewed document takes comments as a reply does), the
sentence that a sent comment stays marked dimmer while the document still
holds the words it quotes.

## Problem

Alex opens `plan.md` in Files, marks three sentences, writes a comment on
each and sends them. The agent reads them and rewrites the plan. Every time
Alex opens the plan again, the three sentences still carry their dim yellow
marks, each with a box under its line that says *✓ Sent*. After a few rounds
of review, the plan has more boxes than paragraphs. The boxes say nothing
that the conversation does not already say: the message's bubble shows each
comment, its quote and the document's name. They only hide the document
that Alex wants to read.

## Decision

Once a message takes them, comments on a document leave it: the document
shows neither their marks nor their boxes. Only waiting comments stand on a
document.

```text
 Before Send                          After Send
 ───────────────────────────────────  ───────────────────────────────────
 # Rollout                            # Rollout
 Internal accounts first, ‾then 10%‾  Internal accounts first, then 10%
 ‾of users in week two‾, and all      of users in week two, and all
 after.                               after.
 ┌─────────────────────────────────┐  ## Rollback
 │ 10% is too much: start at 1%.   │
 └─────────────────────────────────┘
 ## Rollback
```

- **What counts as sent.** A comment is sent when Send or Command-Return
  takes it out of the draft: in a message on its way, in a steer or a queued
  message that waits for the agent, and in the transcript.
- **The record.** The bubble of the sent message still shows each comment
  with its quote under the document's name, and the name still opens the
  document.
- **An edit of the message.** While the user edits a sent message, the edit
  can take its comments out: they show on their documents with Delete, as
  they show on replies. They leave the documents again as soon as the edit
  can no longer take them out: once it is on its way, and once it is
  canceled. A comment whose words the agent has since rewritten shows
  nothing on the document, as 0392 has it for a waiting one; the pill's ×
  takes it out with the others.
- **A widget a document draws** follows its document: its sent comments
  leave its frame and the place under its card.
- **Replies stay as they are.** A sent comment on a reply or on a reply's
  widget stays marked dimmer with *✓ Sent*. A reply is the conversation's
  record, and it does not change after the agent answers; a document is a
  file that the agent goes on changing.

### The design

`ChatSession` no longer gives the documents of its windows the comments the
messages sent: `ConversationComments` loses `sent`. `MarkdownDocument` gives
its `CommentLayer`, as the sent comments it draws, those of the open edit
while the edit can take them out, which `ReplyCommenting.edited` says by
offering `remove`:

```ts
const editable = keptComputed<ShownComment[]>(() => {
  const edited = comments.value?.commenting.edited
  return edited?.remove ? edited.comments.map(shownComment) : []
})
```

The transcript's list keeps every sent comment (`sentByMessages`). Nothing
stored or sent changes.

## Spike

None. The layer draws whichever sent comments its host gives it.

## Prior art

- **Cursor** and **VS Code**'s chat take a file's selection into the
  composer as a pill (*Add to Chat*,
  [VS Code](https://code.visualstudio.com/docs/copilot/chat/copilot-chat-context))
  and leave nothing in the file after the message is sent.
- **GitHub**'s pull request review keeps a submitted comment on its line
  until the conversation is resolved
  ([GitHub](https://docs.github.com/en/pull-requests/collaborating-with-pull-requests/reviewing-changes-in-pull-requests/commenting-on-a-pull-request)),
  because the comment's thread lives on the line. A Jush comment's thread
  lives in the conversation instead.

## Alternatives

- **Hiding sent comments on replies too.** A reply does not change once the
  agent has answered, so its marks show what each message answered, where
  the user reads it.
- **A toggle that shows sent comments on a document.** The bubble already
  holds each comment, its quote and the document's name.

## Open questions

None.
